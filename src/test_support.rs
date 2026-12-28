// src/test_support.rs
// Minimal HTTP/1.1 server for exercising API clients against canned responses.

use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    /// Query parameters in request order (keys may repeat).
    pub query: Vec<(String, String)>,
    pub body: serde_json::Value,
}

impl Recorded {
    pub fn param(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn params(&self, key: &str) -> Vec<&str> {
        self.query
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

type Handler = dyn Fn(&Recorded) -> (u16, String) + Send + Sync;

pub struct MockServer {
    pub config: Config,
    pub token: Token,
    pub client: reqwest::Client,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl MockServer {
    pub async fn start(
        handler: impl Fn(&Recorded) -> (u16, String) + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let log = requests.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let (handler, log) = (handler.clone(), log.clone());
                tokio::spawn(async move {
                    let mut reader = BufReader::new(socket);
                    let mut head = String::new();
                    let mut length = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                        head.push_str(&line);
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).await.unwrap();
                    let mut parts = head.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_string();
                    let url = reqwest::Url::parse(&format!(
                        "http://localhost{}",
                        parts.next().unwrap_or("/")
                    ))
                    .unwrap();
                    let request = Recorded {
                        method,
                        path: url.path().to_string(),
                        headers: head
                            .lines()
                            .skip(1)
                            .filter_map(|line| line.split_once(':'))
                            .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().into()))
                            .collect(),
                        query: url.query_pairs().into_owned().collect(),
                        body: serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
                    };
                    let (status, body) = handler(&request);
                    log.lock().unwrap().push(request);
                    // 429 replies say "retry now" so rate-limit tests do not sleep.
                    let retry = if status == 429 {
                        "Retry-After: 0\r\n"
                    } else {
                        ""
                    };
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = reader.get_mut().write_all(reply.as_bytes()).await;
                });
            }
        });
        Self {
            config: Config {
                dnac_url: format!("http://{addr}"),
                username: String::new(),
                verify_ssl: true,
                credential_mode: Default::default(),
            },
            token: Token {
                value: "mock-token".into(),
                obtained_at: 0,
                expires_at: 0,
            },
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            requests,
        }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

/// Group recorded requests by path for assertions.
pub fn by_path(requests: &[Recorded]) -> BTreeMap<String, Vec<Recorded>> {
    let mut map: BTreeMap<String, Vec<Recorded>> = BTreeMap::new();
    for r in requests {
        map.entry(r.path.clone()).or_default().push(r.clone());
    }
    map
}
