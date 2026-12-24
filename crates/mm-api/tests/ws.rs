mod support;

use std::time::Duration;

use mm_api::{ApiError, Client, WsConfig, WsConnection, WsEvent, parse_event, websocket_url};
use url::Url;

const POST_JSON: &str = r#"{\"id\":\"p1\",\"message\":\"hi\",\"channel_id\":\"c1\"}"#;

fn event(name: &str) -> String {
    format!(r#"{{"event":"{name}","data":{{"post":"{POST_JSON}"}},"broadcast":{{}},"seq":3}}"#)
}

#[test]
fn parses_posted_with_double_encoded_post() {
    match parse_event(&event("posted")).unwrap() {
        Some(WsEvent::Posted(p)) => {
            assert_eq!(p.id, "p1");
            assert_eq!(p.message, "hi");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn parses_hello() {
    let text = r#"{"event":"hello","data":{"server_version":"11.4.0","connection_id":"abc"},"broadcast":{},"seq":0}"#;
    assert_eq!(
        parse_event(text).unwrap(),
        Some(WsEvent::Hello {
            server_version: "11.4.0".into(),
            connection_id: "abc".into()
        })
    );
}

#[test]
fn parses_edited_and_deleted() {
    assert!(matches!(
        parse_event(&event("post_edited")).unwrap(),
        Some(WsEvent::PostEdited(p)) if p.id == "p1"
    ));
    assert!(matches!(
        parse_event(&event("post_deleted")).unwrap(),
        Some(WsEvent::PostDeleted(p)) if p.id == "p1"
    ));
}

#[test]
fn unknown_event_is_other() {
    let text = r#"{"event":"typing","data":{},"broadcast":{},"seq":4}"#;
    assert_eq!(
        parse_event(text).unwrap(),
        Some(WsEvent::Other("typing".into()))
    );
}

#[test]
fn action_reply_is_none() {
    assert_eq!(
        parse_event(r#"{"status":"OK","seq_reply":1}"#).unwrap(),
        None
    );
}

#[test]
fn malformed_post_is_decode_error() {
    let text = r#"{"event":"posted","data":{"post":"not json"},"seq":1}"#;
    assert!(matches!(parse_event(text), Err(ApiError::Decode(_))));
}

#[test]
fn websocket_url_maps_schemes() {
    let u = |s: &str| websocket_url(&Url::parse(s).unwrap()).to_string();
    assert_eq!(u("https://a.b/mm/"), "wss://a.b/mm/api/v4/websocket");
    assert_eq!(
        u("http://localhost:8065/"),
        "ws://localhost:8065/api/v4/websocket"
    );
}

#[tokio::test]
async fn connects_and_streams_events() {
    let hello =
        r#"{"event":"hello","data":{"server_version":"11.4.0","connection_id":"c"},"seq":0}"#;
    let (addr, server) = support::spawn_ws_server(vec![
        hello.to_string(),
        r#"{"status":"OK","seq_reply":1}"#.to_string(),
        event("posted"),
    ])
    .await;
    let url = Url::parse(&format!("http://{addr}/")).unwrap();
    let mut conn = WsConnection::connect(&url, "t").await.unwrap();
    assert!(matches!(
        conn.next_event().await,
        Some(Ok(WsEvent::Hello { .. }))
    ));
    assert!(matches!(
        conn.next_event().await,
        Some(Ok(WsEvent::Posted(p))) if p.id == "p1"
    ));
    assert!(conn.next_event().await.is_none());
    let headers = server.await.unwrap();
    assert_eq!(headers["authorization"], "Bearer t");
}

#[tokio::test]
async fn client_websocket_requires_token() {
    let client = Client::new("http://localhost:1/").unwrap();
    assert_eq!(client.websocket().await.err(), Some(ApiError::Unauthorized));
}

#[tokio::test]
async fn connect_url_uses_exact_url_and_bearer_token() {
    let hello =
        r#"{"event":"hello","data":{"server_version":"11.4.0","connection_id":"c"},"seq":0}"#;
    let (addr, server) = support::spawn_ws_server(vec![hello.to_string()]).await;
    let url = Url::parse(&format!("ws://{addr}/custom/socket")).unwrap();
    let mut conn = WsConnection::connect_url(&url, "t").await.unwrap();
    assert!(matches!(
        conn.next_event().await,
        Some(Ok(WsEvent::Hello { .. }))
    ));
    let headers = server.await.unwrap();
    assert_eq!(headers["authorization"], "Bearer t");
}

const HELLO: &str =
    r#"{"event":"hello","data":{"server_version":"11.4.0","connection_id":"c"},"seq":0}"#;

fn fast_heartbeat() -> WsConfig {
    WsConfig {
        ping_interval: Duration::from_millis(50),
        idle_timeout: Duration::from_millis(200),
        ..WsConfig::default()
    }
}

#[test]
fn ws_config_defaults() {
    let c = WsConfig::default();
    assert_eq!(c.ping_interval, Duration::from_secs(30));
    assert_eq!(c.idle_timeout, Duration::from_secs(75));
    assert_eq!(c.connect_timeout, Duration::from_secs(15));
}

#[tokio::test]
async fn silent_server_ends_stream_after_idle_timeout() {
    let addr = support::spawn_ws_server_open(vec![HELLO.to_string()], false).await;
    let url = Url::parse(&format!("ws://{addr}/")).unwrap();
    let mut conn = WsConnection::connect_url_with(&url, "t", fast_heartbeat())
        .await
        .unwrap();
    assert!(matches!(
        conn.next_event().await,
        Some(Ok(WsEvent::Hello { .. }))
    ));
    let end = tokio::time::timeout(Duration::from_secs(5), conn.next_event())
        .await
        .expect("idle timeout should end the stream");
    assert!(end.is_none(), "expected None, got {end:?}");
}

#[tokio::test]
async fn answered_pings_keep_connection_alive() {
    let addr = support::spawn_ws_server_open(vec![HELLO.to_string()], true).await;
    let url = Url::parse(&format!("ws://{addr}/")).unwrap();
    let mut conn = WsConnection::connect_url_with(&url, "t", fast_heartbeat())
        .await
        .unwrap();
    assert!(matches!(
        conn.next_event().await,
        Some(Ok(WsEvent::Hello { .. }))
    ));
    // Three idle timeouts pass; pongs keep it open, so nothing is returned.
    let waited = tokio::time::timeout(Duration::from_millis(600), conn.next_event()).await;
    assert!(waited.is_err(), "connection ended: {waited:?}");
}

#[tokio::test]
async fn upgrade_rejected_with_401_is_unauthorized() {
    let addr = support::spawn_rejecting_server(401).await;
    let url = Url::parse(&format!("ws://{addr}/")).unwrap();
    let result = WsConnection::connect_url(&url, "bogus").await;
    assert_eq!(result.err(), Some(ApiError::Unauthorized));
}

#[tokio::test]
async fn upgrade_rejected_with_500_is_network_error() {
    let addr = support::spawn_rejecting_server(500).await;
    let url = Url::parse(&format!("ws://{addr}/")).unwrap();
    let err = WsConnection::connect_url(&url, "t").await.err();
    assert!(matches!(err, Some(ApiError::Network(_))), "{err:?}");
}

#[tokio::test]
async fn connect_times_out_when_server_never_answers() {
    let addr = support::spawn_blackhole().await;
    let url = Url::parse(&format!("ws://{addr}/")).unwrap();
    let config = WsConfig {
        connect_timeout: Duration::from_millis(100),
        ..WsConfig::default()
    };
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        WsConnection::connect_url_with(&url, "t", config),
    )
    .await
    .expect("connect should give up on its own");
    assert_eq!(result.err(), Some(ApiError::Network("timeout".into())));
}
