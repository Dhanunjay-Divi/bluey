use super::*;

const COMMANDS: &str = "/workflow-commands";
const RECONCILE: &str = "/workflow-command-reconciliations";
const CLEANUP: &str = "/workflow-cleanup";
const JSON: Option<&str> = Some("application/json");

fn state() -> GatewayState {
    GatewayState {
        commands_registered: true,
        cleanup_registered: true,
        ready: true,
    }
}

fn head<'a>(method: &'a str, target: &'a str, content_type: Option<&'a str>) -> RequestHead<'a> {
    RequestHead {
        method,
        target,
        content_type,
    }
}

fn rejection(status: u16, protocol: Protocol, reason: Reason) -> Decision {
    Decision::Reject(Rejection {
        status,
        protocol,
        reason,
        outcome: Outcome::Rejected,
    })
}

#[test]
fn only_exact_health_target_bypasses_authentication() {
    for ready in [true, false] {
        let state = GatewayState { ready, ..state() };
        assert_eq!(
            classify(head("GET", "/healthz", None), &state, false),
            Decision::Health { ready }
        );
    }
    for (method, target) in [
        ("GET", "/healthz?verbose=1"),
        ("GET", "/healthz/"),
        ("POST", "/healthz"),
        ("HEAD", "/healthz"),
        ("GET", CLEANUP),
        ("POST", COMMANDS),
    ] {
        assert_eq!(
            classify(head(method, target, None), &state(), false),
            rejection(401, Protocol::V2, Reason::InvalidRequest)
        );
    }
}

#[test]
fn executor_registration_controls_route_presence() {
    let cleanup_only = GatewayState {
        commands_registered: false,
        ..state()
    };
    for target in [COMMANDS, RECONCILE] {
        assert_eq!(
            classify(head("POST", target, JSON), &cleanup_only, true),
            rejection(404, Protocol::V2, Reason::InvalidRequest)
        );
    }
    assert_eq!(
        classify(head("POST", CLEANUP, JSON), &cleanup_only, true),
        Decision::ReadBody(Route::Cleanup)
    );
    assert_eq!(
        classify(
            head("POST", CLEANUP, JSON),
            &GatewayState {
                cleanup_registered: false,
                ..state()
            },
            true
        ),
        rejection(404, Protocol::V2, Reason::InvalidRequest)
    );
}

#[test]
fn registered_routes_do_not_alias_or_accept_other_methods() {
    for target in [
        "/workflow-commands?version=3",
        "/workflow-commands/",
        "/Workflow-commands",
        "/%77orkflow-commands",
        "/workflow-cleanup?all=1",
        "/unknown",
    ] {
        assert_eq!(
            classify(head("POST", target, JSON), &state(), true),
            rejection(404, Protocol::V2, Reason::InvalidRequest)
        );
    }
    for method in ["GET", "PUT", "HEAD", "post"] {
        for target in [COMMANDS, RECONCILE] {
            assert_eq!(
                classify(head(method, target, None), &state(), true),
                rejection(404, Protocol::V2, Reason::InvalidRequest)
            );
        }
        assert_eq!(
            classify(head(method, CLEANUP, None), &state(), true),
            rejection(404, Protocol::V3, Reason::NotFound)
        );
    }
}

#[test]
fn cleanup_readiness_precedes_method_and_media_checks_but_not_authentication() {
    let degraded = GatewayState {
        ready: false,
        ..state()
    };
    assert_eq!(
        classify(head("GET", CLEANUP, None), &degraded, false),
        rejection(401, Protocol::V2, Reason::InvalidRequest)
    );
    for method in ["GET", "POST"] {
        assert_eq!(
            classify(head(method, CLEANUP, None), &degraded, true),
            rejection(503, Protocol::V3, Reason::TemporalUnavailable)
        );
    }
    for (target, route) in [(COMMANDS, Route::Execute), (RECONCILE, Route::Reconcile)] {
        assert_eq!(
            classify(head("POST", target, JSON), &degraded, true),
            Decision::ReadBody(route)
        );
    }
}

#[test]
fn content_type_remains_closed_to_json_and_optional_utf8() {
    for content_type in [
        JSON,
        Some("application/json;charset=utf-8"),
        Some("APPLICATION/JSON \t;\t CHARSET=UTF-8"),
        Some("application/json\u{00a0};charset=utf-8"),
    ] {
        assert_eq!(
            classify(head("POST", COMMANDS, content_type), &state(), true),
            Decision::ReadBody(Route::Execute)
        );
    }
    for content_type in [
        None,
        Some("application/problem+json"),
        Some("applicatİon/json"),
        Some("application/json; charset=\"utf-8\""),
        Some("application/json; charset=utf-8; other=value"),
        Some("application/json\u{0085};charset=utf-8"),
        Some("application/json;\ncharset=utf-8"),
        Some(" application/json"),
        Some("application/json "),
    ] {
        for (target, protocol) in [(COMMANDS, Protocol::V2), (CLEANUP, Protocol::V3)] {
            assert_eq!(
                classify(head("POST", target, content_type), &state(), true),
                rejection(400, protocol, Reason::InvalidRequest)
            );
        }
    }
}

#[test]
fn each_route_exposes_its_body_limit_and_validation_response() {
    for route in [Route::Execute, Route::Reconcile] {
        assert_eq!(route.max_body_bytes(), 16_384);
        assert_eq!(
            Decision::Reject(route.invalid_body()),
            rejection(400, Protocol::V2, Reason::InvalidRequest)
        );
    }
    assert_eq!(Route::Cleanup.max_body_bytes(), 131_072);
    assert_eq!(
        Decision::Reject(Route::Cleanup.invalid_body()),
        rejection(400, Protocol::V3, Reason::InvalidRequest)
    );
}

#[test]
fn executor_exception_keeps_command_delivery_unknown() {
    for protocol in [Protocol::V2, Protocol::V3] {
        for route in [Route::Execute, Route::Reconcile] {
            assert_eq!(
                route.executor_failure(protocol),
                Rejection {
                    status: 503,
                    protocol,
                    outcome: Outcome::DeliveryUnknown,
                    reason: Reason::TemporalUnavailable,
                }
            );
        }
        assert_eq!(
            Decision::Reject(Route::Cleanup.executor_failure(protocol)),
            rejection(503, Protocol::V3, Reason::TemporalUnavailable)
        );
    }
}
