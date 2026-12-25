//! Live tests against a real Mattermost server (see docs/dev/testing.md).
//! Every test returns early unless `MM_LIVE_URL` is set.

use std::time::Duration;

use mm_api::{ApiError, CategoryType, Client, SidebarCategory, Team, WsConnection, WsEvent};

// Test-only credentials for the local container from scripts/test-server.sh.
const ADMIN: &str = "admin";
const ADMIN_PASS: &str = "Admin-Passw0rd!";
const ALICE: &str = "alice";
const ALICE_PASS: &str = "Alice-Passw0rd!";

fn live_url() -> Option<String> {
    std::env::var("MM_LIVE_URL").ok().filter(|v| !v.is_empty())
}

async fn admin_client(url: &str) -> Client {
    let mut client = Client::new(url).unwrap();
    client.login(ADMIN, ADMIN_PASS, None).await.unwrap();
    client
}

#[tokio::test]
async fn live_login_and_list_channels() {
    let Some(url) = live_url() else { return };
    let client = admin_client(&url).await;
    let teams = client.my_teams().await.unwrap();
    let team = teams.iter().find(|t| t.name == "test").expect("team test");
    let channels = client.my_channels(&team.id).await.unwrap();
    assert!(channels.iter().any(|c| c.name == "town-square"));
}

#[tokio::test]
async fn live_post_roundtrip_over_websocket() {
    let Some(url) = live_url() else { return };
    let client = admin_client(&url).await;
    let team = client
        .my_teams()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == "test")
        .expect("team test");
    let town_square = client
        .my_channels(&team.id)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "town-square")
        .expect("town-square");

    let mut ws = client.websocket().await.unwrap();
    let post = client
        .create_post(&town_square.id, "live roundtrip", None)
        .await
        .unwrap();

    let wait = async {
        while let Some(event) = ws.next_event().await {
            if let Ok(WsEvent::Posted { post: p, .. }) = event
                && p.id == post.id
            {
                return p;
            }
        }
        panic!("socket closed before the post arrived");
    };
    let got = tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .expect("no Posted event within 5s");
    assert_eq!(got.message, "live roundtrip");
}

#[tokio::test]
async fn live_bad_password_is_unauthorized() {
    let Some(url) = live_url() else { return };
    let mut client = Client::new(&url).unwrap();
    let err = client
        .login(ADMIN, "definitely-wrong-password", None)
        .await
        .unwrap_err();
    assert_eq!(err, ApiError::Unauthorized);
}

/// The seeded `mfauser` has TOTP active; a login without a token must map to
/// `MfaRequired` (the server returns 401 + `MFA_REQUIRED_ERROR_ID`).
#[tokio::test]
async fn live_mfa_error_id() {
    let Some(url) = live_url() else { return };
    let mut client = Client::new(&url).unwrap();
    let err = client
        .login("mfauser", "Mfa-Passw0rd!!", None)
        .await
        .unwrap_err();
    assert_eq!(err, ApiError::MfaRequired);
}

async fn alice_client(url: &str) -> Client {
    let mut client = Client::new(url).unwrap();
    client.login(ALICE, ALICE_PASS, None).await.unwrap();
    client
}

async fn test_team(client: &Client) -> Team {
    client
        .my_teams()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == "test")
        .expect("team test")
}

/// Waits up to `secs` for an event accepted by `pick`.
async fn try_wait_for<T>(
    ws: &mut WsConnection,
    secs: u64,
    mut pick: impl FnMut(WsEvent) -> Option<T>,
) -> Option<T> {
    let wait = async {
        while let Some(event) = ws.next_event().await {
            if let Ok(event) = event
                && let Some(found) = pick(event)
            {
                return Some(found);
            }
        }
        None
    };
    tokio::time::timeout(Duration::from_secs(secs), wait)
        .await
        .ok()
        .flatten()
}

/// Like `try_wait_for` but panics on timeout or a closed socket.
async fn wait_for<T>(
    ws: &mut WsConnection,
    secs: u64,
    what: &str,
    pick: impl FnMut(WsEvent) -> Option<T>,
) -> T {
    try_wait_for(ws, secs, pick)
        .await
        .unwrap_or_else(|| panic!("no {what} within {secs}s"))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

async fn raw_get_user_id(url: &str, token: &str, username: &str) -> String {
    let user: serde_json::Value = reqwest::Client::new()
        .get(format!("{url}/api/v4/users/username/{username}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    user["id"].as_str().unwrap().to_string()
}

/// Raw REST call for test setup the client has no method for.
async fn raw_post(
    url: &str,
    token: &str,
    path: &str,
    body: serde_json::Value,
) -> serde_json::Value {
    reqwest::Client::new()
        .post(format!("{url}/api/v4/{path}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn live_categories_members_and_unreads() {
    let Some(url) = live_url() else { return };
    let alice = alice_client(&url).await;
    let me = alice.me().await.unwrap();
    let team = test_team(&alice).await;

    let cats = alice.sidebar_categories(&me.id, &team.id).await.unwrap();
    assert!(!cats.categories.is_empty());
    assert_eq!(cats.order.len(), cats.categories.len());
    let members = alice.my_channel_members(&team.id).await.unwrap();
    assert!(!members.is_empty());
    assert!(members.iter().all(|m| m.user_id == me.id));
    // The list may be empty (it omits teams with nothing unread); decoding is the check.
    alice.my_teams_unread().await.unwrap();
    let config = alice.client_config().await.unwrap();
    assert!(
        ["disabled", "default_off", "default_on", "always_on"]
            .contains(&config.collapsed_threads.as_str()),
        "unexpected CollapsedThreads {:?}",
        config.collapsed_threads
    );
}

#[tokio::test]
async fn live_view_channel_emits_viewed_event() {
    let Some(url) = live_url() else { return };
    let alice = alice_client(&url).await;
    let team = test_team(&alice).await;
    let town_square = alice
        .my_channels(&team.id)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "town-square")
        .expect("town-square");

    let mut ws = alice.websocket().await.unwrap();
    alice.view_channel(&town_square.id, None).await.unwrap();
    let times = wait_for(&mut ws, 5, "ChannelsViewed", |e| match e {
        WsEvent::ChannelsViewed { times } if times.contains_key(&town_square.id) => Some(times),
        _ => None,
    })
    .await;
    assert!(times[&town_square.id] > 0);
}

/// A group channel with a unique message stands in for a DM: an existing DM
/// would not emit `direct_added` again on re-runs, whereas the server only
/// creates (and announces) the GM when it does not exist yet. Either way the
/// `Posted` event with alice in `mentions` is asserted; `ChannelJoined` is
/// asserted only when this run created the channel.
#[tokio::test]
async fn live_direct_added_then_posted() {
    let Some(url) = live_url() else { return };
    let admin = admin_client(&url).await;
    let alice = alice_client(&url).await;
    let alice_id = alice.me().await.unwrap().id;
    let admin_id = admin.me().await.unwrap().id;
    let mfa_id = raw_get_user_id(&url, admin.token().unwrap(), "mfauser").await;

    let mut ws = alice.websocket().await.unwrap();
    let before_ms = now_ms();
    let channel = raw_post(
        &url,
        admin.token().unwrap(),
        "channels/group",
        serde_json::json!([admin_id, alice_id, mfa_id]),
    )
    .await;
    let channel_id = channel["id"].as_str().unwrap().to_string();
    let created_now = channel["create_at"].as_i64().unwrap() >= before_ms - 2000;

    let message = format!("live gm {}", now_ms());
    let post = admin
        .create_post(&channel_id, &message, None)
        .await
        .unwrap();

    let mut joined = false;
    let (got, mentions) = wait_for(&mut ws, 5, "Posted for the group channel", |e| match e {
        WsEvent::ChannelJoined { channel_id: c, .. } if c == channel_id => {
            joined = true;
            None
        }
        WsEvent::Posted {
            post: p, mentions, ..
        } if p.id == post.id => Some((p, mentions)),
        _ => None,
    })
    .await;
    assert_eq!(got.message, message);
    assert!(mentions.contains(&alice_id), "mentions: {mentions:?}");
    if created_now {
        assert!(
            joined,
            "ChannelJoined must precede Posted for a new channel"
        );
    }
}

#[tokio::test]
async fn live_category_update_event() {
    let Some(url) = live_url() else { return };
    let alice = alice_client(&url).await;
    let me = alice.me().await.unwrap();
    let team = test_team(&alice).await;
    let town_square = alice
        .my_channels(&team.id)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "town-square")
        .expect("town-square");
    let cats = alice.sidebar_categories(&me.id, &team.id).await.unwrap();
    let original: SidebarCategory = cats
        .categories
        .iter()
        .find(|c| c.kind == CategoryType::Favorites)
        .cloned()
        .expect("Favorites category");

    let mut ws = alice.websocket().await.unwrap();
    let mut edited = original.clone();
    edited.channel_ids = vec![town_square.id.clone()];
    let result = alice.update_sidebar_category(&edited).await;
    let seen = if result.is_ok() {
        try_wait_for(&mut ws, 5, |e| match e {
            WsEvent::CategoriesUpdated(c) if c.iter().any(|c| c.id == original.id) => Some(c),
            _ => None,
        })
        .await
    } else {
        None
    };
    // Restore before asserting so a failure leaves the account clean.
    let restored = alice.update_sidebar_category(&original).await;
    result.unwrap();
    restored.unwrap();
    let seen = seen.expect("no CategoriesUpdated within 5s");
    let updated = seen.iter().find(|c| c.id == original.id).unwrap();
    assert_eq!(updated.channel_ids, vec![town_square.id.clone()]);
}

#[tokio::test]
async fn live_preferences_and_status_parse() {
    let Some(url) = live_url() else { return };
    let alice = alice_client(&url).await;
    let me = alice.me().await.unwrap();
    let prefs = alice.my_preferences().await.unwrap();
    assert!(prefs.iter().all(|p| p.user_id == me.id));
    let statuses = alice
        .user_statuses(std::slice::from_ref(&me.id))
        .await
        .unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].user_id, me.id);
    assert!(!statuses[0].status.is_empty());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend(data);
    out.extend(&body);
    out.extend(crc32(&body).to_be_bytes());
}

/// A valid 64x48 grey PNG (uncompressed deflate), big enough for the server
/// to render a preview.
fn png_64x48() -> Vec<u8> {
    let (w, h) = (64u32, 48u32);
    let mut raw = Vec::new();
    for _ in 0..h {
        raw.push(0); // filter: none
        raw.extend(std::iter::repeat_n(0x80, w as usize));
    }
    let mut z = vec![0x78, 0x01];
    let mut chunks = raw.chunks(60_000).peekable();
    while let Some(chunk) = chunks.next() {
        z.push(u8::from(chunks.peek().is_none()));
        z.extend((chunk.len() as u16).to_le_bytes());
        z.extend((!(chunk.len() as u16)).to_le_bytes());
        z.extend(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend(((b << 16) | a).to_be_bytes());
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]); // 8-bit greyscale
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &z);
    png_chunk(&mut png, b"IEND", &[]);
    png
}

fn png_part(name: &str) -> reqwest::multipart::Part {
    reqwest::multipart::Part::bytes(png_64x48())
        .file_name(name.to_string())
        .mime_str("image/png")
        .unwrap()
}

/// Uploads the PNG to `channel_id`; returns the new file id.
async fn upload_png(url: &str, token: &str, channel_id: &str) -> String {
    let form = reqwest::multipart::Form::new()
        .text("channel_id", channel_id.to_string())
        .part("files", png_part("mmtest.png"));
    let body: serde_json::Value = reqwest::Client::new()
        .post(format!("{url}/api/v4/files"))
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    body["file_infos"][0]["id"].as_str().unwrap().to_string()
}

/// Deletes a test leftover. A failure does not fail the test, but is
/// reported so the leftover is noticed.
async fn delete(url: &str, token: &str, path: &str) {
    let result = reqwest::Client::new()
        .delete(format!("{url}/api/v4/{path}"))
        .bearer_auth(token)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status);
    if let Err(error) = result {
        eprintln!("cleanup: DELETE {path} failed: {error}");
    }
}

/// 64 random bits as hex, so names from concurrent or repeated runs never
/// collide.
fn random_suffix() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_i64(now_ms());
    format!("{:016x}", hasher.finish())
}

async fn town_square_id(client: &Client) -> String {
    let team = test_team(client).await;
    client
        .my_channels(&team.id)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "town-square")
        .expect("town-square")
        .id
}

/// A `posted` event for a post with an uploaded image carries the file's
/// dimensions, so the client can size the placeholder without a reload.
#[tokio::test]
#[ignore = "needs the test server: scripts/test-server.sh up, MM_LIVE_URL set"]
async fn ws_posted_carries_file_metadata() {
    let Some(url) = live_url() else { return };
    let client = admin_client(&url).await;
    let token = client.token().unwrap().to_string();
    let channel = town_square_id(&client).await;
    let file_id = upload_png(&url, &token, &channel).await;

    let mut ws = client.websocket().await.unwrap();
    let created = raw_post(
        &url,
        &token,
        "posts",
        serde_json::json!({"channel_id": channel, "message": "mmtest file", "file_ids": [file_id]}),
    )
    .await;
    let post_id = created["id"].as_str().unwrap().to_string();
    let seen = try_wait_for(&mut ws, 5, |e| match e {
        WsEvent::Posted { post, .. } if post.id == post_id => Some(post),
        _ => None,
    })
    .await;
    // Clean up before asserting so a failure leaves the channel clean.
    delete(&url, &token, &format!("posts/{post_id}")).await;
    let post = seen.expect("no Posted event within 5s");
    let file = post.metadata.files.first().expect("metadata.files[0]");
    assert!(file.width > 0 && file.height > 0, "{file:?}");
}

/// Both media endpoints answer with image bytes. Magic bytes are checked
/// instead of decoding: `mm-api` does not depend on `mm-core`.
#[tokio::test]
#[ignore = "needs the test server: scripts/test-server.sh up, MM_LIVE_URL set"]
async fn file_preview_and_emoji_image_fetch() {
    let Some(url) = live_url() else { return };
    let client = admin_client(&url).await;
    let token = client.token().unwrap().to_string();
    let me = client.me().await.unwrap();
    let channel = town_square_id(&client).await;
    let file_id = upload_png(&url, &token, &channel).await;

    let name = format!("mmtest_{}", random_suffix());
    let form = reqwest::multipart::Form::new()
        .text(
            "emoji",
            serde_json::json!({"name": name, "creator_id": me.id}).to_string(),
        )
        .part("image", png_part("emoji.png"));
    let created = reqwest::Client::new()
        .post(format!("{url}/api/v4/emoji"))
        .bearer_auth(&token)
        .multipart(form)
        .send()
        .await
        .unwrap();
    let created: serde_json::Value = created.error_for_status().unwrap().json().await.unwrap();
    let emoji_id = created["id"].as_str().unwrap().to_string();

    let preview = client.file_preview(&file_id).await;
    let emoji = client.emoji_image(&emoji_id).await;
    // Delete the emoji before asserting, so a failure leaves none behind.
    delete(&url, &token, &format!("emoji/{emoji_id}")).await;

    let is_image = |b: &[u8]| b.starts_with(b"\x89PNG") || b.starts_with(&[0xFF, 0xD8]);
    let preview = preview.unwrap();
    let emoji = emoji.unwrap();
    assert!(
        is_image(&preview),
        "preview starts {:02x?}",
        &preview[..4.min(preview.len())]
    );
    assert!(
        is_image(&emoji),
        "emoji starts {:02x?}",
        &emoji[..4.min(emoji.len())]
    );
}

/// Alice roots and replies; the thread endpoints agree. Follow, unfollow and
/// follow again all succeed, and marking read zeroes the unread counts.
#[tokio::test]
#[ignore = "needs the test server: scripts/test-server.sh up, MM_LIVE_URL set"]
async fn live_thread_roundtrip() {
    let Some(url) = live_url() else { return };
    let alice = alice_client(&url).await;
    let me = alice.me().await.unwrap();
    let team = test_team(&alice).await;
    let channel = town_square_id(&alice).await;
    let root = alice
        .create_post(&channel, &format!("thread root {}", random_suffix()), None)
        .await
        .unwrap();
    alice
        .create_post(&channel, "thread reply", Some(&root.id))
        .await
        .unwrap();

    let thread = alice.post_thread(&root.id).await.unwrap();
    assert_eq!(thread.order.len(), 2);
    assert!(thread.posts.contains_key(&root.id));

    let list = alice
        .user_threads(&me.id, &team.id, None, 25, false)
        .await
        .unwrap();
    let found = list
        .threads
        .iter()
        .find(|t| t.id == root.id)
        .expect("root in the threads list");
    assert!(found.reply_count >= 1);

    for follow in [true, false, true] {
        alice
            .set_thread_following(&me.id, &team.id, &root.id, follow)
            .await
            .unwrap();
    }
    let read = alice
        .mark_thread_read(&me.id, &team.id, &root.id, now_ms())
        .await
        .unwrap();
    assert_eq!(read.unread_replies, 0);
}

/// Admin replies in a thread alice follows; alice's socket gets `thread_updated`.
#[tokio::test]
#[ignore = "needs the test server: scripts/test-server.sh up, MM_LIVE_URL set"]
async fn live_thread_ws_events() {
    let Some(url) = live_url() else { return };
    let alice = alice_client(&url).await;
    let admin = admin_client(&url).await;
    let channel = town_square_id(&alice).await;
    let root = alice
        .create_post(&channel, &format!("ws thread {}", random_suffix()), None)
        .await
        .unwrap();

    let mut ws = alice.websocket().await.unwrap();
    admin
        .create_post(&channel, "admin reply", Some(&root.id))
        .await
        .unwrap();
    let thread = wait_for(&mut ws, 10, "ThreadUpdated", |e| match e {
        WsEvent::ThreadUpdated { thread, .. } if thread.id == root.id => Some(thread),
        _ => None,
    })
    .await;
    assert!(thread.reply_count >= 1);
}

async fn raw_get_post(url: &str, token: &str, id: &str) -> reqwest::Response {
    reqwest::Client::new()
        .get(format!("{url}/api/v4/posts/{id}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs the test server: scripts/test-server.sh up, MM_LIVE_URL set"]
async fn live_reactions_edit_delete() {
    let Some(url) = live_url() else { return };
    let alice = alice_client(&url).await;
    let me = alice.me().await.unwrap().id;
    let channel = town_square_id(&alice).await;
    let post = alice
        .create_post(&channel, "live reactions", None)
        .await
        .unwrap();
    let token = alice.token().unwrap().to_string();
    let reactions = || async {
        raw_get_post(&url, &token, &post.id)
            .await
            .json::<mm_api::Post>()
            .await
            .unwrap()
            .metadata
            .reactions
    };

    let added = alice.add_reaction(&me, &post.id, "+1").await.unwrap();
    assert_eq!(added.emoji_name, "+1");
    assert_eq!(reactions().await.len(), 1);
    alice.remove_reaction(&me, &post.id, "+1").await.unwrap();
    assert!(reactions().await.is_empty());

    let edited = alice
        .patch_post(&post.id, "live reactions v2")
        .await
        .unwrap();
    assert!(edited.edit_at > 0);
    alice.delete_post(&post.id).await.unwrap();
    assert_eq!(raw_get_post(&url, &token, &post.id).await.status(), 404);
}

#[tokio::test]
#[ignore = "needs the test server: scripts/test-server.sh up, MM_LIVE_URL set"]
async fn live_typing_event() {
    let Some(url) = live_url() else { return };
    let admin = admin_client(&url).await;
    let alice = alice_client(&url).await;
    let admin_id = admin.me().await.unwrap().id;
    let channel = town_square_id(&alice).await;

    let mut ws = alice.websocket().await.unwrap();
    admin.publish_typing(&admin_id, &channel, "").await.unwrap();
    let (got_channel, user) = wait_for(&mut ws, 10, "Typing", |e| match e {
        WsEvent::Typing {
            channel_id,
            user_id,
            ..
        } if user_id == admin_id => Some((channel_id, user_id)),
        _ => None,
    })
    .await;
    assert_eq!((got_channel, user), (channel, admin_id));
}

#[tokio::test]
#[ignore = "needs the test server: scripts/test-server.sh up, MM_LIVE_URL set"]
async fn live_posted_meta_and_member_events() {
    let Some(url) = live_url() else { return };
    let admin = admin_client(&url).await;
    let alice = alice_client(&url).await;
    let alice_id = alice.me().await.unwrap().id;
    let channel = town_square_id(&alice).await;
    let root = admin
        .create_post(&channel, "notify root", None)
        .await
        .unwrap();
    // Replying makes alice follow the thread.
    alice
        .create_post(&channel, "alice follows", Some(&root.id))
        .await
        .unwrap();

    let mut ws = alice.websocket().await.unwrap();
    let reply = admin
        .create_post(&channel, "after follow", Some(&root.id))
        .await
        .unwrap();
    let meta = wait_for(&mut ws, 10, "Posted", |e| match e {
        WsEvent::Posted { post, meta, .. } if post.id == reply.id => Some(meta),
        _ => None,
    })
    .await;
    assert_eq!(meta.followers.as_deref(), Some(&[alice_id.clone()][..]));
    assert_eq!(meta.channel_type, "O");

    let set = |desktop: &str| serde_json::json!({ "desktop": desktop });
    alice
        .update_channel_notify_props(&channel, &alice_id, &set("mention"))
        .await
        .unwrap();
    let desktop = wait_for(&mut ws, 10, "ChannelMemberUpdated", |e| match e {
        WsEvent::ChannelMemberUpdated(m) if m.channel_id == channel => Some(m.notify_props.desktop),
        _ => None,
    })
    .await;
    alice
        .update_channel_notify_props(&channel, &alice_id, &set("default"))
        .await
        .unwrap();
    assert_eq!(desktop, "mention");
}
