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
        Some(WsEvent::Posted { post: p, .. }) => {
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
    let text = r#"{"event":"emoji_added","data":{},"broadcast":{},"seq":4}"#;
    assert_eq!(
        parse_event(text).unwrap(),
        Some(WsEvent::Other("emoji_added".into()))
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
        Some(Ok(WsEvent::Posted { post: p, .. })) if p.id == "p1"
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

fn frame(event: &str, data: &str, broadcast: &str) -> String {
    format!(r#"{{"event":"{event}","data":{data},"broadcast":{broadcast},"seq":1}}"#)
}

#[test]
fn posted_carries_mentions_and_team_id() {
    let text = frame(
        "posted",
        &format!(
            r#"{{"channel_type":"O","mentions":"[\"u7\",\"u8\"]","post":"{POST_JSON}","team_id":"t1"}}"#
        ),
        r#"{"channel_id":"c1"}"#,
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::Posted {
            post,
            mentions,
            team_id,
            ..
        }) => {
            assert_eq!(post.id, "p1");
            assert_eq!(mentions, vec!["u7", "u8"]);
            assert_eq!(team_id, "t1");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn posted_without_mentions_is_empty() {
    let text = frame(
        "posted",
        &format!(r#"{{"channel_type":"D","post":"{POST_JSON}","team_id":""}}"#),
        "{}",
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::Posted {
            mentions, team_id, ..
        }) => {
            assert!(mentions.is_empty());
            assert_eq!(team_id, "");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn multiple_channels_viewed_parses_times() {
    let text = frame(
        "multiple_channels_viewed",
        r#"{"channel_times":{"c1":1798110892537,"c2":5}}"#,
        r#"{"user_id":"u1"}"#,
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::ChannelsViewed { times }) => {
            assert_eq!(times.len(), 2);
            assert_eq!(times["c1"], 1798110892537);
            assert_eq!(times["c2"], 5);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn channel_viewed_maps_to_channels_viewed() {
    let text = frame(
        "channel_viewed",
        r#"{"channel_id":"c1"}"#,
        r#"{"user_id":"u1"}"#,
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::ChannelsViewed { times }) => {
            assert_eq!(times.len(), 1);
            // Taken from the system clock: some time after 2020.
            assert!(times["c1"] > 1_577_836_800_000);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn sidebar_category_updated_decodes_inner_json() {
    let text = frame(
        "sidebar_category_updated",
        r#"{"updatedCategories":"[{\"id\":\"favorites_u1_t1\",\"user_id\":\"u1\",\"team_id\":\"t1\",\"type\":\"favorites\",\"display_name\":\"Favorites\",\"sorting\":\"\",\"muted\":false,\"collapsed\":true,\"channel_ids\":[\"c1\"]}]"}"#,
        r#"{"user_id":"u1","team_id":"t1"}"#,
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::CategoriesUpdated(cats)) => {
            assert_eq!(cats.len(), 1);
            assert_eq!(cats[0].id, "favorites_u1_t1");
            assert!(cats[0].collapsed);
            assert_eq!(cats[0].channel_ids, vec!["c1"]);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn category_created_uses_broadcast_team() {
    for name in [
        "sidebar_category_created",
        "sidebar_category_deleted",
        "sidebar_category_order_updated",
    ] {
        let text = frame(name, r#"{"team_id":"from_data"}"#, r#"{"team_id":"t1"}"#);
        assert_eq!(
            parse_event(&text).unwrap(),
            Some(WsEvent::CategoriesChanged {
                team_id: "t1".into()
            }),
            "{name}"
        );
    }
    let text = frame("sidebar_category_created", r#"{"team_id":"t2"}"#, "{}");
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::CategoriesChanged {
            team_id: "t2".into()
        })
    );
}

#[test]
fn direct_added_is_channel_joined() {
    let text = frame(
        "direct_added",
        r#"{"creator_id":"u1","teammate_id":"u2"}"#,
        r#"{"channel_id":"c9"}"#,
    );
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::ChannelJoined {
            channel_id: "c9".into(),
            user_id: String::new()
        })
    );
    let text = frame(
        "group_added",
        r#"{"teammate_ids":"[]"}"#,
        r#"{"channel_id":"c8"}"#,
    );
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::ChannelJoined {
            channel_id: "c8".into(),
            user_id: String::new()
        })
    );
}

#[test]
fn user_added_carries_user_id() {
    let text = frame(
        "user_added",
        r#"{"user_id":"u5","team_id":"t1"}"#,
        r#"{"channel_id":"c3"}"#,
    );
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::ChannelJoined {
            channel_id: "c3".into(),
            user_id: "u5".into()
        })
    );
}

#[test]
fn user_removed_reads_data_then_broadcast() {
    let text = frame(
        "user_removed",
        r#"{"channel_id":"c1","user_id":"u1"}"#,
        r#"{"channel_id":"cb","user_id":"ub"}"#,
    );
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::ChannelLeft {
            channel_id: "c1".into(),
            user_id: "u1".into()
        })
    );
    let text = frame(
        "user_removed",
        r#"{"remover_id":"u2"}"#,
        r#"{"channel_id":"cb","user_id":"ub"}"#,
    );
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::ChannelLeft {
            channel_id: "cb".into(),
            user_id: "ub".into()
        })
    );
}

#[test]
fn channel_updated_decodes_inner_json() {
    let text = frame(
        "channel_updated",
        r#"{"channel":"{\"id\":\"c1\",\"team_id\":\"t1\",\"type\":\"P\",\"name\":\"n\",\"display_name\":\"New Name\",\"delete_at\":0}"}"#,
        r#"{"channel_id":"c1"}"#,
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::ChannelUpdated(ch)) => {
            assert_eq!(ch.id, "c1");
            assert_eq!(ch.display_name, "New Name");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn channel_deleted_parses() {
    let text = frame(
        "channel_deleted",
        r#"{"channel_id":"c1","delete_at":123}"#,
        r#"{"team_id":"t1"}"#,
    );
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::ChannelDeleted {
            channel_id: "c1".into()
        })
    );
}

#[test]
fn status_change_parses() {
    let text = frame(
        "status_change",
        r#"{"user_id":"u2","status":"away"}"#,
        r#"{"user_id":"u2"}"#,
    );
    assert_eq!(
        parse_event(&text).unwrap(),
        Some(WsEvent::StatusChanged {
            user_id: "u2".into(),
            status: "away".into()
        })
    );
}

#[test]
fn preferences_changed_decodes_inner_json() {
    let text = frame(
        "preferences_changed",
        r#"{"preferences":"[{\"user_id\":\"u1\",\"category\":\"display_settings\",\"name\":\"collapsed_reply_threads\",\"value\":\"on\"}]"}"#,
        r#"{"user_id":"u1"}"#,
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::PreferencesChanged(prefs)) => {
            assert_eq!(prefs.len(), 1);
            assert_eq!(prefs[0].name, "collapsed_reply_threads");
            assert_eq!(prefs[0].value, "on");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn bad_inner_json_is_decode_error() {
    for (name, data) in [
        (
            "sidebar_category_updated",
            r#"{"updatedCategories":"{oops"}"#,
        ),
        ("channel_updated", r#"{"channel":"{oops"}"#),
        ("preferences_changed", r#"{"preferences":"{oops"}"#),
        ("posted", r#"{"mentions":"[]","post":"{oops"}"#),
    ] {
        let text = frame(name, data, "{}");
        assert!(
            matches!(parse_event(&text), Err(ApiError::Decode(_))),
            "{name}"
        );
    }
}

#[test]
fn bad_mentions_keep_the_post_with_no_mentions() {
    let post = r#"{\"id\":\"p1\",\"channel_id\":\"c1\"}"#;
    for mentions in [r#""{oops""#, "null", "42", r#""[1,2]""#] {
        let data = format!(r#"{{"mentions":{mentions},"post":"{post}"}}"#);
        let text = frame("posted", &data, "{}");
        match parse_event(&text) {
            Ok(Some(WsEvent::Posted {
                post, mentions: m, ..
            })) => {
                assert_eq!(post.id, "p1", "{mentions}");
                assert!(m.is_empty(), "{mentions}");
            }
            other => panic!("{mentions}: {other:?}"),
        }
    }
}

fn thread_json_text() -> &'static str {
    r#"{"id":"r1","reply_count":3,"last_reply_at":50,"last_viewed_at":40,"unread_replies":2,"unread_mentions":1,"participants":[{"id":"u1"}],"post":{"id":"r1","channel_id":"c1"}}"#
}

#[test]
fn thread_updated_decodes_string_payload() {
    let data = serde_json::json!({"thread": thread_json_text()});
    let text = serde_json::json!({"event":"thread_updated","data":data,"broadcast":{"team_id":"t1"},"seq":5})
        .to_string();
    match parse_event(&text).unwrap() {
        Some(WsEvent::ThreadUpdated { team_id, thread }) => {
            assert_eq!(team_id, "t1");
            assert_eq!(thread.id, "r1");
            assert_eq!(thread.unread_replies, 2);
            assert_eq!(thread.post.channel_id, "c1");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn thread_updated_decodes_object_payload() {
    let thread: serde_json::Value = serde_json::from_str(thread_json_text()).unwrap();
    let text = serde_json::json!({"event":"thread_updated","data":{"thread":thread},"broadcast":{"team_id":"t1"},"seq":5})
        .to_string();
    assert!(matches!(
        parse_event(&text).unwrap(),
        Some(WsEvent::ThreadUpdated { thread, .. }) if thread.reply_count == 3
    ));
}

#[test]
fn thread_follow_changed_decodes() {
    let text = r#"{"event":"thread_follow_changed","data":{"thread_id":"r1","state":false,"reply_count":3},"broadcast":{"team_id":"t1"},"seq":6}"#;
    assert_eq!(
        parse_event(text).unwrap(),
        Some(WsEvent::ThreadFollowChanged {
            team_id: "t1".into(),
            thread_id: "r1".into(),
            following: false,
            reply_count: 3
        })
    );
}

#[test]
fn thread_read_changed_without_thread_id_is_all() {
    let text = r#"{"event":"thread_read_changed","data":{"timestamp":99,"unread_replies":0,"unread_mentions":0,"team_id":"t1"},"broadcast":{},"seq":7}"#;
    assert_eq!(
        parse_event(text).unwrap(),
        Some(WsEvent::ThreadReadChanged {
            team_id: "t1".into(),
            thread_id: None,
            timestamp: 99,
            unread_replies: 0,
            unread_mentions: 0
        })
    );
    let one = r#"{"event":"thread_read_changed","data":{"thread_id":"r1","timestamp":99,"unread_replies":1,"unread_mentions":1},"broadcast":{"team_id":"t2"},"seq":8}"#;
    assert!(matches!(
        parse_event(one).unwrap(),
        Some(WsEvent::ThreadReadChanged { team_id, thread_id: Some(id), .. }) if team_id == "t2" && id == "r1"
    ));
}

#[test]
fn reaction_added_decodes_string_payload() {
    let text = r#"{"event":"reaction_added","data":{"reaction":"{\"user_id\":\"u1\",\"post_id\":\"p1\",\"emoji_name\":\"smile\",\"create_at\":7,\"channel_id\":\"c1\"}"},"broadcast":{"channel_id":"c1"},"seq":5}"#;
    match parse_event(text).unwrap() {
        Some(WsEvent::ReactionAdded(r)) => {
            assert_eq!(
                (
                    r.user_id.as_str(),
                    r.post_id.as_str(),
                    r.emoji_name.as_str()
                ),
                ("u1", "p1", "smile")
            );
            assert_eq!((r.channel_id.as_str(), r.create_at), ("c1", 7));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn reaction_added_accepts_object_payload() {
    let text = r#"{"event":"reaction_added","data":{"reaction":{"user_id":"u1","post_id":"p1","emoji_name":"smile"}},"broadcast":{"channel_id":"c4"},"seq":5}"#;
    match parse_event(text).unwrap() {
        Some(WsEvent::ReactionAdded(r)) => assert_eq!(r.channel_id, "c4"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn reaction_removed_takes_broadcast_channel() {
    let text = r#"{"event":"reaction_removed","data":{"reaction":"{\"user_id\":\"u1\",\"post_id\":\"p1\",\"emoji_name\":\"+1\",\"channel_id\":\"\"}"},"broadcast":{"channel_id":"c9"},"seq":6}"#;
    match parse_event(text).unwrap() {
        Some(WsEvent::ReactionRemoved(r)) => {
            assert_eq!(r.channel_id, "c9");
            assert_eq!(r.emoji_name, "+1");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn typing_decodes() {
    let text = r#"{"event":"typing","data":{"user_id":"u2","parent_id":"r1"},"broadcast":{"channel_id":"c1","omit_users":{"u1":true}},"seq":7}"#;
    assert_eq!(
        parse_event(text).unwrap(),
        Some(WsEvent::Typing {
            channel_id: "c1".into(),
            parent_id: "r1".into(),
            user_id: "u2".into()
        })
    );
}

#[test]
fn post_deleted_with_zero_delete_at_still_decodes() {
    let text = r#"{"event":"post_deleted","data":{"delete_by":"u1","post":"{\"id\":\"p1\",\"create_at\":3,\"update_at\":4,\"delete_at\":0,\"user_id\":\"u1\",\"channel_id\":\"c1\",\"root_id\":\"\",\"message\":\"gone\",\"type\":\"\",\"metadata\":{}}"},"broadcast":{"channel_id":"c1"},"seq":8}"#;
    match parse_event(text).unwrap() {
        Some(WsEvent::PostDeleted(p)) => {
            assert_eq!(p.id, "p1");
            assert_eq!(p.delete_at, 0);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn posted_meta_decodes() {
    let text = frame(
        "posted",
        &format!(
            r#"{{"channel_type":"D","channel_display_name":"@admin","sender_name":"@admin","followers":"[\"u1\"]","post":"{POST_JSON}","team_id":""}}"#
        ),
        "{}",
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::Posted { meta, .. }) => {
            assert_eq!(meta.followers, Some(vec!["u1".to_string()]));
            assert_eq!(meta.channel_type, "D");
            assert_eq!(meta.channel_display_name, "@admin");
            assert_eq!(meta.sender_name, "@admin");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn posted_without_followers_is_none() {
    let text = frame("posted", &format!(r#"{{"post":"{POST_JSON}"}}"#), "{}");
    match parse_event(&text).unwrap() {
        Some(WsEvent::Posted { meta, .. }) => assert_eq!(meta.followers, None),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn posted_bad_followers_is_none_and_keeps_post() {
    let text = frame(
        "posted",
        &format!(r#"{{"followers":"not json","post":"{POST_JSON}"}}"#),
        "{}",
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::Posted { post, meta, .. }) => {
            assert_eq!(post.id, "p1");
            assert_eq!(meta.followers, None);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn user_updated_decodes() {
    let text = frame(
        "user_updated",
        r#"{"user":{"id":"u1","username":"alice","notify_props":{"desktop":"all"}}}"#,
        "{}",
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::UserUpdated(user)) => {
            assert_eq!(user.username, "alice");
            assert_eq!(user.notify_props.desktop, "all");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn channel_member_updated_decodes_string_payload() {
    let text = frame(
        "channel_member_updated",
        r#"{"channelMember":"{\"channel_id\":\"c1\",\"user_id\":\"u1\",\"msg_count\":39,\"notify_props\":{\"desktop\":\"mention\",\"mark_unread\":\"all\"}}"}"#,
        "{}",
    );
    match parse_event(&text).unwrap() {
        Some(WsEvent::ChannelMemberUpdated(m)) => {
            assert_eq!(m.channel_id, "c1");
            assert_eq!(m.notify_props.desktop, "mention");
        }
        other => panic!("unexpected {other:?}"),
    }
}
