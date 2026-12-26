use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, header};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;

use super::{Cooldown, Failure, Remote};
use crate::comparison::FILE_LIMIT;

pub(crate) fn client() -> Remote<Client> {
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

/// How long the service asks to be left alone.
pub(crate) fn retry_after(headers: &header::HeaderMap) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let until = httpdate::parse_http_date(value).ok()?;
    Some(until.duration_since(SystemTime::now()).unwrap_or_default())
}

fn retry_at(headers: &header::HeaderMap) -> u64 {
    let wait = retry_after(headers).map_or(60, |wait| wait.as_secs());
    now() + wait.min(86_400)
}

pub(super) fn retry_time(until: u64) -> String {
    let time = UNIX_EPOCH + Duration::from_secs(until.min(253_402_300_799));
    httpdate::fmt_http_date(time)
}

pub(super) async fn json<T: DeserializeOwned>(
    cooldown: &Cooldown,
    request: RequestBuilder,
) -> Remote<T> {
    let request = request.header(header::ACCEPT, "application/json");
    let body = read(cooldown, request, false).await?;
    serde_json::from_slice(&body).map_err(|_| Failure::InvalidResponse)
}

pub(super) async fn ticket<T: DeserializeOwned>(
    cooldown: &Cooldown,
    request: RequestBuilder,
) -> Remote<T> {
    let request = request.header(header::ACCEPT, "application/json");
    let body = read(cooldown, request, true).await?;
    serde_json::from_slice(&body).map_err(|_| Failure::InvalidResponse)
}

pub(super) async fn download(cooldown: &Cooldown, request: RequestBuilder) -> Remote<Vec<u8>> {
    read(cooldown, request, true).await
}

// Never format transport errors, response bodies or URLs. SubDL authenticates its query
// and OpenSubtitles returns a signed link.
async fn read(cooldown: &Cooldown, request: RequestBuilder, download: bool) -> Remote<Vec<u8>> {
    let response = cooldown.send(request).await?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Failure::Access),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::NOT_ACCEPTABLE => {
            let until = retry_at(response.headers());
            // OpenSubtitles also answers 406 for an unknown file. Only a used-up day names its
            // reset, which is at midnight UTC.
            if download
                && let Ok(body) = limited(response).await
                && String::from_utf8_lossy(&body).contains("reset_time_utc")
            {
                return Err(Failure::Quota((now() / 86_400 + 1) * 86_400));
            }
            return Err(Failure::Throttled(until));
        }
        StatusCode::NOT_FOUND | StatusCode::GONE if download => return Err(Failure::Expired),
        _ => return Err(Failure::Unavailable),
    }
    let data = limited(response).await?;
    if data.is_empty() && download {
        return Err(Failure::Expired);
    }
    Ok(data)
}

pub(crate) async fn limited(mut response: Response) -> Remote<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Unavailable)? {
        if data.len() + chunk.len() > FILE_LIMIT as usize {
            return Err(Failure::TooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
