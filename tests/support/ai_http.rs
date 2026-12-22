use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::{Receiver, channel};

#[derive(Debug, Clone, PartialEq)]
pub struct CapturedRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: serde_json::Value,
}

/// Loopback listeners for AI fake upstreams must stay outside the app's
/// managed port range (49152-65535) so endpoint-policy tests exercise a
/// valid custom destination.
fn test_listener() -> std::net::TcpListener {
    static NEXT: AtomicU16 = AtomicU16::new(20_000);
    loop {
        let port = NEXT.fetch_add(1, Ordering::Relaxed);
        if !(20_000..30_000).contains(&port) {
            NEXT.store(20_000, Ordering::Relaxed);
            continue;
        }
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            return listener;
        }
    }
}

pub fn chat_completion_body(content: &str) -> String {
    serde_json::json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 0,
        "model": "test-model",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
    .to_string()
}

pub fn serve_ok(body: String) -> (String, Receiver<CapturedRequest>) {
    serve_json(200, body)
}

pub fn serve_json(status: u16, body: String) -> (String, Receiver<CapturedRequest>) {
    let listener = test_listener();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = channel();

    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let captured = read_captured_request(&mut stream);
        let _ = sender.send(captured);
        write_response(&mut stream, status, "application/json", &body);
    });

    (format!("http://{address}"), receiver)
}

/// Answers every request by inspecting its JSON body, capturing each one in
/// order. The handler returns `(status, content-type, body)`.
pub fn serve_dynamic<F>(handler: F) -> (String, Receiver<CapturedRequest>)
where
    F: Fn(&serde_json::Value) -> (u16, &'static str, String) + Send + 'static,
{
    let listener = test_listener();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = channel();

    std::thread::spawn(move || {
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let captured = read_captured_request(&mut stream);
            let (status, content_type, body) = handler(&captured.body);
            if sender.send(captured).is_err() {
                break;
            }
            write_response(&mut stream, status, content_type, &body);
        }
    });

    (format!("http://{address}"), receiver)
}

/// Serves each SSE body in order, one per connection. Requests beyond the script
/// are still captured (so tests can count replays) and answered with an empty 500.
pub fn serve_sse_sequence(bodies: Vec<String>) -> (String, Receiver<CapturedRequest>) {
    let listener = test_listener();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = channel();

    std::thread::spawn(move || {
        let mut bodies = bodies.into_iter();
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let captured = read_captured_request(&mut stream);
            if sender.send(captured).is_err() {
                break;
            }
            match bodies.next() {
                Some(body) => write_response(&mut stream, 200, "text/event-stream", &body),
                None => write_response(&mut stream, 500, "text/plain", ""),
            }
        }
    });

    (format!("http://{address}"), receiver)
}

/// Serves each `(status, content-type, body)` in order, one per connection.
/// Requests beyond the script are captured and answered with an empty 500.
pub fn serve_responses(responses: Vec<(u16, &'static str, String)>) -> (String, Receiver<CapturedRequest>) {
    let listener = test_listener();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = channel();

    std::thread::spawn(move || {
        let mut responses = responses.into_iter();
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let captured = read_captured_request(&mut stream);
            if sender.send(captured).is_err() {
                break;
            }
            match responses.next() {
                Some((status, content_type, body)) => write_response(&mut stream, status, content_type, &body),
                None => write_response(&mut stream, 500, "text/plain", ""),
            }
        }
    });

    (format!("http://{address}"), receiver)
}

/// Serves each `(status, content-type, body, retry_after_seconds)` in order,
/// one per connection. Requests beyond the script are captured and answered
/// with an empty 500.
pub fn serve_responses_with_retry_after(
    responses: Vec<(u16, &'static str, String, Option<u64>)>,
) -> (String, Receiver<CapturedRequest>) {
    let listener = test_listener();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = channel();

    std::thread::spawn(move || {
        let mut responses = responses.into_iter();
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let captured = read_captured_request(&mut stream);
            if sender.send(captured).is_err() {
                break;
            }
            match responses.next() {
                Some((status, content_type, body, retry_after_seconds)) => {
                    write_response_with_retry_after(&mut stream, status, content_type, &body, retry_after_seconds)
                }
                None => write_response(&mut stream, 500, "text/plain", ""),
            }
        }
    });

    (format!("http://{address}"), receiver)
}

/// Answers every request with a 307 redirect to `target`, capturing requests.
pub fn serve_redirect(target: String) -> (String, Receiver<CapturedRequest>) {
    let listener = test_listener();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = channel();

    std::thread::spawn(move || {
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let captured = read_captured_request(&mut stream);
            if sender.send(captured).is_err() {
                break;
            }
            let response = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}/redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });

    (format!("http://{address}"), receiver)
}

/// Captures one request then holds the connection open without responding.
pub fn serve_hang() -> (String, Receiver<CapturedRequest>) {
    let listener = test_listener();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = channel();

    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let captured = read_captured_request(&mut stream);
        let _ = sender.send(captured);
        std::thread::sleep(std::time::Duration::from_secs(30));
    });

    (format!("http://{address}"), receiver)
}

fn read_captured_request(stream: &mut std::net::TcpStream) -> CapturedRequest {
    let mut request = Vec::new();
    let mut buffer = [0; 1024];

    loop {
        let read = stream.read(&mut buffer).unwrap_or(0);
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);

        if let Some(head) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);

            if request.len() >= head + 4 + length {
                break;
            }
        }
    }

    parse_request(&request)
}

fn write_response(stream: &mut std::net::TcpStream, status: u16, content_type: &str, body: &str) {
    write_response_with_retry_after(stream, status, content_type, body, None);
}

fn write_response_with_retry_after(
    stream: &mut std::net::TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
    retry_after_seconds: Option<u64>,
) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Response",
    };
    let retry_after = retry_after_seconds
        .map(|seconds| format!("Retry-After: {seconds}\r\n"))
        .unwrap_or_default();
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n{retry_after}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
}

fn parse_request(request: &[u8]) -> CapturedRequest {
    let text = String::from_utf8_lossy(request);
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();

    let mut headers = HashMap::new();

    for line in &mut lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let body_text = text.find("\r\n\r\n").map(|pos| &text[pos + 4..]).unwrap_or_default();
    let body = serde_json::from_str(body_text).unwrap_or(serde_json::Value::Null);

    CapturedRequest {
        method,
        path,
        headers,
        body,
    }
}
