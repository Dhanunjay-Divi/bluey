//! HTTP application boundary. The trusted transport must provide an exact raw
//! request target; a parsed URI may have discarded part of the input.

use std::{borrow::Cow, future::Future, num::NonZeroU16, pin::Pin, sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode},
};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use crate::{
    classify, ecmascript_whitespace, Decision, GatewayState, Outcome, Protocol, Reason, Rejection,
    RequestHead, Route,
};

const BODY_DEADLINE: Duration = Duration::from_secs(20);

pub struct Reply {
    pub status: StatusCode,
    pub body: Value,
}

/// An unclassified executor failure; it does not establish that no command ran.
#[derive(Debug)]
pub struct ExecutorUnavailable;

pub type Execute = Arc<
    dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<Reply, ExecutorUnavailable>> + Send>>
        + Send
        + Sync,
>;

pub struct Commands {
    pub execute: Execute,
    pub reconcile: Execute,
}

#[derive(Debug, Eq, PartialEq)]
pub struct InvalidToken;

/// Per-instance request slots for the existing wire routes. The caller chooses
/// these alongside upstream connection limits and downstream resource budgets.
pub struct RouteCapacity {
    pub execute: NonZeroU16,
    pub reconcile: NonZeroU16,
    pub cleanup: NonZeroU16,
}

pub struct Gateway {
    token: Box<[u8]>,
    commands: Option<Commands>,
    cleanup: Option<Execute>,
    execute_slots: Semaphore,
    reconcile_slots: Semaphore,
    cleanup_slots: Semaphore,
}

impl Gateway {
    pub fn new(
        token: &str,
        commands: Option<Commands>,
        cleanup: Option<Execute>,
        capacity: RouteCapacity,
    ) -> Result<Self, InvalidToken> {
        let token = token.trim_matches(ecmascript_whitespace);
        let prefix = token.trim_end_matches('=');
        if !(32..=8192).contains(&token.len())
            || prefix.is_empty()
            || !prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~+/-".contains(&b))
        {
            return Err(InvalidToken);
        }
        Ok(Self {
            token: token.as_bytes().into(),
            commands,
            cleanup,
            execute_slots: Semaphore::new(usize::from(capacity.execute.get())),
            reconcile_slots: Semaphore::new(usize::from(capacity.reconcile.get())),
            cleanup_slots: Semaphore::new(usize::from(capacity.cleanup.get())),
        })
    }

    /// The request target must come from the same parsed request's original
    /// transport bytes, not `Request::uri()` or a client-supplied header.
    pub async fn handle(
        &self,
        raw_target: &str,
        request: Request<Body>,
        ready: bool,
    ) -> Response<Body> {
        let method = request.method().as_str();
        let content_type = single_header(request.headers(), header::CONTENT_TYPE).map(latin1);
        let decision = classify(
            RequestHead {
                method,
                target: raw_target,
                content_type: content_type.as_deref(),
            },
            &GatewayState {
                commands_registered: self.commands.is_some(),
                cleanup_registered: self.cleanup.is_some(),
                ready,
            },
            self.authorized(request.headers()),
        );
        let route = match decision {
            Decision::Health { ready } => {
                let status = if ready {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                };
                return json_response(status, json!({"ok": ready}));
            }
            Decision::Reject(error) => return reject(error),
            Decision::ReadBody(route) => route,
        };

        let slots = match route {
            Route::Execute => &self.execute_slots,
            Route::Reconcile => &self.reconcile_slots,
            Route::Cleanup => &self.cleanup_slots,
        };
        // Do not grow a queue of unconsumed bodies. Keep the permit alive until
        // the body and the executor finish (or the request future is dropped).
        let Ok(_permit) = slots.try_acquire() else {
            return reject(route.capacity_unavailable());
        };

        let Ok(Ok(bytes)) = tokio::time::timeout(
            BODY_DEADLINE,
            to_bytes(request.into_body(), route.max_body_bytes()),
        )
        .await
        else {
            return reject(route.invalid_body());
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return reject(route.invalid_body());
        };
        let protocol = if value.get("schemaVersion").and_then(Value::as_f64) == Some(3.0) {
            Protocol::V3
        } else {
            Protocol::V2
        };

        let executor = match route {
            Route::Execute => self.commands.as_ref().map(|commands| &commands.execute),
            Route::Reconcile => self.commands.as_ref().map(|commands| &commands.reconcile),
            Route::Cleanup => self.cleanup.as_ref(),
        };
        let Some(executor) = executor else {
            // Unreachable with the registrations used above; no dispatch if that changes.
            return reject(Rejection::invalid(404, Protocol::V2));
        };
        match executor(value).await {
            Ok(reply) => json_response(reply.status, reply.body),
            Err(ExecutorUnavailable) => reject(route.executor_failure(protocol)),
        }
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let supplied = single_header(headers, header::AUTHORIZATION)
            .and_then(|header| header.as_bytes().strip_prefix(b"Bearer "));
        supplied.is_some_and(|supplied| bool::from(supplied.ct_eq(self.token.as_ref())))
    }
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).into_iter();
    let value = values.next()?;
    // Never let ordering choose one of two security-sensitive header values.
    values.next().is_none().then_some(value)
}

fn latin1(value: &HeaderValue) -> Cow<'_, str> {
    // Match the Node HTTP header string representation for obs-text bytes.
    match value.to_str() {
        Ok(value) => Cow::Borrowed(value),
        Err(_) => Cow::Owned(value.as_bytes().iter().copied().map(char::from).collect()),
    }
}

fn reject(error: Rejection) -> Response<Body> {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let outcome = match error.outcome {
        Outcome::Rejected => "rejected",
        Outcome::DeliveryUnknown => "delivery_unknown",
    };
    let reason = match error.reason {
        Reason::InvalidRequest => "invalid_request",
        Reason::NotFound => "not_found",
        Reason::TemporalUnavailable => "temporal_unavailable",
    };
    json_response(
        status,
        json!({"schemaVersion": error.protocol as u8, "outcome": outcome, "reason": reason}),
    )
}

fn json_response(status: StatusCode, value: Value) -> Response<Body> {
    let mut response = Response::new(Body::from(value.to_string()));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use std::{
        convert::Infallible,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll, Waker},
    };

    const TOKEN: &str = "workflow-gateway-fixture-token-2026";
    const AUTH: &str = "Bearer workflow-gateway-fixture-token-2026";
    const COMMAND: &str = "/workflow-commands";
    const RECONCILE: &str = "/workflow-command-reconciliations";
    const CLEANUP: &str = "/workflow-cleanup";

    fn capacity() -> RouteCapacity {
        RouteCapacity {
            execute: NonZeroU16::MIN,
            reconcile: NonZeroU16::MIN,
            cleanup: NonZeroU16::MIN,
        }
    }

    fn gateway() -> Gateway {
        let execute: Execute =
            Arc::new(|_| Box::pin(async { panic!("a refused body must not be dispatched") }));
        Gateway::new(
            TOKEN,
            Some(Commands {
                execute: execute.clone(),
                reconcile: execute,
            }),
            None,
            capacity(),
        )
        .expect("synthetic token is valid")
    }

    fn post(body: Body) -> Request<Body> {
        Request::post(COMMAND)
            .header(header::AUTHORIZATION, AUTH)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .expect("synthetic request is valid")
    }

    #[test]
    fn token_validation_is_bounded_and_uses_bearer_grammar() {
        for token in [
            "x".repeat(31),
            "x".repeat(8193),
            "=".repeat(32),
            format!("{TOKEN}=x"),
        ] {
            assert!(matches!(
                Gateway::new(&token, None, None, capacity()),
                Err(InvalidToken)
            ));
        }
        for token in [format!("\u{feff}{TOKEN}==\t"), "x".repeat(8192)] {
            assert!(Gateway::new(&token, None, None, capacity()).is_ok());
        }
    }

    #[tokio::test]
    async fn adapter_rejects_duplicate_auth_and_content_type_without_dispatch() {
        for (key, value, status) in [
            (header::AUTHORIZATION, AUTH, StatusCode::UNAUTHORIZED),
            (
                header::CONTENT_TYPE,
                "application/json",
                StatusCode::BAD_REQUEST,
            ),
        ] {
            let mut request = post(Body::from("{}"));
            request
                .headers_mut()
                .append(key, HeaderValue::from_static(value));
            let response = gateway().handle(COMMAND, request, true).await;
            assert_eq!(response.status(), status);
        }
    }

    #[tokio::test]
    async fn adapter_refuses_invalid_utf8_and_unpaired_surrogates_before_dispatch() {
        for invalid in [b"\"\xff\"".as_slice(), br#""\ud800""#] {
            let response = gateway()
                .handle(COMMAND, post(Body::from(invalid)), true)
                .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn adapter_bounds_a_non_finishing_body_without_dispatch() {
        let body = Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>());
        let start = tokio::time::Instant::now();
        let response = gateway().handle(COMMAND, post(body), true).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(start.elapsed(), BODY_DEADLINE);
    }

    #[tokio::test]
    async fn adapter_uses_raw_target_even_when_the_parsed_uri_matches() {
        let response = gateway()
            .handle("/workflow-commands#invalid", post(Body::from("{}")), true)
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    fn active_gateway(execute: Execute, reconcile: Execute, cleanup: Execute) -> Gateway {
        Gateway::new(
            TOKEN,
            Some(Commands { execute, reconcile }),
            Some(cleanup),
            capacity(),
        )
        .expect("synthetic token is valid")
    }

    fn accepted() -> Execute {
        Arc::new(|_| Box::pin(async { Ok(accepted_reply()) }))
    }

    fn accepted_reply() -> Reply {
        Reply {
            status: StatusCode::ACCEPTED,
            body: json!({}),
        }
    }

    fn assert_unavailable(response: &Response<Body>) {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }

    fn assert_pending(future: Pin<&mut impl Future>) {
        assert!(future
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending());
    }

    #[tokio::test]
    async fn full_command_lane_does_not_poll_another_body_or_block_recovery_routes() {
        let gateway = active_gateway(accepted(), accepted(), accepted());
        let pending =
            Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>());
        let mut stalled = Box::pin(gateway.handle(COMMAND, post(pending), true));
        assert_pending(stalled.as_mut());

        let never_read =
            futures_util::stream::poll_fn(|_| -> Poll<Option<Result<Bytes, Infallible>>> {
                panic!("full lane must refuse without reading the body");
            });
        let response = gateway
            .handle(COMMAND, post(Body::from_stream(never_read)), true)
            .await;
        assert_unavailable(&response);
        let body = to_bytes(response.into_body(), 1024)
            .await
            .expect("small response");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).expect("gateway JSON"),
            json!({"schemaVersion": 2, "outcome": "delivery_unknown", "reason": "temporal_unavailable"})
        );

        let mut unauthorized = post(Body::empty());
        unauthorized.headers_mut().remove(header::AUTHORIZATION);
        assert_eq!(
            gateway.handle(COMMAND, unauthorized, true).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let health = Request::get("/healthz")
            .body(Body::empty())
            .expect("health request");
        assert_eq!(
            gateway.handle("/healthz", health, true).await.status(),
            StatusCode::OK
        );
        for target in [RECONCILE, CLEANUP] {
            assert_eq!(
                gateway
                    .handle(target, post(Body::from("{}")), true)
                    .await
                    .status(),
                StatusCode::ACCEPTED
            );
        }
        drop(stalled);
        assert_eq!(
            gateway
                .handle(COMMAND, post(Body::from("{}")), true)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
    }

    #[tokio::test]
    async fn managed_v3_lookup_uses_legacy_command_lane_until_the_route_is_split() {
        let execute: Execute = Arc::new(|_| panic!("a shed managed lookup must not dispatch"));
        let gateway = active_gateway(execute, accepted(), accepted());
        let pending =
            Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>());
        let mut stalled = Box::pin(gateway.handle(COMMAND, post(pending), true));
        assert_pending(stalled.as_mut());

        let lookup = Body::from(r#"{"schemaVersion":3,"reconcileOnly":true}"#);
        let response = gateway.handle(COMMAND, post(lookup), true).await;
        assert_unavailable(&response);
        let body = to_bytes(response.into_body(), 1024)
            .await
            .expect("small response");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).expect("gateway JSON"),
            json!({"schemaVersion": 2, "outcome": "delivery_unknown", "reason": "temporal_unavailable"})
        );
        assert_eq!(
            gateway
                .handle(RECONCILE, post(Body::from("{}")), true)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
    }

    #[tokio::test]
    async fn cleanup_keeps_its_slot_through_executor_and_releases_on_cancellation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let cleanup: Execute = Arc::new(move |_| {
            if counted.fetch_add(1, Ordering::Relaxed) == 0 {
                Box::pin(std::future::pending())
            } else {
                Box::pin(async { Ok(accepted_reply()) })
            }
        });
        let gateway = active_gateway(accepted(), accepted(), cleanup);
        let mut stalled = Box::pin(gateway.handle(CLEANUP, post(Body::from("{}")), true));
        assert_pending(stalled.as_mut());
        let response = gateway.handle(CLEANUP, post(Body::from("{}")), true).await;
        assert_unavailable(&response);
        let body = to_bytes(response.into_body(), 1024)
            .await
            .expect("small response");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).expect("gateway JSON"),
            json!({"schemaVersion": 3, "outcome": "rejected", "reason": "temporal_unavailable"})
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            gateway
                .handle(RECONCILE, post(Body::from("{}")), true)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        drop(stalled);
        assert_eq!(
            gateway
                .handle(CLEANUP, post(Body::from("{}")), true)
                .await
                .status(),
            StatusCode::ACCEPTED
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn body_timeout_and_executor_failure_do_not_leak_reconcile_capacity() {
        let failed: Execute = Arc::new(|_| Box::pin(async { Err(ExecutorUnavailable) }));
        let gateway = active_gateway(accepted(), failed, accepted());
        let pending =
            Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>());
        let mut stalled = Box::pin(gateway.handle(RECONCILE, post(pending), true));
        assert_pending(stalled.as_mut());
        tokio::time::advance(BODY_DEADLINE).await;
        assert_eq!(stalled.await.status(), StatusCode::BAD_REQUEST);
        for _ in 0..2 {
            let response = gateway
                .handle(RECONCILE, post(Body::from(r#"{"schemaVersion":3}"#)), true)
                .await;
            assert_unavailable(&response);
            let body = to_bytes(response.into_body(), 1024)
                .await
                .expect("small response");
            let body: Value = serde_json::from_slice(&body).expect("gateway JSON");
            // V3 only appears here after the body reached the failure executor.
            assert_eq!(body["schemaVersion"], 3);
        }
    }
}
