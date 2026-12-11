//! Request policy and an unmounted HTTP adapter for the Rust Jobs workflow gateway.
//!
//! This crate does not bind a listener, start Temporal, or perform Jobs effects.

#![forbid(unsafe_code)]

pub mod http;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Execute,
    Reconcile,
    Cleanup,
}

impl Route {
    pub const fn max_body_bytes(self) -> usize {
        match self {
            Self::Execute | Self::Reconcile => 16 * 1024,
            Self::Cleanup => 128 * 1024,
        }
    }

    /// Empty, oversized, unreadable and invalid JSON bodies share this response.
    pub const fn invalid_body(self) -> Rejection {
        Rejection::invalid(400, self.protocol())
    }

    /// For a thrown executor failure, not an explicit rejection by the executor.
    pub const fn executor_failure(self, requested: Protocol) -> Rejection {
        let (protocol, outcome) = match self {
            Self::Cleanup => (Protocol::V3, Outcome::Rejected),
            Self::Execute | Self::Reconcile => (requested, Outcome::DeliveryUnknown),
        };
        Rejection {
            status: 503,
            protocol,
            outcome,
            reason: Reason::TemporalUnavailable,
        }
    }

    /// A shed request never reaches an executor. The wire response remains
    /// conservative: this does not resolve any earlier attempt for this command.
    pub(crate) const fn capacity_unavailable(self) -> Rejection {
        self.executor_failure(self.protocol())
    }

    const fn protocol(self) -> Protocol {
        match self {
            Self::Execute | Self::Reconcile => Protocol::V2,
            Self::Cleanup => Protocol::V3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Protocol {
    V2 = 2,
    V3 = 3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Rejected,
    DeliveryUnknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    InvalidRequest,
    NotFound,
    TemporalUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rejection {
    pub status: u16,
    pub protocol: Protocol,
    pub outcome: Outcome,
    pub reason: Reason,
}

impl Rejection {
    const fn invalid(status: u16, protocol: Protocol) -> Self {
        Self {
            status,
            protocol,
            outcome: Outcome::Rejected,
            reason: Reason::InvalidRequest,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Health {
        ready: bool,
    },
    Reject(Rejection),
    /// Selects the route and its streaming limit; the body has not been validated.
    ReadBody(Route),
}

pub struct RequestHead<'a> {
    pub method: &'a str,
    /// Raw request target, including any query; do not normalize or decode it.
    pub target: &'a str,
    pub content_type: Option<&'a str>,
}

pub struct GatewayState {
    /// Actual executor registrations, never inferred from request data.
    pub commands_registered: bool,
    pub cleanup_registered: bool,
    pub ready: bool,
}

/// `authenticated` is the adapter's verified credential decision, not a header value.
pub fn classify(head: RequestHead<'_>, state: &GatewayState, authenticated: bool) -> Decision {
    if head.method == "GET" && head.target == "/healthz" {
        return Decision::Health { ready: state.ready };
    }
    if !authenticated {
        return Decision::Reject(Rejection::invalid(401, Protocol::V2));
    }
    let route = match head.target {
        "/workflow-commands" if state.commands_registered => Route::Execute,
        "/workflow-command-reconciliations" if state.commands_registered => Route::Reconcile,
        "/workflow-cleanup" if state.cleanup_registered => Route::Cleanup,
        _ => return Decision::Reject(Rejection::invalid(404, Protocol::V2)),
    };
    // Command and reconciliation authority stay inside their executors.
    if route == Route::Cleanup && !state.ready {
        return Decision::Reject(route.executor_failure(Protocol::V3));
    }
    if head.method != "POST" {
        return Decision::Reject(if route == Route::Cleanup {
            Rejection {
                status: 404,
                protocol: Protocol::V3,
                outcome: Outcome::Rejected,
                reason: Reason::NotFound,
            }
        } else {
            Rejection::invalid(404, Protocol::V2)
        });
    }
    if !head.content_type.is_some_and(is_json_content_type) {
        return Decision::Reject(route.invalid_body());
    }
    Decision::ReadBody(route)
}

fn is_json_content_type(value: &str) -> bool {
    // A parsed HTTP header cannot contain an embedded line break.
    if value.contains(['\r', '\n']) {
        return false;
    }
    match value.split_once(';') {
        None => value.eq_ignore_ascii_case("application/json"),
        Some((media, parameter)) => {
            media
                .trim_end_matches(ecmascript_whitespace)
                .eq_ignore_ascii_case("application/json")
                && parameter
                    .trim_start_matches(ecmascript_whitespace)
                    .eq_ignore_ascii_case("charset=utf-8")
        }
    }
}

fn ecmascript_whitespace(c: char) -> bool {
    // Match the Node gateway's regexp whitespace rather than Rust/Unicode White_Space.
    matches!(
        c,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

#[cfg(test)]
mod tests;
