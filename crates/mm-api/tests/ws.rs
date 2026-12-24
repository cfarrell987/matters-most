mod support;

use mm_api::{ApiError, Client, WsConnection, WsEvent, parse_event, websocket_url};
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
