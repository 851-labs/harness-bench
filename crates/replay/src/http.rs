//! A deliberately small loopback endpoint. Clients send one length-delimited
//! POST per request. Each event stream gets an independent connection.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::Api;
use serde_json::Value;

const MAX_HEADER: u64 = 32 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(2);

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn request(mut reader: impl BufRead, api: Api) -> io::Result<Value> {
    let mut headers = (&mut reader).take(MAX_HEADER);
    let mut line = String::new();
    headers.read_line(&mut line)?;
    let mut model = None;
    let allowed = match api {
        Api::Responses => matches!(
            line.trim_end(),
            "POST /v1/responses HTTP/1.1" | "POST /responses HTTP/1.1"
        ),
        Api::Gemini | Api::Antigravity => {
            model = line
                .trim_end()
                .strip_prefix("POST /v1beta/models/")
                .and_then(|path| path.strip_suffix(":streamGenerateContent?alt=sse HTTP/1.1"))
                .filter(|name| {
                    *name == api.model()
                        || (api == Api::Antigravity && *name == super::generate::TITLE_MODEL)
                })
                .map(str::to_owned);
            model.is_some()
        }
        Api::Claude | Api::OpenCode => matches!(
            line.trim_end(),
            "POST /v1/messages HTTP/1.1" | "POST /v1/messages?beta=true HTTP/1.1"
        ),
    };
    if !allowed {
        return Err(invalid("unexpected replay endpoint"));
    }

    let mut length = None;
    loop {
        line.clear();
        if headers.read_line(&mut line)? == 0 {
            return Err(invalid("truncated or oversized HTTP headers"));
        }
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').ok_or_else(|| invalid("bad header"))?;
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(invalid("duplicate Content-Length"));
            }
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| invalid("bad length"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid("expected a length-delimited body"));
        }
    }
    let len = length
        .filter(|n| *n <= MAX_BODY)
        .ok_or_else(|| invalid("missing or oversized Content-Length"))?;
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    let mut data: Value = serde_json::from_slice(&body)?;
    if let Some(model) = model {
        let payload = data
            .as_object_mut()
            .ok_or_else(|| invalid("expected GenerateContent object"))?;
        if payload.insert("model".into(), model.into()).is_some() {
            return Err(invalid("duplicate GenerateContent model"));
        }
    }
    Ok(data)
}

#[derive(Default)]
pub struct Response {
    pub data: String,
    pub first_ms: u64,
    pub chunk_ms: u64,
    pub hold: bool,
    pub provider_error: bool,
}

// A failed trial or Ctrl-C must not wait for a long synthetic delay.
fn wait_until(end: Instant, stop: &AtomicBool) -> io::Result<()> {
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if stop.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "replay shut down during delay",
            ));
        }
        std::thread::sleep(left.min(Duration::from_millis(10)));
    }
    Ok(())
}

fn wait_for_close(socket: &TcpStream, stop: &AtomicBool) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_millis(25)))?;
    while !stop.load(Ordering::Acquire) {
        match socket.peek(&mut [0u8]) {
            Ok(0) => break,
            Ok(_) => return Err(invalid("unexpected data during held stream")),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn serve(
    mut socket: TcpStream,
    stop: &AtomicBool,
    api: Api,
    respond: impl FnOnce(&Value) -> Option<Response>,
) -> io::Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.set_nodelay(true)?;
    let mut reader = BufReader::new(&socket);
    // After a cancellation, Gemini CLI's HTTP pool may open a replacement
    // socket and close it without sending a request. Any bytes still go
    // through the strict parser. Receipt validation requires every turn.
    if api == Api::Gemini && reader.fill_buf()?.is_empty() {
        return Ok(());
    }
    let result = request(reader, api).and_then(|body| {
        respond(&body).ok_or_else(|| invalid("unexpected replay request or thread history"))
    });
    let response = match result {
        Ok(reply) => reply,
        Err(error) => {
            let body =
                r#"{"error":{"message":"Invalid replay request or unexpected thread history"}}"#;
            let _ = write!(
                socket,
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            return Err(error);
        }
    };
    if response.provider_error {
        let body=serde_json::json!({"error":{"message":super::PROVIDER_ERROR,"type":"invalid_request_error"}}).to_string();
        return write!(
            socket,
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.data.len()
    );
    socket.write_all(header.as_bytes())?;
    if response.first_ms == 0 && response.chunk_ms == 0 && !response.hold {
        return socket.write_all(response.data.as_bytes());
    }
    // Anchor all deltas to one monotonic clock so timer overshoot on one
    // chunk does not accumulate throughout the stream.
    let mut due = Instant::now() + Duration::from_millis(response.first_ms);
    for event in response.data.split_inclusive("\n\n") {
        let delta = event.starts_with("data: ")
            || event.starts_with("event: response.output_text.delta\n")
            || (event.starts_with("event: content_block_delta\n")
                && event.contains("\"type\":\"text_delta\""));
        if delta {
            wait_until(due, stop)?;
            due += Duration::from_millis(response.chunk_ms);
        }
        socket.write_all(event.as_bytes())?;
        if delta && response.hold {
            return wait_for_close(&socket, stop);
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_requested_payload() {
        let body = b"POST /v1/responses HTTP/1.1\r\ncontent-length: 2\r\n\r\n{}ignored";
        assert_eq!(
            request(&body[..], Api::Responses).unwrap(),
            serde_json::json!({})
        );
    }

    #[test]
    fn rejects_missing_conflicting_oversized_and_incomplete_payloads() {
        for header in [
            "X: bad",
            "Content-Length: 2\r\ncontent-length: 2",
            "Content-Length: 2\r\nTransfer-Encoding: chunked",
            "Content-Length: 1000000000",
            "Content-Length: 3",
        ] {
            let data = format!("POST /v1/responses HTTP/1.1\r\n{header}\r\n\r\n{{}}");
            assert!(
                request(data.as_bytes(), Api::Responses).is_err(),
                "{header}"
            );
        }
    }

    #[test]
    fn generate_content_checks_the_stream_route_and_model() {
        let post = |model: &str, body: &str, api| {
            let data = format!(
                "POST /v1beta/models/{model}:streamGenerateContent?alt=sse HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            request(data.as_bytes(), api)
        };
        assert_eq!(
            post(Api::Gemini.model(), "{}", Api::Gemini).unwrap()["model"],
            Api::Gemini.model()
        );
        assert!(post(Api::Gemini.model(), r#"{"model":"other"}"#, Api::Gemini).is_err());
        assert!(post(Api::Antigravity.model(), "{}", Api::Gemini).is_err());
        assert!(post(super::super::generate::TITLE_MODEL, "{}", Api::Antigravity).is_ok());
        assert!(post(super::super::generate::TITLE_MODEL, "{}", Api::Gemini).is_err());
        assert!(post("wrong", "{}", Api::Antigravity).is_err());
    }

    #[test]
    fn rejects_unrelated_routes_invalid_json_and_long_headers() {
        for data in [
            "GET /v1/responses HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}".to_owned(),
            "POST /other HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}".to_owned(),
            "POST /responses HTTP/1.1\r\nContent-Length: 2\r\n\r\n}{".to_owned(),
            format!(
                "POST /v1/responses HTTP/1.1\r\nx: {}\r\nContent-Length: 2\r\n\r\n{{}}",
                "x".repeat(MAX_HEADER as usize)
            ),
        ] {
            assert!(request(data.as_bytes(), Api::Responses).is_err());
        }
    }
}
