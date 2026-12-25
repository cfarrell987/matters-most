//! Mattermost REST API data models. Unknown fields are ignored; missing
//! fields fall back to their defaults.

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize};

/// Treats a JSON `null` like a missing field: the type's default.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct User {
    pub id: String,
    pub username: String,
    pub first_name: String,
    pub last_name: String,
    pub nickname: String,
    /// Only filled for the signed-in user.
    pub notify_props: UserNotifyProps,
}

/// My notification settings. All strings, as the server sends them.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct UserNotifyProps {
    /// `all`, `mention` or `none`.
    pub desktop: String,
    /// `"true"` or `"false"`.
    pub desktop_sound: String,
    pub desktop_threads: String,
    /// `"true"`: `@channel`, `@all` and `@here` mention me.
    pub channel: String,
    /// `"true"`: my first name mentions me (case-sensitive).
    pub first_name: String,
    /// Comma-separated extra mention keys.
    pub mention_keys: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum ChannelType {
    #[default]
    #[serde(rename = "O")]
    Open,
    #[serde(rename = "P")]
    Private,
    #[serde(rename = "D")]
    Direct,
    #[serde(rename = "G")]
    Group,
    /// A type this client does not know; such channels are not shown.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Channel {
    pub id: String,
    pub team_id: String,
    #[serde(rename = "type")]
    pub kind: ChannelType,
    pub name: String,
    pub display_name: String,
    pub last_post_at: i64,
    pub total_msg_count: i64,
    pub total_msg_count_root: i64,
    pub last_root_post_at: i64,
    pub delete_at: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Post {
    pub id: String,
    pub create_at: i64,
    pub update_at: i64,
    pub delete_at: i64,
    /// When the post was last edited; 0 if never.
    pub edit_at: i64,
    pub user_id: String,
    pub channel_id: String,
    pub root_id: String,
    pub message: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub props: serde_json::Value,
    pub file_ids: Vec<String>,
    pub metadata: PostMetadata,
    /// Thread fields, filled by the server for root posts of threads.
    pub reply_count: i64,
    pub last_reply_at: i64,
    /// `None` when the server does not say (it omits it outside threads).
    pub is_following: Option<bool>,
    #[serde(deserialize_with = "null_as_default")]
    pub participants: Vec<User>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PostMetadata {
    pub files: Vec<FileInfo>,
    pub embeds: Vec<PostEmbed>,
    /// Keyed by image URL.
    pub images: HashMap<String, PostImage>,
    pub emojis: Vec<CustomEmoji>,
    #[serde(deserialize_with = "null_as_default")]
    pub reactions: Vec<Reaction>,
}

/// An emoji reaction. `channel_id` is only set on WebSocket events.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Reaction {
    pub user_id: String,
    pub post_id: String,
    pub emoji_name: String,
    pub channel_id: String,
    pub create_at: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct FileInfo {
    pub id: String,
    pub name: String,
    pub extension: String,
    pub mime_type: String,
    pub size: i64,
    pub width: u32,
    pub height: u32,
    pub has_preview_image: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PostEmbed {
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PostImage {
    pub width: u32,
    pub height: u32,
    pub format: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct CustomEmoji {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PostList {
    pub order: Vec<String>,
    pub posts: HashMap<String, Post>,
    pub next_post_id: String,
    pub prev_post_id: String,
    pub has_next: bool,
}

/// One entry of the Threads inbox.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct UserThread {
    pub id: String,
    pub reply_count: i64,
    pub last_reply_at: i64,
    pub last_viewed_at: i64,
    pub unread_replies: i64,
    pub unread_mentions: i64,
    pub delete_at: i64,
    pub is_urgent: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub participants: Vec<User>,
    pub post: Post,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct UserThreadList {
    pub total: i64,
    pub total_unread_threads: i64,
    pub total_unread_mentions: i64,
    #[serde(deserialize_with = "null_as_default")]
    pub threads: Vec<UserThread>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ApiErrorBody {
    pub id: String,
    pub message: String,
    pub status_code: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum CategoryType {
    #[serde(rename = "custom")]
    Custom,
    #[serde(rename = "favorites")]
    Favorites,
    #[serde(rename = "channels")]
    Channels,
    #[serde(rename = "direct_messages")]
    DirectMessages,
    /// A category type this client does not know, or none at all.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Sent back verbatim on update, so `kind` serializes as `"type"`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SidebarCategory {
    pub id: String,
    pub user_id: String,
    pub team_id: String,
    #[serde(rename = "type")]
    pub kind: CategoryType,
    pub display_name: String,
    pub sorting: String,
    pub sort_order: i64,
    pub muted: bool,
    pub collapsed: bool,
    pub channel_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SidebarCategories {
    pub categories: Vec<SidebarCategory>,
    pub order: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ChannelNotifyProps {
    /// `all`, or `mention` when the channel is muted.
    pub mark_unread: String,
    /// `default`, `all`, `mention` or `none`.
    pub desktop: String,
    /// `default`, `on` or `off`; may be absent.
    pub desktop_sound: String,
    /// `default`, `on` or `off`.
    pub ignore_channel_mentions: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ChannelMember {
    pub channel_id: String,
    pub user_id: String,
    pub last_viewed_at: i64,
    pub msg_count: i64,
    pub mention_count: i64,
    pub msg_count_root: i64,
    pub mention_count_root: i64,
    pub notify_props: ChannelNotifyProps,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct TeamUnread {
    pub team_id: String,
    pub msg_count: i64,
    pub mention_count: i64,
    pub msg_count_root: i64,
    pub mention_count_root: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Preference {
    pub user_id: String,
    pub category: String,
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct UserStatus {
    pub user_id: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ClientConfig {
    #[serde(rename = "CollapsedThreads")]
    pub collapsed_threads: String,
    /// Seconds a post stays editable; `"-1"` for no limit.
    #[serde(rename = "PostEditTimeLimit")]
    pub post_edit_time_limit: String,
    /// `"true"` or `"false"`.
    #[serde(rename = "EnableUserTypingMessages")]
    pub enable_user_typing_messages: String,
    #[serde(rename = "TimeBetweenUserTypingUpdatesMilliseconds")]
    pub typing_interval_ms: String,
    /// `"true"`: webhook posts may show `props.override_username`.
    #[serde(rename = "EnablePostUsernameOverride")]
    pub enable_post_username_override: String,
}
