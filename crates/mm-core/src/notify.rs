//! Whether a new post deserves a desktop notification, and what it says.
//! Mirrors the webapp's `sendDesktopNotification` rules; pure, no I/O.

use mm_api::{ChannelMember, ChannelType, Post, PostedMeta, User};
use pulldown_cmark::{Event, Parser, TagEnd};

use crate::store::Store;

/// Longest notification body, in characters, before it is cut.
pub const MAX_BODY_CHARS: usize = 300;

/// A notification to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub post_id: String,
    pub channel_id: String,
    /// `""` for direct and group messages.
    pub team_id: String,
    /// Set for a reply in collapsed mode: clicking opens the thread.
    pub root_id: Option<String>,
    pub title: String,
    pub body: String,
    pub silent: bool,
}

/// Why a post doesn't notify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    OwnPost,
    SystemMessage,
    NoMember,
    Muted,
    Status,
    LevelNone,
    NotMentioned,
    NotFollowing,
    ChannelOpen,
    ThreadOpen,
}

/// One key that mentions me.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionKey {
    pub key: String,
    pub case_sensitive: bool,
}

fn prop<'a>(post: &'a Post, name: &str) -> &'a str {
    post.props.get(name).and_then(|v| v.as_str()).unwrap_or("")
}

fn from_webhook(post: &Post) -> bool {
    prop(post, "from_webhook") == "true"
}

fn attachments(post: &Post) -> &[serde_json::Value] {
    post.props
        .get("attachments")
        .and_then(|v| v.as_array())
        .map_or(&[], Vec::as_slice)
}

fn attachment_str<'a>(attachment: &'a serde_json::Value, name: &str) -> &'a str {
    attachment.get(name).and_then(|v| v.as_str()).unwrap_or("")
}

fn channel_kind(store: &Store, post: &Post, meta: &PostedMeta) -> ChannelType {
    if let Some(channel) = store.channels.get(&post.channel_id) {
        return channel.kind;
    }
    match meta.channel_type.as_str() {
        "D" => ChannelType::Direct,
        "G" => ChannelType::Group,
        "P" => ChannelType::Private,
        "O" => ChannelType::Open,
        _ => ChannelType::Unknown,
    }
}

/// Decides whether `post`, just delivered by a `posted` event, notifies.
/// `member` is my membership of its channel; `team_id` is the event's.
pub fn decide(
    store: &Store,
    post: &Post,
    mentions: &[String],
    meta: &PostedMeta,
    member: Option<&ChannelMember>,
    team_id: &str,
) -> Result<Notice, Skip> {
    let Some(me) = store.me.as_ref() else {
        return Err(Skip::NoMember);
    };
    if post.user_id == me.id && !from_webhook(post) {
        return Err(Skip::OwnPost);
    }
    let added_me = post.kind == "system_add_to_channel" && prop(post, "addedUserId") == me.id;
    if post.kind.starts_with("system_") && !added_me {
        return Err(Skip::SystemMessage);
    }
    let member = member.ok_or(Skip::NoMember)?;
    if member.notify_props.mark_unread == "mention" {
        return Err(Skip::Muted);
    }
    if matches!(
        store.statuses.get(&me.id).map(String::as_str),
        Some("dnd" | "ooo")
    ) {
        return Err(Skip::Status);
    }
    let kind = channel_kind(store, post, meta);
    let crt_reply = store.crt_enabled() && !post.root_id.is_empty();
    let following = meta
        .followers
        .as_deref()
        .is_some_and(|f| f.contains(&me.id));
    let channel_level = member.notify_props.desktop.as_str();
    let user_level = me.notify_props.desktop.as_str();
    let mut level = match channel_level {
        "" | "default" if user_level.is_empty() => "all",
        "" | "default" => user_level,
        level => level,
    };
    if kind == ChannelType::Group
        && matches!(channel_level, "" | "default")
        && user_level == "mention"
    {
        level = "all";
    }
    match level {
        "none" => return Err(Skip::LevelNone),
        "mention" if kind == ChannelType::Group => {
            if !mentions_me(&mentionable_text(post), &mention_keys(me, Some(member))) {
                return Err(Skip::NotMentioned);
            }
        }
        "mention" => {
            let mentioned = mentions.contains(&me.id) || following;
            if !mentioned && kind != ChannelType::Direct {
                return Err(Skip::NotMentioned);
            }
        }
        // The server omits `followers` when nobody needs notifying; only a
        // server without threads (CRT disabled) has no following at all.
        _ if crt_reply && store.crt_server != "disabled" && !following => {
            return Err(Skip::NotFollowing);
        }
        _ => {}
    }
    if store.focused {
        if crt_reply {
            if store.open_thread.as_deref() == Some(post.root_id.as_str()) {
                return Err(Skip::ThreadOpen);
            }
        } else if !store.threads_view
            && store.open_channel.as_deref() == Some(post.channel_id.as_str())
        {
            return Err(Skip::ChannelOpen);
        }
    }
    let team_id = store
        .channels
        .get(&post.channel_id)
        .map_or(team_id, |c| c.team_id.as_str());
    Ok(Notice {
        post_id: post.id.clone(),
        channel_id: post.channel_id.clone(),
        team_id: team_id.to_string(),
        root_id: crt_reply.then(|| post.root_id.clone()),
        title: title(store, post, meta, kind, crt_reply),
        body: body(store, post, meta),
        silent: silent(me, member),
    })
}

fn title(store: &Store, post: &Post, meta: &PostedMeta, kind: ChannelType, reply: bool) -> String {
    let title = if kind == ChannelType::Direct {
        "Direct Message".to_string()
    } else {
        [
            store
                .channels
                .get(&post.channel_id)
                .map_or("", |c| c.display_name.as_str()),
            meta.channel_display_name.as_str(),
            "Posted",
        ]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or_default()
        .to_string()
    };
    if reply {
        format!("Reply in {title}")
    } else {
        title
    }
}

fn sender(store: &Store, post: &Post, meta: &PostedMeta) -> String {
    let overridden = prop(post, "override_username");
    if store.username_override && from_webhook(post) && !overridden.is_empty() {
        return overridden.to_string();
    }
    if let Some(user) = store.users.get(&post.user_id) {
        return user.username.clone();
    }
    match meta.sender_name.trim_start_matches('@') {
        "" => "Someone".to_string(),
        name => name.to_string(),
    }
}

fn body(store: &Store, post: &Post, meta: &PostedMeta) -> String {
    let name = sender(store, post, meta);
    let mut message = post.message.as_str();
    let mut posted_image = false;
    for attachment in attachments(post) {
        if message.trim().is_empty() {
            message = ["fallback", "pretext", "text"]
                .into_iter()
                .map(|f| attachment_str(attachment, f))
                .find(|t| !t.is_empty())
                .unwrap_or("");
        }
        posted_image |= !attachment_str(attachment, "image_url").is_empty();
    }
    let text = plain_text(message);
    let body = if !text.is_empty() {
        format!("@{name}: {text}")
    } else if post
        .metadata
        .files
        .iter()
        .any(|f| f.mime_type.starts_with("image/"))
    {
        format!("@{name} uploaded an image")
    } else if !post.file_ids.is_empty() || !post.metadata.files.is_empty() {
        format!("@{name} uploaded a file")
    } else if posted_image {
        format!("@{name} posted an image")
    } else {
        format!("@{name} posted a message")
    };
    cut(body, MAX_BODY_CHARS)
}

fn cut(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        return text;
    }
    let mut cut: String = text.chars().take(max - 1).collect();
    cut.push('…');
    cut
}

fn silent(me: &User, member: &ChannelMember) -> bool {
    match member.notify_props.desktop_sound.as_str() {
        "on" => false,
        "off" => true,
        _ => me.notify_props.desktop_sound == "false",
    }
}

/// The message with its Markdown stripped, on one line.
pub fn plain_text(markdown: &str) -> String {
    let mut out = String::new();
    for event in Parser::new(markdown) {
        match event {
            Event::Text(text) | Event::Code(text) => out.push_str(&text),
            Event::SoftBreak
            | Event::HardBreak
            | Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::Heading(_)) => out.push(' '),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The message and its attachments' text, as the webapp checks for GM
/// mentions.
fn mentionable_text(post: &Post) -> String {
    let mut text = post.message.clone();
    let mut append = |part: &str| {
        if !part.is_empty() {
            text.push('\n');
            text.push_str(part);
        }
    };
    for attachment in attachments(post) {
        for field in ["pretext", "title", "text", "footer"] {
            append(attachment_str(attachment, field));
        }
        let fields = attachment.get("fields").and_then(|f| f.as_array());
        for field in fields.into_iter().flatten() {
            append(attachment_str(field, "title"));
            append(attachment_str(field, "value"));
        }
    }
    text
}

/// The keys that mention me, from my notify props.
pub fn mention_keys(me: &User, member: Option<&ChannelMember>) -> Vec<MentionKey> {
    let key = |key: &str, case_sensitive| MentionKey {
        key: key.to_string(),
        case_sensitive,
    };
    let props = &me.notify_props;
    let mut keys = vec![key(&format!("@{}", me.username), false)];
    keys.extend(
        props
            .mention_keys
            .split(',')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(|k| key(k, false)),
    );
    if props.first_name == "true" && !me.first_name.is_empty() {
        keys.push(key(&me.first_name, true));
    }
    let ignore = member.map_or("", |m| m.notify_props.ignore_channel_mentions.as_str());
    let ignored = match ignore {
        "on" => true,
        "off" => false,
        _ => props.channel == "false",
    };
    if !ignored {
        keys.extend(["@channel", "@all", "@here"].map(|k| key(k, false)));
    }
    keys
}

/// Word characters as JavaScript's `\w` sees them.
fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn same(a: char, b: char, case_sensitive: bool) -> bool {
    a == b || (!case_sensitive && a.to_lowercase().eq(b.to_lowercase()))
}

/// Whether any key occurs in `text` as a whole word: after the start or a
/// non-word character, and before the end or a non-word character, with
/// optional underscores in between.
pub fn mentions_me(text: &str, keys: &[MentionKey]) -> bool {
    let text: Vec<char> = text.chars().collect();
    keys.iter().any(|k| {
        let key: Vec<char> = k.key.chars().collect();
        if key.is_empty() || key.len() > text.len() {
            return false;
        }
        (0..=text.len() - key.len()).any(|start| {
            let before_ok = start == 0 || !is_word(text[start - 1]);
            let matches = text[start..start + key.len()]
                .iter()
                .zip(&key)
                .all(|(&a, &b)| same(a, b, k.case_sensitive));
            if !before_ok || !matches {
                return false;
            }
            let mut end = start + key.len();
            while text.get(end) == Some(&'_') {
                end += 1;
            }
            text.get(end).is_none_or(|&c| !is_word(c))
        })
    })
}

impl Store {
    /// A profile changed: mine replaces `me` (with its notify props); anyone
    /// loaded is replaced in `users`.
    pub fn apply_user_updated(&mut self, user: User) {
        if self.me.as_ref().is_some_and(|me| me.id == user.id) {
            self.me = Some(user.clone());
        }
        if let Some(slot) = self.users.get_mut(&user.id) {
            *slot = user;
        }
    }

    /// My membership changed: only its notify props are taken, so the
    /// counts stay under the unread rules.
    pub fn apply_member_updated(&mut self, member: ChannelMember) {
        let mine = self.me.as_ref().is_some_and(|me| me.id == member.user_id);
        if let (true, Some(slot)) = (mine, self.members.get_mut(&member.channel_id)) {
            slot.notify_props = member.notify_props;
        }
    }
}

#[cfg(test)]
mod tests;
