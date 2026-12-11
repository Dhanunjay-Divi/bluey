//! Synthetic stdin/stdout parity fixture for the workflow gateway HTTP adapter.
//!
//! This intentionally does not open a socket.  HTTP parsers normalize a URI before
//! handing it to an application, while the policy needs to see the raw target.  Each
//! newline-delimited JSON input is therefore a complete synthetic request and the
//! input `target` is passed separately to `Gateway::handle`.

use std::{
    convert::Infallible,
    future::Future,
    io::{self, BufRead, Read, Write},
    num::NonZeroU16,
    pin::Pin,
    sync::Arc,
};

use axum::{
    body::{to_bytes, Body, Bytes},
    http::{HeaderName, HeaderValue, Request, StatusCode},
};
use bluey_jobs_gateway_policy::http::{
    Commands, Execute, ExecutorUnavailable, Gateway, Reply, RouteCapacity,
};
use futures_util::stream;
use serde_json::{json, Value};

const FIXTURE_TOKEN: &str = "workflow-gateway-fixture-token-2026";
const MAX_LINE_BYTES: usize = 512 * 1024;
const MAX_CHUNKS: usize = 32;
const MAX_CHUNK_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

struct Input {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    chunks: Vec<String>,
    ready: bool,
    mode: Mode,
}

#[derive(Clone, Copy)]
enum Mode {
    Combined,
    CleanupOnly,
    CommandsOnly,
    None,
}

fn input_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid fixture input")
}

fn required_string(object: &serde_json::Map<String, Value>, name: &str) -> io::Result<String> {
    object
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(input_error)
}

fn parse_input(line: &[u8]) -> io::Result<Input> {
    let value = serde_json::from_slice::<Value>(line).map_err(|_| input_error())?;
    let object = value.as_object().ok_or_else(input_error)?;
    const KEYS: [&str; 6] = ["method", "target", "headers", "chunks", "ready", "mode"];
    if object.len() != KEYS.len() || object.keys().any(|key| !KEYS.contains(&key.as_str())) {
        return Err(input_error());
    }
    let headers = object
        .get("headers")
        .and_then(Value::as_array)
        .ok_or_else(input_error)?
        .iter()
        .map(|entry| {
            let pair = entry.as_array().ok_or_else(input_error)?;
            if pair.len() != 2 {
                return Err(input_error());
            }
            Ok((
                pair[0].as_str().ok_or_else(input_error)?.to_owned(),
                pair[1].as_str().ok_or_else(input_error)?.to_owned(),
            ))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let chunks = object
        .get("chunks")
        .and_then(Value::as_array)
        .ok_or_else(input_error)?
        .iter()
        .map(|chunk| chunk.as_str().map(str::to_owned).ok_or_else(input_error))
        .collect::<io::Result<Vec<_>>>()?;
    let mode = match required_string(object, "mode")?.as_str() {
        "combined" => Mode::Combined,
        "cleanup_only" => Mode::CleanupOnly,
        "commands_only" => Mode::CommandsOnly,
        "none" => Mode::None,
        _ => return Err(input_error()),
    };
    Ok(Input {
        method: required_string(object, "method")?,
        target: required_string(object, "target")?,
        headers,
        chunks,
        ready: object
            .get("ready")
            .and_then(Value::as_bool)
            .ok_or_else(input_error)?,
        mode,
    })
}

fn synthetic_execute(route: &'static str) -> Execute {
    Arc::new(move |received| {
        Box::pin(async move {
            if received
                .as_object()
                .and_then(|object| object.get("fixtureFailure"))
                == Some(&Value::Bool(true))
            {
                return Err(ExecutorUnavailable);
            }
            Ok(Reply {
                status: StatusCode::ACCEPTED,
                body: json!({"route": route, "received": received}),
            })
        }) as Pin<Box<dyn Future<Output = Result<Reply, ExecutorUnavailable>> + Send>>
    })
}

fn synthetic_gateway(mode: Mode) -> io::Result<Gateway> {
    let commands = || Commands {
        execute: synthetic_execute("execute"),
        reconcile: synthetic_execute("reconcile"),
    };
    let cleanup = || synthetic_execute("cleanup");
    let (commands, cleanup) = match mode {
        Mode::Combined => (Some(commands()), Some(cleanup())),
        Mode::CleanupOnly => (None, Some(cleanup())),
        Mode::CommandsOnly => (Some(commands()), None),
        Mode::None => (None, None),
    };
    let capacity = RouteCapacity {
        execute: NonZeroU16::MIN,
        reconcile: NonZeroU16::MIN,
        cleanup: NonZeroU16::MIN,
    };
    Gateway::new(FIXTURE_TOKEN, commands, cleanup, capacity).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "fixture gateway token rejected",
        )
    })
}

fn fixture_body(chunks: Vec<String>) -> io::Result<Body> {
    if chunks.len() > MAX_CHUNKS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many synthetic body chunks",
        ));
    }
    if chunks.iter().any(|chunk| chunk.len() > MAX_CHUNK_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "synthetic body chunk exceeds fixture bound",
        ));
    }
    Ok(Body::from_stream(stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<Bytes, Infallible>(Bytes::from(chunk))),
    )))
}

fn fixture_request(input: Input) -> io::Result<(String, Request<Body>, bool, Mode)> {
    let body = fixture_body(input.chunks)?;
    let mut request = Request::builder()
        .method(input.method.as_str())
        .uri("/")
        .body(body)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid synthetic request"))?;
    for (name, value) in input.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| input_error())?;
        let value = HeaderValue::from_str(&value).map_err(|_| input_error())?;
        request.headers_mut().append(name, value);
    }
    Ok((input.target, request, input.ready, input.mode))
}

async fn evaluate_line(line: &[u8]) -> io::Result<Value> {
    let input = parse_input(line)?;
    let (target, request, ready, mode) = fixture_request(input)?;
    let response = synthetic_gateway(mode)?
        .handle(&target, request, ready)
        .await;
    let required_header = |name: &str| -> io::Result<String> {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "gateway omitted required header",
                )
            })
    };
    let status = response.status().as_u16();
    let content_type = required_header("content-type")?;
    let cache_control = required_header("cache-control")?;
    let x_content_type_options = required_header("x-content-type-options")?;
    let body = to_bytes(response.into_body(), MAX_RESPONSE_BYTES)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "gateway response body invalid"))?;
    let body = serde_json::from_slice::<Value>(&body)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "gateway response not JSON"))?;
    Ok(json!({
        "status": status,
        "headers": {
            "content-type": content_type,
            "cache-control": cache_control,
            "x-content-type-options": x_content_type_options,
        },
        "body": body,
    }))
}

fn next_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    let read = reader
        .by_ref()
        .take((MAX_LINE_BYTES + 1) as u64)
        .read_until(b'\n', line)?;
    if read == 0 {
        return Ok(false);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    } else if line.len() > MAX_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fixture line exceeds bound",
        ));
    }
    if line.len() > MAX_LINE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fixture line exceeds bound",
        ));
    }
    Ok(true)
}

fn run(runtime: &tokio::runtime::Runtime) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    let mut line = Vec::new();
    while next_line(&mut reader, &mut line)? {
        if line.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty fixture line",
            ));
        }
        let result = runtime.block_on(evaluate_line(&line))?;
        let output = serde_json::to_string(&result).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "fixture output encoding failed")
        })?;
        writeln!(writer, "{output}")?;
        writer.flush()?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|error| io::Error::other(error.to_string()))?;
    run(&runtime)
}
