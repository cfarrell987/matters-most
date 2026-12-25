use std::time::Duration;

use reqwest::{Response, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use url::Url;

use crate::error::{ApiError, MFA_REQUIRED_ERROR_ID};
use crate::models::{
    ApiErrorBody, Channel, ChannelMember, ClientConfig, CustomEmoji, Post, PostList, Preference,
    Reaction, SidebarCategories, SidebarCategory, Team, TeamUnread, User, UserStatus, UserThread,
    UserThreadList,
};

/// Trims, defaults to https, keeps any subpath, and ensures a trailing slash.
pub fn normalize_server_url(input: &str) -> Result<Url, ApiError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ApiError::InvalidUrl("empty".into()));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let mut url = Url::parse(&with_scheme).map_err(|e| ApiError::InvalidUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ApiError::InvalidUrl(format!("unsupported url: {trimmed}")));
    }
    url.set_query(None);
    url.set_fragment(None);
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

/// Percent-encodes everything but RFC 3986 unreserved bytes, so `+` goes out
/// as `%2B` (the `url` crate leaves it bare in a path).
fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn push_collapsed(query: &mut Vec<(&'static str, String)>, collapsed: bool) {
    if collapsed {
        query.push(("collapsedThreads", "true".to_string()));
        query.push(("collapsedThreadsExtended", "true".to_string()));
    }
}

pub(crate) const USER_AGENT: &str = concat!("matters-most/", env!("CARGO_PKG_VERSION"));

/// Bounds establishing a TCP + TLS connection for a REST call.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds a whole REST call, including reading the body. Media downloads
/// raise it per request to `MEDIA_TOTAL_TIMEOUT`.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait for any single read. No tighter than `REQUEST_TIMEOUT` for
/// JSON calls; it bounds a stalled media download.
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    server: Url,
    api_base: Url,
    token: Option<String>,
}

impl Client {
    pub fn new(server: &str) -> Result<Client, ApiError> {
        crate::ws::ensure_crypto_provider();
        let server = normalize_server_url(server)?;
        let api_base = server
            .join("api/v4/")
            .map_err(|e| ApiError::InvalidUrl(e.to_string()))?;
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| ApiError::Network(e.to_string()))?;
        Ok(Client {
            http,
            server,
            api_base,
            token: None,
        })
    }

    pub fn server_url(&self) -> &Url {
        &self.server
    }

    /// Opens the event WebSocket; requires a token.
    pub async fn websocket(&self) -> Result<crate::ws::WsConnection, ApiError> {
        let token = self.token().ok_or(ApiError::Unauthorized)?;
        crate::ws::WsConnection::connect(&self.server, token).await
    }

    pub fn with_token(mut self, token: String) -> Client {
        self.token = Some(token);
        self
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub async fn login(
        &mut self,
        login_id: &str,
        password: &str,
        mfa_token: Option<&str>,
    ) -> Result<User, ApiError> {
        #[derive(Serialize)]
        struct LoginRequest<'a> {
            login_id: &'a str,
            password: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            token: Option<&'a str>,
        }
        let response = self
            .send(
                self.http
                    .post(self.endpoint("users/login")?)
                    .json(&LoginRequest {
                        login_id,
                        password,
                        token: mfa_token,
                    }),
            )
            .await?;
        let token = response
            .headers()
            .get("Token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| ApiError::Decode("missing Token header".into()))?;
        let user = Self::decode(response).await?;
        self.token = Some(token);
        Ok(user)
    }

    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        let request = self.http.get(self.endpoint(path)?);
        Self::decode(self.send(request).await?).await
    }

    /// Authenticated GET returning the raw body, capped at `MAX_MEDIA_BYTES`.
    /// Media gets the longer total timeout; the read timeout still catches
    /// a stall.
    pub(crate) async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, ApiError> {
        let request = self
            .http
            .get(self.endpoint(path)?)
            .timeout(crate::media::MEDIA_TOTAL_TIMEOUT);
        crate::media::read_capped(self.send(request).await?).await
    }

    pub(crate) async fn get_with_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, ApiError> {
        let mut url = self.endpoint(path)?;
        url.query_pairs_mut().extend_pairs(query);
        let request = self.http.get(url);
        Self::decode(self.send(request).await?).await
    }

    pub(crate) async fn post<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ApiError> {
        let request = self.http.post(self.endpoint(path)?).json(body);
        Self::decode(self.send(request).await?).await
    }

    pub(crate) async fn put<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ApiError> {
        let request = self.http.put(self.endpoint(path)?).json(body);
        Self::decode(self.send(request).await?).await
    }

    pub(crate) async fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        let request = self.http.delete(self.endpoint(path)?);
        Self::decode(self.send(request).await?).await
    }

    /// `GET system/ping`; needs no session.
    pub async fn ping(&self) -> Result<(), ApiError> {
        let _: serde_json::Value = self.get("system/ping").await?;
        Ok(())
    }

    pub async fn me(&self) -> Result<User, ApiError> {
        self.get("users/me").await
    }

    pub async fn my_teams(&self) -> Result<Vec<Team>, ApiError> {
        self.get("users/me/teams").await
    }

    pub async fn my_channels(&self, team_id: &str) -> Result<Vec<Channel>, ApiError> {
        self.get(&format!("users/me/teams/{team_id}/channels"))
            .await
    }

    pub async fn users_by_ids(&self, ids: &[String]) -> Result<Vec<User>, ApiError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.post("users/ids", ids).await
    }

    /// `collapsed` asks for Collapsed Reply Threads shape: roots only, with
    /// reply counts and participants.
    pub async fn channel_posts(
        &self,
        channel_id: &str,
        page: u32,
        per_page: u32,
        collapsed: bool,
    ) -> Result<PostList, ApiError> {
        let mut query = vec![
            ("page", page.to_string()),
            ("per_page", per_page.to_string()),
        ];
        push_collapsed(&mut query, collapsed);
        self.get_with_query(&format!("channels/{channel_id}/posts"), &query)
            .await
    }

    pub async fn channel_posts_since(
        &self,
        channel_id: &str,
        since_ms: i64,
        collapsed: bool,
    ) -> Result<PostList, ApiError> {
        let mut query = vec![("since", since_ms.to_string())];
        push_collapsed(&mut query, collapsed);
        self.get_with_query(&format!("channels/{channel_id}/posts"), &query)
            .await
    }

    /// The whole thread, root and replies, oldest first.
    pub async fn post_thread(&self, root_id: &str) -> Result<PostList, ApiError> {
        self.get(&format!("posts/{root_id}/thread")).await
    }

    /// The Threads inbox page: `before` is the last thread id of the previous
    /// page. `totals_only` returns just the counts.
    pub async fn user_threads(
        &self,
        user_id: &str,
        team_id: &str,
        before: Option<&str>,
        per_page: u32,
        totals_only: bool,
    ) -> Result<UserThreadList, ApiError> {
        let mut query = vec![
            ("extended", "true".to_string()),
            ("per_page", per_page.to_string()),
        ];
        if let Some(before) = before {
            query.push(("before", before.to_string()));
        }
        if totals_only {
            query.push(("totalsOnly", "true".to_string()));
        }
        self.get_with_query(&format!("users/{user_id}/teams/{team_id}/threads"), &query)
            .await
    }

    pub async fn user_thread(
        &self,
        user_id: &str,
        team_id: &str,
        thread_id: &str,
    ) -> Result<UserThread, ApiError> {
        self.get(&format!(
            "users/{user_id}/teams/{team_id}/threads/{thread_id}"
        ))
        .await
    }

    /// Follows (`PUT`) or unfollows (`DELETE`) a thread.
    pub async fn set_thread_following(
        &self,
        user_id: &str,
        team_id: &str,
        thread_id: &str,
        follow: bool,
    ) -> Result<(), ApiError> {
        let path = format!("users/{user_id}/teams/{team_id}/threads/{thread_id}/following");
        let _: serde_json::Value = if follow {
            self.put(&path, &serde_json::json!({})).await?
        } else {
            self.delete(&path).await?
        };
        Ok(())
    }

    pub async fn mark_thread_read(
        &self,
        user_id: &str,
        team_id: &str,
        thread_id: &str,
        at_ms: i64,
    ) -> Result<UserThread, ApiError> {
        self.put(
            &format!("users/{user_id}/teams/{team_id}/threads/{thread_id}/read/{at_ms}"),
            &serde_json::json!({}),
        )
        .await
    }

    pub async fn save_preferences(
        &self,
        user_id: &str,
        preferences: &[Preference],
    ) -> Result<(), ApiError> {
        let _: serde_json::Value = self
            .put(&format!("users/{user_id}/preferences"), preferences)
            .await?;
        Ok(())
    }

    pub async fn create_post(
        &self,
        channel_id: &str,
        message: &str,
        root_id: Option<&str>,
    ) -> Result<Post, ApiError> {
        let mut body = serde_json::json!({ "channel_id": channel_id, "message": message });
        if let Some(root_id) = root_id {
            body["root_id"] = root_id.into();
        }
        self.post("posts", &body).await
    }

    pub async fn add_reaction(
        &self,
        user_id: &str,
        post_id: &str,
        emoji_name: &str,
    ) -> Result<Reaction, ApiError> {
        let body = serde_json::json!({
            "user_id": user_id, "post_id": post_id, "emoji_name": emoji_name,
        });
        self.post("reactions", &body).await
    }

    pub async fn remove_reaction(
        &self,
        user_id: &str,
        post_id: &str,
        emoji_name: &str,
    ) -> Result<(), ApiError> {
        let path = format!(
            "users/{user_id}/posts/{post_id}/reactions/{}",
            encode_segment(emoji_name)
        );
        let url = self.endpoint(&path)?;
        let request = self.http.delete(url);
        let _: serde_json::Value = Self::decode(self.send(request).await?).await?;
        Ok(())
    }

    pub async fn patch_post(&self, post_id: &str, message: &str) -> Result<Post, ApiError> {
        self.put(
            &format!("posts/{post_id}/patch"),
            &serde_json::json!({ "message": message }),
        )
        .await
    }

    pub async fn delete_post(&self, post_id: &str) -> Result<(), ApiError> {
        let _: serde_json::Value = self.delete(&format!("posts/{post_id}")).await?;
        Ok(())
    }

    /// `parent_id` is `""` for the channel itself.
    pub async fn publish_typing(
        &self,
        user_id: &str,
        channel_id: &str,
        parent_id: &str,
    ) -> Result<(), ApiError> {
        let body = serde_json::json!({ "channel_id": channel_id, "parent_id": parent_id });
        let _: serde_json::Value = self.post(&format!("users/{user_id}/typing"), &body).await?;
        Ok(())
    }

    pub async fn custom_emoji(
        &self,
        page: u32,
        per_page: u32,
    ) -> Result<Vec<CustomEmoji>, ApiError> {
        self.get_with_query(
            "emoji",
            &[
                ("page", page.to_string()),
                ("per_page", per_page.to_string()),
                ("sort", "name".to_string()),
            ],
        )
        .await
    }

    pub async fn sidebar_categories(
        &self,
        user_id: &str,
        team_id: &str,
    ) -> Result<SidebarCategories, ApiError> {
        self.get(&format!(
            "users/{user_id}/teams/{team_id}/channels/categories"
        ))
        .await
    }

    pub async fn update_sidebar_category(
        &self,
        category: &SidebarCategory,
    ) -> Result<SidebarCategory, ApiError> {
        self.put(
            &format!(
                "users/{}/teams/{}/channels/categories/{}",
                category.user_id, category.team_id, category.id
            ),
            category,
        )
        .await
    }

    pub async fn my_channel_members(&self, team_id: &str) -> Result<Vec<ChannelMember>, ApiError> {
        self.get(&format!("users/me/teams/{team_id}/channels/members"))
            .await
    }

    pub async fn channel(&self, channel_id: &str) -> Result<Channel, ApiError> {
        self.get(&format!("channels/{channel_id}")).await
    }

    pub async fn my_channel_member(&self, channel_id: &str) -> Result<ChannelMember, ApiError> {
        self.get(&format!("channels/{channel_id}/members/me")).await
    }

    /// Patches my notify props for a channel (`desktop`, `mark_unread`, …).
    pub async fn update_channel_notify_props(
        &self,
        channel_id: &str,
        user_id: &str,
        props: &serde_json::Value,
    ) -> Result<(), ApiError> {
        let path = format!("channels/{channel_id}/members/{user_id}/notify_props");
        self.put::<_, serde_json::Value>(&path, props)
            .await
            .map(|_| ())
    }

    /// Marks `channel_id` as viewed (read), optionally also closing `prev_channel_id`.
    pub async fn view_channel(
        &self,
        channel_id: &str,
        prev_channel_id: Option<&str>,
    ) -> Result<(), ApiError> {
        let body = serde_json::json!({
            "channel_id": channel_id,
            "prev_channel_id": prev_channel_id.unwrap_or(""),
            "collapsed_threads_supported": true,
        });
        let _: serde_json::Value = self.post("channels/members/me/view", &body).await?;
        Ok(())
    }

    pub async fn my_teams_unread(&self) -> Result<Vec<TeamUnread>, ApiError> {
        self.get("users/me/teams/unread").await
    }

    pub async fn my_preferences(&self) -> Result<Vec<Preference>, ApiError> {
        self.get("users/me/preferences").await
    }

    /// Needs a token: the unauthenticated response omits `CollapsedThreads`.
    pub async fn client_config(&self) -> Result<ClientConfig, ApiError> {
        self.get_with_query("config/client", &[("format", "old".to_string())])
            .await
    }

    pub async fn user_statuses(&self, ids: &[String]) -> Result<Vec<UserStatus>, ApiError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.post("users/status/ids", ids).await
    }

    pub async fn logout(&self) -> Result<(), ApiError> {
        let _: serde_json::Value = self.post("users/logout", &serde_json::json!({})).await?;
        Ok(())
    }

    fn endpoint(&self, path: &str) -> Result<Url, ApiError> {
        self.api_base
            .join(path.trim_start_matches('/'))
            .map_err(|e| ApiError::InvalidUrl(e.to_string()))
    }

    /// Attaches the bearer token, sends, and maps non-2xx responses to errors.
    async fn send(&self, mut request: reqwest::RequestBuilder) -> Result<Response, ApiError> {
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        if response.status().is_success() {
            return Ok(response);
        }
        Err(Self::error_from(response).await)
    }

    async fn error_from(response: Response) -> ApiError {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let parsed = serde_json::from_str::<ApiErrorBody>(&text)
            .ok()
            .filter(|b| !b.id.is_empty() || !b.message.is_empty());
        if status == StatusCode::UNAUTHORIZED {
            return match parsed {
                Some(b) if b.id == MFA_REQUIRED_ERROR_ID => ApiError::MfaRequired,
                _ => ApiError::Unauthorized,
            };
        }
        match parsed {
            Some(b) => ApiError::Http {
                status: status.as_u16(),
                id: b.id,
                message: b.message,
            },
            None => ApiError::Http {
                status: status.as_u16(),
                id: String::new(),
                message: if text.trim().is_empty() {
                    status.canonical_reason().unwrap_or("").to_string()
                } else {
                    text
                },
            },
        }
    }

    async fn decode<T: DeserializeOwned>(response: Response) -> Result<T, ApiError> {
        let bytes = response
            .bytes()
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        serde_json::from_slice(&bytes).map_err(|e| ApiError::Decode(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn get_sends_bearer_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v4/ping"))
            .and(header("Authorization", "Bearer t"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
            .expect(1)
            .mount(&server)
            .await;
        let client = Client::new(&server.uri()).unwrap().with_token("t".into());
        let v: serde_json::Value = client.get("ping").await.unwrap();
        assert_eq!(v["ok"], true);
    }
}
