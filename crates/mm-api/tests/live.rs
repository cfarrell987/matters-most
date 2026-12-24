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
