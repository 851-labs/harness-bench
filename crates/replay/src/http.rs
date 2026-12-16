//! A deliberately small loopback endpoint. Codex sends one length-delimited
//! POST per turn. Closing after the event stream keeps serial clients from
//! holding the listener open between turns.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::Value;

const MAX_HEADER: u64 = 32 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(2);

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn request(mut reader: impl BufRead) -> io::Result<Value> {
    let mut headers = (&mut reader).take(MAX_HEADER);
    let mut line = String::new();
    headers.read_line(&mut line)?;
    if !matches!(
        line.trim_end(),
        "POST /v1/responses HTTP/1.1" | "POST /responses HTTP/1.1"
    ) {
        return Err(invalid("expected POST /v1/responses"));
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
    Ok(serde_json::from_slice(&body)?)
}

pub fn serve(
    mut socket: TcpStream,
    respond: impl FnOnce(&Value) -> Option<String>,
) -> io::Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let reply = request(BufReader::new(&socket)).and_then(|body| {
        respond(&body).ok_or_else(|| invalid("unexpected replay request or thread history"))
    });
    let (status, kind, data) = match reply.as_deref() {
        Ok(sse) => ("200 OK", "text/event-stream", sse),
        Err(_) => (
            "400 Bad Request",
            "application/json",
            r#"{"error":{"message":"Invalid replay request or unexpected thread history"}}"#,
        ),
    };
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    )?;
    reply.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_requested_payload() {
        let body = b"POST /v1/responses HTTP/1.1\r\ncontent-length: 2\r\n\r\n{}ignored";
        assert_eq!(request(&body[..]).unwrap(), serde_json::json!({}));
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
            assert!(request(data.as_bytes()).is_err(), "{header}");
        }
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
            assert!(request(data.as_bytes()).is_err());
        }
    }
}
