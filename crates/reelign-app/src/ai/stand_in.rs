//! Loopback stand-ins for the services AI timing talks to.

use std::sync::{Arc, Mutex};

use reqwest::Url;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

pub(crate) struct Service {
    pub url: Url,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    task: JoinHandle<()>,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Service {
    /// `answer` gets the head and the body of each request.
    pub async fn start(
        answer: impl Fn(&str, &str) -> Vec<u8> + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1/responses", listener.local_addr()?);
        let requests = Arc::new(Mutex::new(vec![]));
        let (log, answer) = (requests.clone(), Arc::new(answer));
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (log, answer) = (log.clone(), answer.clone());
                tokio::spawn(async move {
                    let mut data = vec![];
                    let mut buffer = [0; 4096];
                    let (head, body) = loop {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => data.extend_from_slice(&buffer[..n]),
                        }
                        let text = String::from_utf8_lossy(&data).into_owned();
                        let Some((head, body)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        let head = head.to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "));
                        if length.is_none_or(|n| n.parse() == Ok(body.len())) {
                            break (head, body.to_owned());
                        }
                    };
                    let reply = answer(&head, &body);
                    if let Ok(mut log) = log.lock() {
                        log.push((head, body));
                    }
                    let _ = socket.write_all(&reply).await;
                });
            }
        });
        Ok(Self {
            url: Url::parse(&url).map_err(std::io::Error::other)?,
            requests,
            task,
        })
    }

    pub fn requests(&self) -> Vec<(String, String)> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }
}

pub(crate) fn reply(status: &str, body: impl AsRef<[u8]>) -> Vec<u8> {
    let body = body.as_ref();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

pub(crate) fn refusal(status: &str, code: &str) -> Vec<u8> {
    let body = json!({"error": {"code": code, "type": "test", "message": "private-key"}});
    reply(&format!("{status}\r\nRetry-After: 0"), body.to_string())
}

/// An answer in OpenAI's format with these pairs of line and phrase numbers.
pub(crate) fn matches(pairs: impl IntoIterator<Item = (usize, usize)>) -> Vec<u8> {
    let pairs: Vec<Value> = pairs
        .into_iter()
        .map(|(line, phrase)| json!({"line": line, "phrase": phrase}))
        .collect();
    let text = json!({"matches": pairs}).to_string();
    let body = json!({"status": "completed", "output": [
        {"type": "reasoning", "content": null},
        {"type": "message", "content": [{"type": "output_text", "text": text}]},
    ]});
    reply("200 OK", body.to_string())
}

/// Numbers and texts of the spoken phrases or the subtitle lines in a request.
pub(crate) fn listed(body: &str, kind: char) -> Vec<(usize, String)> {
    let request: Value = serde_json::from_str(body).unwrap_or_default();
    let input = request["input"].as_str().unwrap_or_default();
    let entries = input.lines().filter_map(|line| {
        let (number, rest) = line.strip_prefix(kind)?.split_once(" | ")?;
        Some((number.parse().ok()?, rest.split_once(" | ")?.1.to_owned()))
    });
    entries.collect()
}

/// Match every line to the phrase with the same words.
pub(crate) fn honest(body: &str) -> Vec<u8> {
    let spoken = listed(body, 'S');
    matches(listed(body, 'L').into_iter().map(|(line, text)| {
        let phrase = spoken.iter().find(|(_, words)| *words == text);
        (line, phrase.map_or(0, |(number, _)| *number))
    }))
}
