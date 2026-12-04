//! Email fakes for the digest tests: a local SMTP server (HookForms' tests/email.rs listener), a fake relay that
//! records what GitNotify signs, the Worker's email vectors, and a log capture. Nothing here reaches the network.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// The Worker's vectors (`scripts/email-vectors.ts`).
pub fn vectors() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/email.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// One vector email by name: `(payload, body, subject, html, text)`.
pub fn email_vector(name: &str) -> (Value, String, String, String, String) {
    let v = vectors();
    let e = v["emails"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("vector {name}"))
        .clone();
    let s = |k: &str| e[k].as_str().unwrap().to_string();
    (
        e["payload"].clone(),
        s("body"),
        s("subject"),
        s("html"),
        s("text"),
    )
}

#[derive(Debug, Clone, Default)]
pub struct Mail {
    pub auth: Option<String>,
    pub from: String,
    pub rcpt: Vec<String>,
    pub data: String,
}

/// A local SMTP server on 127.0.0.1. `fail` answers every `MAIL FROM` with 550.
pub async fn smtp_server(fail: bool) -> (u16, Arc<Mutex<Vec<Mail>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mails: Arc<Mutex<Vec<Mail>>> = Arc::default();
    let store = mails.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let store = store.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"220 test ESMTP\r\n").await.unwrap();
                let mut mail = Mail::default();
                while let Ok(Some(line)) = lines.next_line().await {
                    let upper = line.to_ascii_uppercase();
                    let reply: &[u8] = if upper.starts_with("EHLO") {
                        b"250-test\r\n250 AUTH PLAIN LOGIN\r\n"
                    } else if upper.starts_with("AUTH") {
                        mail.auth = Some(line.clone());
                        b"235 ok\r\n"
                    } else if upper.starts_with("MAIL FROM") {
                        mail.from = line.clone();
                        if fail {
                            b"550 mailbox unavailable for someone@example.com\r\n"
                        } else {
                            b"250 ok\r\n"
                        }
                    } else if upper.starts_with("RCPT TO") {
                        mail.rcpt.push(line.clone());
                        b"250 ok\r\n"
                    } else if upper == "DATA" {
                        w.write_all(b"354 go\r\n").await.unwrap();
                        while let Ok(Some(l)) = lines.next_line().await {
                            if l == "." {
                                break;
                            }
                            mail.data.push_str(l.strip_prefix('.').unwrap_or(&l));
                            mail.data.push('\n');
                        }
                        store.lock().unwrap().push(std::mem::take(&mut mail));
                        b"250 queued\r\n"
                    } else if upper == "QUIT" {
                        w.write_all(b"221 bye\r\n").await.ok();
                        break;
                    } else if upper.starts_with("RSET") {
                        b"250 ok\r\n"
                    } else {
                        b"502 no\r\n"
                    };
                    w.write_all(reply).await.unwrap();
                }
            });
        }
    });
    (port, mails)
}

/// The parts of a `multipart/alternative` message as (content type, decoded body), in order. Handles 7bit,
/// quoted-printable and base64 parts (HookForms' tests/email.rs).
pub fn mime_parts(message: &str) -> Vec<(String, String)> {
    use base64::Engine;
    let message = message.replace("\r\n", "\n");
    assert!(
        message.contains("Content-Type: multipart/alternative"),
        "{message}"
    );
    let boundary = message
        .split("boundary=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("boundary");
    let delimiter = format!("--{boundary}");
    let mut out = Vec::new();
    for chunk in message.split(&delimiter).skip(1) {
        if chunk.starts_with("--") {
            break;
        }
        let (head, body) = chunk.trim_start_matches('\n').split_once("\n\n").unwrap();
        let header = |name: &str| {
            head.lines()
                .find_map(|l| l.strip_prefix(name))
                .map(|v| v.trim().to_string())
                .unwrap_or_default()
        };
        let ctype = header("Content-Type:");
        let ctype = ctype.split(';').next().unwrap().to_string();
        let body = body.strip_suffix('\n').unwrap_or(body);
        let decoded = match header("Content-Transfer-Encoding:").as_str() {
            "base64" => {
                let joined: String = body.split_whitespace().collect();
                String::from_utf8(
                    base64::engine::general_purpose::STANDARD
                        .decode(joined)
                        .unwrap(),
                )
                .unwrap()
            }
            "quoted-printable" => {
                let joined = body.replace("=\n", "").replace('\n', "\r\n");
                let bytes = joined.as_bytes();
                let mut buf = Vec::new();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'=' && i + 2 < bytes.len() {
                        let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                        buf.push(u8::from_str_radix(hex, 16).unwrap());
                        i += 3;
                    } else {
                        buf.push(bytes[i]);
                        i += 1;
                    }
                }
                String::from_utf8(buf).unwrap()
            }
            _ => body.to_string(),
        };
        out.push((ctype, decoded));
    }
    out
}

/// One request the fake relay received.
#[derive(Debug, Clone)]
pub struct RelayHit {
    pub method: String,
    pub path: String,
    pub timestamp: String,
    pub id: String,
    pub signature: String,
    pub user_agent: String,
    pub content_type: String,
    pub body: String,
}

/// What the fake relay answers next: a status and a JSON body. `302` adds a `location` to itself.
#[derive(Clone)]
pub struct RelayFake {
    pub base: String,
    pub hits: Arc<Mutex<Vec<RelayHit>>>,
    pub answers: Arc<Mutex<Vec<(u16, Value)>>>,
    /// Sleeps this long before answering, for the timeout test.
    pub delay_ms: Arc<Mutex<u64>>,
}

impl RelayFake {
    /// The relay at `http://127.0.0.1:<port>`: tests build its `https://` address with `Email`'s test resolver
    /// left out, so they hand `base` to `post_relay` directly. Answers 202 `{"sent": true}` unless told otherwise.
    pub async fn start() -> RelayFake {
        let hits: Arc<Mutex<Vec<RelayHit>>> = Arc::default();
        let answers: Arc<Mutex<Vec<(u16, Value)>>> = Arc::default();
        let delay_ms: Arc<Mutex<u64>> = Arc::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (h, a, d) = (hits.clone(), answers.clone(), delay_ms.clone());
        let app = Router::new().fallback(
            move |method: axum::http::Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let (h, a, d) = (h.clone(), a.clone(), d.clone());
                async move {
                    let get = |n: &str| {
                        headers
                            .get(n)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string()
                    };
                    h.lock().unwrap().push(RelayHit {
                        method: method.to_string(),
                        path: uri.path().to_string(),
                        timestamp: get("x-gitnotify-timestamp"),
                        id: get("x-gitnotify-id"),
                        signature: get("x-gitnotify-signature"),
                        user_agent: get("user-agent"),
                        content_type: get("content-type"),
                        body: String::from_utf8_lossy(&body).into_owned(),
                    });
                    let wait = *d.lock().unwrap();
                    if wait > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
                    }
                    let next = {
                        let mut a = a.lock().unwrap();
                        if a.is_empty() {
                            (202, json!({"sent": true}))
                        } else {
                            a.remove(0)
                        }
                    };
                    let mut response: Response =
                        (StatusCode::from_u16(next.0).unwrap(), axum::Json(next.1)).into_response();
                    if next.0 == 302 {
                        response
                            .headers_mut()
                            .insert("location", "/elsewhere".parse().unwrap());
                    }
                    response
                }
            },
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        RelayFake {
            base,
            hits,
            answers,
            delay_ms,
        }
    }

    pub fn answer(&self, status: u16, body: Value) {
        self.answers.lock().unwrap().push((status, body));
    }

    pub fn hits(&self) -> Vec<RelayHit> {
        self.hits.lock().unwrap().clone()
    }
}

/// Captures what the fmt subscriber writes on this thread, for the no-secrets-in-logs checks.
#[derive(Clone, Default)]
pub struct Logs(pub Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

thread_local! {
    pub static CAPTURE: std::cell::RefCell<Option<Logs>> = const { std::cell::RefCell::new(None) };
}

pub struct ThreadLogs;

impl std::io::Write for ThreadLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        CAPTURE.with(|c| {
            if let Some(logs) = c.borrow_mut().as_mut() {
                std::io::Write::write_all(logs, buf)?;
            }
            Ok(buf.len())
        })
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ThreadLogs {
    type Writer = ThreadLogs;
    fn make_writer(&'a self) -> ThreadLogs {
        ThreadLogs
    }
}

/// Starts capturing this thread's logs (the subscriber is installed once per test binary).
pub fn capture_logs() -> Logs {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_writer(ThreadLogs)
            .with_ansi(false)
            .with_env_filter("gitnotify=trace")
            .init();
    });
    let logs = Logs::default();
    CAPTURE.with(|c| *c.borrow_mut() = Some(logs.clone()));
    logs
}

impl Logs {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}
