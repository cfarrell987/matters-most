//! TLS checks against a real https server (see docs/dev/testing.md).
//! Ignored by default; run with `MM_TLS_URL=https://... cargo test -p mm-api
//! --test tls -- --ignored`. Each test sends one unauthenticated request.

use mm_api::{ApiError, Client};

fn tls_url() -> Option<String> {
    std::env::var("MM_TLS_URL").ok().filter(|v| !v.is_empty())
}

#[tokio::test]
#[ignore = "network: needs MM_TLS_URL"]
async fn tls_rest_ping() {
    let Some(url) = tls_url() else { return };
    Client::new(&url).unwrap().ping().await.unwrap();
}

/// wss with a bogus token. A completed upgrade and a 401 refusal both need a
/// finished TLS handshake, so either passes; a TLS or network error fails.
/// Mattermost 11.4 answers 101 even for an invalid token (it drops the socket
/// a few seconds later without a hello), so a 401 is not guaranteed.
#[tokio::test]
#[ignore = "network: needs MM_TLS_URL"]
async fn tls_websocket_handshake_completes() {
    let Some(url) = tls_url() else { return };
    let client = Client::new(&url)
        .unwrap()
        .with_token("not-a-real-token".into());
    match client.websocket().await {
        Ok(ws) => {
            println!("wss upgrade accepted (101)");
            drop(ws);
        }
        Err(ApiError::Unauthorized) => println!("wss upgrade refused with 401"),
        Err(error) => panic!("wss connect failed: {error}"),
    }
}
