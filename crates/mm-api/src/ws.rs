use futures_util::StreamExt;
use serde::Deserialize;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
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

pub struct WsConnection {
    stream: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
}

impl WsConnection {
    pub async fn connect(server: &Url, token: &str) -> Result<WsConnection, ApiError> {
        Self::connect_url(&websocket_url(server), token).await
    }

    /// Connects to an exact `ws(s)://` URL with the bearer token.
    pub async fn connect_url(url: &Url, token: &str) -> Result<WsConnection, ApiError> {
        ensure_crypto_provider();
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| ApiError::InvalidUrl(e.to_string()))?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|e| ApiError::InvalidUrl(e.to_string()))?;
        auth.set_sensitive(true);
        request.headers_mut().insert("Authorization", auth);
        let (stream, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        Ok(WsConnection { stream })
    }

    /// Next parsed event; `None` when the socket closes.
    pub async fn next_event(&mut self) -> Option<Result<WsEvent, ApiError>> {
        loop {
            match self.stream.next().await? {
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
