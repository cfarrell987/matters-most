//! Live tests against a real Mattermost server (see docs/dev/testing.md).
//! Every test returns early unless `MM_LIVE_URL` is set.

use std::time::Duration;

use mm_api::{ApiError, Client, WsEvent};

// Test-only credentials for the local container from scripts/test-server.sh.
const ADMIN: &str = "admin";
const ADMIN_PASS: &str = "Admin-Passw0rd!";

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
