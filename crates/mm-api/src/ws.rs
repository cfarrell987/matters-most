use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use crate::error::ApiError;
use crate::models::{
    Channel, ChannelMember, Post, Preference, Reaction, SidebarCategory, User, UserThread,
};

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

/// The `posted` event's fields that bear on notifications.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PostedMeta {
    /// The thread's followers, for a reply when the server has CRT on.
    pub followers: Option<Vec<String>>,
    /// `O`, `P`, `D` or `G`.
    pub channel_type: String,
    pub channel_display_name: String,
    /// `"@username"` of the sender.
    pub sender_name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WsEvent {
    Hello {
        server_version: String,
        connection_id: String,
    },
    /// `mentions` is empty when absent; `team_id` is `""` for DMs/GMs.
    Posted {
        post: Post,
        mentions: Vec<String>,
        team_id: String,
        meta: PostedMeta,
    },
    PostEdited(Post),
    PostDeleted(Post),
    ReactionAdded(Reaction),
    ReactionRemoved(Reaction),
    /// Someone is typing; `parent_id` is `""` for the channel itself.
    Typing {
        channel_id: String,
        parent_id: String,
        user_id: String,
    },
    ChannelsViewed {
        times: HashMap<String, i64>,
    },
    CategoriesUpdated(Vec<SidebarCategory>),
    CategoriesChanged {
        team_id: String,
    },
    /// `user_id` is `""` for direct/group channels (the observer is added).
    ChannelJoined {
        channel_id: String,
        user_id: String,
    },
    ChannelLeft {
        channel_id: String,
        user_id: String,
    },
    ChannelUpdated(Channel),
    ChannelDeleted {
        channel_id: String,
    },
    StatusChanged {
        user_id: String,
        status: String,
    },
    PreferencesChanged(Vec<Preference>),
    /// A user's profile changed; with `notify_props` when it is me.
    UserUpdated(User),
    /// My membership of a channel changed, such as its notify props.
    ChannelMemberUpdated(ChannelMember),
    ThreadUpdated {
        team_id: String,
        thread: UserThread,
    },
    ThreadFollowChanged {
        team_id: String,
        thread_id: String,
        following: bool,
        reply_count: i64,
    },
    /// `thread_id` is `None` when every thread was marked read.
    ThreadReadChanged {
        team_id: String,
        thread_id: Option<String>,
        timestamp: i64,
        unread_replies: i64,
        unread_mentions: i64,
    },
    Other(String),
}

#[derive(Deserialize)]
struct RawEvent {
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    data: serde_json::Value,
    #[serde(default)]
    broadcast: serde_json::Value,
}

/// Decodes a field whose value is itself a JSON document inside a string.
fn decode_inner<T: serde::de::DeserializeOwned>(
    data: &serde_json::Value,
    field: &str,
) -> Result<T, ApiError> {
    let text = data
        .get(field)
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::Decode(format!("event data has no {field} string")))?;
    serde_json::from_str(text).map_err(|e| ApiError::Decode(e.to_string()))
}

fn decode_post(data: &serde_json::Value) -> Result<Post, ApiError> {
    decode_inner(data, "post")
}

/// Like `decode_inner`, but also accepts the value as a plain JSON object.
fn decode_inner_or_object<T: serde::de::DeserializeOwned>(
    data: &serde_json::Value,
    field: &str,
) -> Result<T, ApiError> {
    match data.get(field) {
        Some(serde_json::Value::String(_)) => decode_inner(data, field),
        Some(value) => {
            serde_json::from_value(value.clone()).map_err(|e| ApiError::Decode(e.to_string()))
        }
        None => Err(ApiError::Decode(format!("event data has no {field}"))),
    }
}

/// A reaction event's payload; an empty `channel_id` takes the broadcast's.
fn decode_reaction(
    data: &serde_json::Value,
    broadcast: &serde_json::Value,
) -> Result<Reaction, ApiError> {
    let mut reaction: Reaction = decode_inner_or_object(data, "reaction")?;
    if reaction.channel_id.is_empty() {
        reaction.channel_id = string_in(broadcast, "channel_id");
    }
    Ok(reaction)
}

fn int_in(value: &serde_json::Value, name: &str) -> i64 {
    value
        .get(name)
        .and_then(serde_json::Value::as_i64)
        .unwrap_or_default()
}

fn string_in(value: &serde_json::Value, name: &str) -> String {
    value
        .get(name)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

/// `name` from `first`, or from `second` when `first` lacks it or has it empty.
fn either_of(first: &serde_json::Value, second: &serde_json::Value, name: &str) -> String {
    let value = string_in(first, name);
    if value.is_empty() {
        string_in(second, name)
    } else {
        value
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Parses one text frame. `None` for action replies (no `event`).
pub fn parse_event(text: &str) -> Result<Option<WsEvent>, ApiError> {
    let raw: RawEvent = serde_json::from_str(text).map_err(|e| ApiError::Decode(e.to_string()))?;
    let Some(event) = raw.event else {
        return Ok(None);
    };
    let data = &raw.data;
    let broadcast = &raw.broadcast;
    let str_field = |name: &str| string_in(data, name);
    let either = |name: &str, fallback: &serde_json::Value| either_of(data, fallback, name);
    Ok(Some(match event.as_str() {
        "hello" => WsEvent::Hello {
            server_version: str_field("server_version"),
            connection_id: str_field("connection_id"),
        },
        "posted" => {
            // Absent mentions mean none. Malformed ones (null, not a string,
            // bad JSON) also mean none rather than losing the whole post.
            let mentions = match data.get("mentions") {
                None => Vec::new(),
                Some(_) => decode_inner(data, "mentions").unwrap_or_else(|error| {
                    tracing::debug!(%error, "ignoring undecodable posted mentions");
                    Vec::new()
                }),
            };
            let followers = data.get("followers").and_then(|_| {
                decode_inner(data, "followers")
                    .map_err(|error| tracing::debug!(%error, "ignoring undecodable followers"))
                    .ok()
            });
            WsEvent::Posted {
                post: decode_post(data)?,
                mentions,
                team_id: str_field("team_id"),
                meta: PostedMeta {
                    followers,
                    channel_type: str_field("channel_type"),
                    channel_display_name: str_field("channel_display_name"),
                    sender_name: str_field("sender_name"),
                },
            }
        }
        "post_edited" => WsEvent::PostEdited(decode_post(data)?),
        "post_deleted" => WsEvent::PostDeleted(decode_post(data)?),
        "reaction_added" => WsEvent::ReactionAdded(decode_reaction(data, broadcast)?),
        "reaction_removed" => WsEvent::ReactionRemoved(decode_reaction(data, broadcast)?),
        "typing" => WsEvent::Typing {
            channel_id: string_in(broadcast, "channel_id"),
            parent_id: str_field("parent_id"),
            user_id: str_field("user_id"),
        },
        "multiple_channels_viewed" => {
            let times = data
                .get("channel_times")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| ApiError::Decode(e.to_string()))?
                .unwrap_or_default();
            WsEvent::ChannelsViewed { times }
        }
        "channel_viewed" => WsEvent::ChannelsViewed {
            times: HashMap::from([(str_field("channel_id"), now_ms())]),
        },
        "sidebar_category_updated" => {
            WsEvent::CategoriesUpdated(decode_inner(data, "updatedCategories")?)
        }
        "sidebar_category_created"
        | "sidebar_category_deleted"
        | "sidebar_category_order_updated" => WsEvent::CategoriesChanged {
            team_id: either_of(broadcast, data, "team_id"),
        },
        "direct_added" | "group_added" => WsEvent::ChannelJoined {
            channel_id: string_in(broadcast, "channel_id"),
            user_id: String::new(),
        },
        "user_added" => WsEvent::ChannelJoined {
            channel_id: either("channel_id", broadcast),
            user_id: str_field("user_id"),
        },
        "user_removed" => WsEvent::ChannelLeft {
            channel_id: either("channel_id", broadcast),
            user_id: either("user_id", broadcast),
        },
        "channel_updated" => WsEvent::ChannelUpdated(decode_inner(data, "channel")?),
        "channel_deleted" => WsEvent::ChannelDeleted {
            channel_id: str_field("channel_id"),
        },
        "status_change" => WsEvent::StatusChanged {
            user_id: str_field("user_id"),
            status: str_field("status"),
        },
        "user_updated" => WsEvent::UserUpdated(decode_inner_or_object(data, "user")?),
        "channel_member_updated" => {
            WsEvent::ChannelMemberUpdated(decode_inner_or_object(data, "channelMember")?)
        }
        "preferences_changed" => WsEvent::PreferencesChanged(decode_inner(data, "preferences")?),
        "thread_updated" => WsEvent::ThreadUpdated {
            team_id: either_of(broadcast, data, "team_id"),
            thread: decode_inner_or_object(data, "thread")?,
        },
        "thread_follow_changed" => WsEvent::ThreadFollowChanged {
            team_id: either_of(broadcast, data, "team_id"),
            thread_id: str_field("thread_id"),
            following: data
                .get("state")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or_default(),
            reply_count: int_in(data, "reply_count"),
        },
        "thread_read_changed" => WsEvent::ThreadReadChanged {
            team_id: either_of(broadcast, data, "team_id"),
            thread_id: Some(str_field("thread_id")).filter(|id| !id.is_empty()),
            timestamp: int_in(data, "timestamp"),
            unread_replies: int_in(data, "unread_replies"),
            unread_mentions: int_in(data, "unread_mentions"),
        },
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
