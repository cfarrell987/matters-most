//! Raw-bytes media fetching: authenticated server endpoints, and an
//! unauthenticated client for external image URLs.

use std::time::Duration;

use reqwest::Response;
use reqwest::redirect::Policy;
use url::Url;

use crate::client::{CONNECT_TIMEOUT, Client, READ_TIMEOUT, USER_AGENT};
use crate::error::ApiError;

/// Largest media body either fetch path will read.
pub const MAX_MEDIA_BYTES: usize = 64 * 1024 * 1024;

/// Bounds a whole media download. Generous: a 64 MB image on an ordinary
/// link takes minutes, and a stalled one is caught by the read timeout.
pub const MEDIA_TOTAL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Timeouts of a media download.
#[derive(Debug, Clone, Copy)]
pub struct MediaTimeouts {
    /// Establishing the TCP + TLS connection.
    pub connect: Duration,
    /// Longest wait for any read; resets after each one, so a slow but
    /// steady body never trips it.
    pub read: Duration,
    /// The whole request, body included.
    pub total: Duration,
}

impl Default for MediaTimeouts {
    fn default() -> Self {
        MediaTimeouts {
            connect: CONNECT_TIMEOUT,
            read: READ_TIMEOUT,
            total: MEDIA_TOTAL_TIMEOUT,
        }
    }
}

const MAX_REDIRECTS: usize = 5;

/// Streams the body chunk by chunk, failing once it passes `MAX_MEDIA_BYTES`.
pub(crate) async fn read_capped(mut response: Response) -> Result<Vec<u8>, ApiError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| ApiError::Network(e.to_string()))?
    {
        if body.len() + chunk.len() > MAX_MEDIA_BYTES {
            return Err(ApiError::Decode("too large".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

impl Client {
    /// `GET files/{id}/preview` (a JPEG preview of an image file).
    pub async fn file_preview(&self, file_id: &str) -> Result<Vec<u8>, ApiError> {
        self.get_bytes(&format!("files/{file_id}/preview")).await
    }

    /// `GET emoji/{id}/image` (the stored custom emoji image).
    pub async fn emoji_image(&self, emoji_id: &str) -> Result<Vec<u8>, ApiError> {
        self.get_bytes(&format!("emoji/{emoji_id}/image")).await
    }
}

/// Fetches images from arbitrary hosts. It never carries the session token.
#[derive(Clone)]
pub struct ExternalFetcher {
    http: reqwest::Client,
}

impl ExternalFetcher {
    pub fn new() -> Result<Self, ApiError> {
        Self::with_timeouts(MediaTimeouts::default())
    }

    pub fn with_timeouts(timeouts: MediaTimeouts) -> Result<Self, ApiError> {
        crate::ws::ensure_crypto_provider();
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(timeouts.connect)
            .read_timeout(timeouts.read)
            .timeout(timeouts.total)
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() > MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else if matches!(attempt.url().scheme(), "http" | "https") {
                    attempt.follow()
                } else {
                    attempt.error("redirect to a non-http url")
                }
            }))
            .build()
            .map_err(|e| ApiError::Network(e.to_string()))?;
        Ok(ExternalFetcher { http })
    }

    pub async fn fetch(&self, url: &str) -> Result<Vec<u8>, ApiError> {
        let parsed = Url::parse(url).map_err(|e| ApiError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(ApiError::InvalidUrl(format!("unsupported url: {url}")));
        }
        let response = self
            .http
            .get(parsed)
            .send()
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(ApiError::Http {
                status: status.as_u16(),
                id: String::new(),
                message: status.canonical_reason().unwrap_or("").to_string(),
            });
        }
        read_capped(response).await
    }
}
