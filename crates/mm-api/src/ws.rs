use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use crate::error::ApiError;
use crate::models::Post;

/// Installs the process-wide rustls CryptoProvider (aws-lc-rs, the one reqwest
/// uses) exactly once. Both aws-lc-rs and ring are compiled in, so rustls
/// cannot pick a default on its own and would panic. Safe to call repeatedly.
pub(crate) fn ensure_crypto_provider() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // Err means another provider is already installed; that is fine.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

#[derive(Debug, Clone, PartialEq)]
pub enum WsEvent {
    Hello {
        server_version: String,
        connection_id: String,
    },
    Posted(Post),
    PostEdited(Post),
    PostDeleted(Post),
    Other(String),
}

#[derive(Deserialize)]
struct RawEvent {
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    data: serde_json::Value,
}

fn decode_post(data: &serde_json::Value) -> Result<Post, ApiError> {
    let text = data
        .get("post")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::Decode("event data has no post string".into()))?;
    serde_json::from_str(text).map_err(|e| ApiError::Decode(e.to_string()))
}

/// Parses one text frame. `None` for action replies (no `event`).
pub fn parse_event(text: &str) -> Result<Option<WsEvent>, ApiError> {
    let raw: RawEvent = serde_json::from_str(text).map_err(|e| ApiError::Decode(e.to_string()))?;
    let Some(event) = raw.event else {
        return Ok(None);
    };
    let str_field = |name: &str| {
        raw.data
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    Ok(Some(match event.as_str() {
        "hello" => WsEvent::Hello {
            server_version: str_field("server_version"),
            connection_id: str_field("connection_id"),
        },
        "posted" => WsEvent::Posted(decode_post(&raw.data)?),
        "post_edited" => WsEvent::PostEdited(decode_post(&raw.data)?),
        "post_deleted" => WsEvent::PostDeleted(decode_post(&raw.data)?),
        _ => WsEvent::Other(event),
    }))
}

pub fn websocket_url(server: &Url) -> Url {
    let mut url = server.clone();
    let scheme = if server.scheme() == "https" {
        "wss"
    } else {
        "ws"
    };
    // http(s) -> ws(s) is a special-to-special change, which set_scheme allows.
    let _ = url.set_scheme(scheme);
    let mut path = url.path().to_owned();
    if !path.ends_with('/') {
        path.push('/');
    }
    path.push_str("api/v4/websocket");
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    url
}

/// WebSocket timing. The client pings every `ping_interval`; if no frame of
/// any kind (pong, ping, data) arrives for `idle_timeout`, the connection is
/// treated as dead. `connect_timeout` bounds the TCP, TLS and upgrade steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WsConfig {
    pub ping_interval: Duration,
    pub idle_timeout: Duration,
    pub connect_timeout: Duration,
}

impl Default for WsConfig {
    /// 30 s pings, 75 s idle timeout, 15 s connect timeout.
    fn default() -> Self {
        WsConfig {
            ping_interval: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(75),
            connect_timeout: Duration::from_secs(15),
        }
    }
}

pub struct WsConnection {
    stream: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    config: WsConfig,
    last_frame: Instant,
    next_ping: Instant,
}

fn connect_error(error: WsError) -> ApiError {
    match error {
        WsError::Http(response) if response.status() == StatusCode::UNAUTHORIZED => {
            ApiError::Unauthorized
        }
        other => ApiError::Network(other.to_string()),
    }
}

impl WsConnection {
    pub async fn connect(server: &Url, token: &str) -> Result<WsConnection, ApiError> {
        Self::connect_url(&websocket_url(server), token).await
    }

    /// Connects to an exact `ws(s)://` URL with the bearer token and the
    /// default `WsConfig`.
    pub async fn connect_url(url: &Url, token: &str) -> Result<WsConnection, ApiError> {
        Self::connect_url_with(url, token, WsConfig::default()).await
    }

    /// Connects to an exact `ws(s)://` URL with the bearer token. A 401 on the
    /// upgrade is `Unauthorized`; running out of `connect_timeout` is
    /// `Network("timeout")`.
    pub async fn connect_url_with(
        url: &Url,
        token: &str,
        config: WsConfig,
    ) -> Result<WsConnection, ApiError> {
        ensure_crypto_provider();
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| ApiError::InvalidUrl(e.to_string()))?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|e| ApiError::InvalidUrl(e.to_string()))?;
        auth.set_sensitive(true);
        request.headers_mut().insert("Authorization", auth);
        let (stream, _) = tokio::time::timeout(
            config.connect_timeout,
            tokio_tungstenite::connect_async(request),
        )
        .await
        .map_err(|_| ApiError::Network("timeout".into()))?
        .map_err(connect_error)?;
        let now = Instant::now();
        Ok(WsConnection {
            stream,
            config,
            last_frame: now,
            next_ping: now + config.ping_interval,
        })
    }

    /// Next parsed event; `None` when the socket closes or goes quiet for
    /// longer than the idle timeout. Sends pings as they fall due.
    /// Cancel-safe: dropping the future loses no received event.
    pub async fn next_event(&mut self) -> Option<Result<WsEvent, ApiError>> {
        loop {
            let idle_deadline = self.last_frame + self.config.idle_timeout;
            tokio::select! {
                // Frames that are already buffered win over a lapsed deadline.
                biased;
                frame = self.stream.next() => {
                    self.last_frame = Instant::now();
                    match frame? {
                        Ok(Message::Text(text)) => match parse_event(text.as_str()) {
                            Ok(None) => continue,
                            Ok(Some(event)) => return Some(Ok(event)),
                            Err(e) => return Some(Err(e)),
                        },
                        Ok(Message::Close(_)) => return None,
                        Ok(_) => continue,
                        Err(e) => return Some(Err(ApiError::Network(e.to_string()))),
                    }
                }
                _ = tokio::time::sleep_until(self.next_ping) => {
                    self.next_ping = Instant::now() + self.config.ping_interval;
                    if let Err(e) = self.stream.send(Message::Ping(Default::default())).await {
                        return Some(Err(ApiError::Network(e.to_string())));
                    }
                }
                _ = tokio::time::sleep_until(idle_deadline) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wss_connect_attempt_does_not_panic() {
        // Accept then drop, so the client gets past TCP and builds its TLS
        // config (where a missing CryptoProvider would panic).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = listener.accept().await;
        });
        let url = Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap();
        let result = WsConnection::connect(&url, "t").await;
        assert!(matches!(result, Err(ApiError::Network(_))));
    }
}
