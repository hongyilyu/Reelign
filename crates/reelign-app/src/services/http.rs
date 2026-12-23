use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{Client, RequestBuilder, StatusCode, Url, header};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;

use super::{Failure, Remote};
use crate::comparison::FILE_LIMIT;

pub(super) fn client() -> Remote<Client> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent(concat!("Reelign v", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| Failure::Unavailable)
}

pub(super) fn header_value(secret: &SecretString) -> Remote<header::HeaderValue> {
    let mut value = header::HeaderValue::from_str(secret.expose_secret())
        .map_err(|_| Failure::Configuration)?;
    value.set_sensitive(true);
    Ok(value)
}

pub(super) fn origin(url: &Url) -> bool {
    url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.query().is_none()
        && url.path() == "/"
        && (url.scheme() == "https"
            || (url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))))
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn retry_at(headers: &header::HeaderMap) -> u64 {
    let now = now();
    headers
        .get(header::RETRY_AFTER)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| {
            s.parse::<u64>()
                .map(|seconds| now.saturating_add(seconds))
                .ok()
                .or_else(|| {
                    httpdate::parse_http_date(s)
                        .ok()?
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_secs())
                })
        })
        .unwrap_or(now + 60)
        .min(now + 86_400)
}

pub(super) fn retry_time(until: u64) -> String {
    let time = UNIX_EPOCH + Duration::from_secs(until.min(253_402_300_799));
    httpdate::fmt_http_date(time)
}

pub(super) async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Remote<T> {
    let body = read(request.header(header::ACCEPT, "application/json"), false).await?;
    serde_json::from_slice(&body).map_err(|_| Failure::InvalidResponse)
}

pub(super) async fn ticket<T: DeserializeOwned>(request: RequestBuilder) -> Remote<T> {
    let body = read(request.header(header::ACCEPT, "application/json"), true).await?;
    serde_json::from_slice(&body).map_err(|_| Failure::InvalidResponse)
}

pub(super) async fn download(request: RequestBuilder) -> Remote<Vec<u8>> {
    read(request, true).await
}

// Never format transport errors, response bodies or URLs. SubDL authenticates its query
// and OpenSubtitles returns a signed link.
async fn read(request: RequestBuilder, download: bool) -> Remote<Vec<u8>> {
    let mut response = request.send().await.map_err(|_| Failure::Unavailable)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Failure::Access),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::NOT_ACCEPTABLE => {
            return Err(Failure::Throttled(retry_at(response.headers())));
        }
        StatusCode::NOT_FOUND | StatusCode::GONE if download => return Err(Failure::Expired),
        _ => return Err(Failure::Unavailable),
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Unavailable)? {
        if data.len() + chunk.len() > FILE_LIMIT as usize {
            return Err(Failure::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() && download {
        return Err(Failure::Expired);
    }
    Ok(data)
}
