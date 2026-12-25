use mm_api::{Channel, ChannelType, Client, Post, PostList, Preference, Team, User};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> Client {
    Client::new(&server.uri()).unwrap().with_token("t".into())
}

fn user(id: &str) -> serde_json::Value {
    json!({"id": id, "username": format!("u{id}"), "first_name": "A", "last_name": "B", "nickname": ""})
}

fn post_json() -> serde_json::Value {
    json!({"id": "p1", "create_at": 5, "update_at": 5, "delete_at": 0, "user_id": "u1",
           "channel_id": "c1", "root_id": "", "message": "hi", "type": "", "props": {}})
}

fn post_list_json() -> serde_json::Value {
    json!({"order": ["p1"], "posts": {"p1": post_json()}, "next_post_id": "", "prev_post_id": ""})
}

#[tokio::test]
async fn me_decodes_user() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(user("u1")))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).me().await.unwrap();
    assert_eq!(
        got,
        User {
            id: "u1".into(),
            username: "uu1".into(),
            first_name: "A".into(),
            last_name: "B".into(),
            nickname: "".into(),
            ..Default::default()
        }
    );
}

#[tokio::test]
async fn my_teams_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{"id": "t1", "name": "town", "display_name": "Town"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).my_teams().await.unwrap();
    assert_eq!(
        got,
        vec![Team {
            id: "t1".into(),
            name: "town".into(),
            display_name: "Town".into()
        }]
    );
}

#[tokio::test]
async fn my_channels_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t1/channels"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": "c1", "team_id": "t1", "type": "P", "name": "n", "display_name": "N", "last_post_at": 9}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).my_channels("t1").await.unwrap();
    assert_eq!(
        got,
        vec![Channel {
            id: "c1".into(),
            team_id: "t1".into(),
            kind: ChannelType::Private,
            name: "n".into(),
            display_name: "N".into(),
            last_post_at: 9,
            ..Default::default()
        }]
    );
}

#[tokio::test]
async fn users_by_ids_posts_array() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/ids"))
        .and(header("Authorization", "Bearer t"))
        .and(body_json(json!(["u1", "u2"])))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([user("u1"), user("u2")])))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .users_by_ids(&["u1".to_string(), "u2".to_string()])
        .await
        .unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].id, "u2");
}

#[tokio::test]
async fn users_by_ids_empty_makes_no_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(0)
        .mount(&server)
        .await;
    let got = client(&server).users_by_ids(&[]).await.unwrap();
    assert!(got.is_empty());
}

#[tokio::test]
async fn channel_posts_sends_paging() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c1/posts"))
        .and(header("Authorization", "Bearer t"))
        .and(query_param("page", "2"))
        .and(query_param("per_page", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(post_list_json()))
        .expect(1)
        .mount(&server)
        .await;
    let got: PostList = client(&server)
        .channel_posts("c1", 2, 30, false)
        .await
        .unwrap();
    assert_eq!(got.order, vec!["p1".to_string()]);
    assert_eq!(got.posts["p1"].message, "hi");
}

#[tokio::test]
async fn channel_posts_since_sends_since() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c1/posts"))
        .and(header("Authorization", "Bearer t"))
        .and(query_param("since", "1234"))
        .respond_with(ResponseTemplate::new(200).set_body_json(post_list_json()))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .channel_posts_since("c1", 1234, false)
        .await
        .unwrap();
    assert_eq!(got.posts.len(), 1);
}

#[tokio::test]
async fn create_post_sends_body_with_root() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .and(header("Authorization", "Bearer t"))
        .and(body_json(
            json!({"channel_id": "c1", "message": "hi", "root_id": "r1"}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(post_json()))
        .expect(1)
        .mount(&server)
        .await;
    let got: Post = client(&server)
        .create_post("c1", "hi", Some("r1"))
        .await
        .unwrap();
    assert_eq!(got.id, "p1");
}

#[tokio::test]
async fn create_post_omits_root_when_none() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .and(body_json(json!({"channel_id": "c1", "message": "hi"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(post_json()))
        .expect(1)
        .mount(&server)
        .await;
    client(&server).create_post("c1", "hi", None).await.unwrap();
}

#[tokio::test]
async fn logout_posts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/logout"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&server)
        .await;
    client(&server).logout().await.unwrap();
}

#[tokio::test]
async fn requests_use_server_subpath() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/mattermost/api/v4/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(user("u1")))
        .expect(1)
        .mount(&server)
        .await;
    let c = Client::new(&format!("{}/mattermost", server.uri()))
        .unwrap()
        .with_token("t".into());
    assert_eq!(c.me().await.unwrap().id, "u1");
}

#[tokio::test]
async fn ping_gets_system_ping() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/system/ping"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&server)
        .await;
    Client::new(&server.uri()).unwrap().ping().await.unwrap();
}

#[tokio::test]
async fn channel_posts_collapsed_sends_crt_flags() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c1/posts"))
        .and(query_param("page", "0"))
        .and(query_param("collapsedThreads", "true"))
        .and(query_param("collapsedThreadsExtended", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(post_list_json()))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .channel_posts("c1", 0, 30, true)
        .await
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c1/posts"))
        .and(query_param("since", "9"))
        .and(query_param("collapsedThreads", "true"))
        .and(query_param("collapsedThreadsExtended", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(post_list_json()))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .channel_posts_since("c1", 9, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn channel_posts_inline_sends_no_crt_flags() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c1/posts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(post_list_json()))
        .mount(&server)
        .await;
    let c = client(&server);
    c.channel_posts("c1", 0, 30, false).await.unwrap();
    c.channel_posts_since("c1", 9, false).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert!(
            !request.url.query().unwrap_or_default().contains("ollapsed"),
            "unexpected CRT flag in {}",
            request.url
        );
    }
}

fn thread_json(id: &str) -> serde_json::Value {
    json!({"id": id, "reply_count": 3, "last_reply_at": 50, "last_viewed_at": 40,
           "unread_replies": 2, "unread_mentions": 1, "is_urgent": false, "delete_at": 0,
           "participants": [user("u1")],
           "post": {"id": id, "channel_id": "c1", "reply_count": 3, "is_following": true}})
}

#[tokio::test]
async fn post_thread_decodes_root_and_replies() {
    let server = MockServer::start().await;
    let body = json!({"order": ["r1", "p2"], "posts": {
        "r1": {"id": "r1", "reply_count": 1, "last_reply_at": 7, "is_following": true},
        "p2": {"id": "p2", "root_id": "r1"}}});
    Mock::given(method("GET"))
        .and(path("/api/v4/posts/r1/thread"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).post_thread("r1").await.unwrap();
    assert_eq!(got.order.len(), 2);
    assert_eq!(got.posts["r1"].reply_count, 1);
    assert_eq!(got.posts["r1"].is_following, Some(true));
}

#[tokio::test]
async fn user_threads_pages_with_before() {
    let server = MockServer::start().await;
    let body = json!({"total": 12, "total_unread_threads": 4, "total_unread_mentions": 1,
                      "threads": [thread_json("r1")]});
    Mock::given(method("GET"))
        .and(path("/api/v4/users/u1/teams/t1/threads"))
        .and(query_param("before", "t9"))
        .and(query_param("per_page", "25"))
        .and(query_param("extended", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .user_threads("u1", "t1", Some("t9"), 25, false)
        .await
        .unwrap();
    assert_eq!(
        (
            got.total,
            got.total_unread_threads,
            got.total_unread_mentions
        ),
        (12, 4, 1)
    );
    assert_eq!(got.threads[0].unread_replies, 2);
    assert_eq!(got.threads[0].participants[0].id, "u1");
}

#[tokio::test]
async fn user_threads_totals_only_sends_flag() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/u1/teams/t1/threads"))
        .and(query_param("totalsOnly", "true"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"total": 1, "total_unread_threads": 1, "threads": null})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .user_threads("u1", "t1", None, 25, true)
        .await
        .unwrap();
    assert_eq!(got.total_unread_threads, 1);
    assert!(got.threads.is_empty());
}

#[tokio::test]
async fn user_thread_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/u1/teams/t1/threads/r1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(thread_json("r1")))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).user_thread("u1", "t1", "r1").await.unwrap();
    assert_eq!(got.reply_count, 3);
    assert_eq!(got.post.id, "r1");
}

#[tokio::test]
async fn follow_puts_and_unfollow_deletes() {
    let server = MockServer::start().await;
    for verb in ["PUT", "DELETE"] {
        Mock::given(method(verb))
            .and(path("/api/v4/users/u1/teams/t1/threads/r1/following"))
            .and(header("Authorization", "Bearer t"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
            .expect(1)
            .mount(&server)
            .await;
    }
    let c = client(&server);
    c.set_thread_following("u1", "t1", "r1", true)
        .await
        .unwrap();
    c.set_thread_following("u1", "t1", "r1", false)
        .await
        .unwrap();
}

#[tokio::test]
async fn mark_thread_read_puts_timestamp_path() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path(
            "/api/v4/users/u1/teams/t1/threads/r1/read/1700000000000",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(thread_json("r1")))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .mark_thread_read("u1", "t1", "r1", 1_700_000_000_000)
        .await
        .unwrap();
    assert_eq!(got.id, "r1");
}

#[tokio::test]
async fn save_preferences_puts_array() {
    let server = MockServer::start().await;
    let prefs = vec![Preference {
        user_id: "u1".into(),
        category: "display_settings".into(),
        name: "collapsed_reply_threads".into(),
        value: "off".into(),
    }];
    Mock::given(method("PUT"))
        .and(path("/api/v4/users/u1/preferences"))
        .and(body_json(serde_json::to_value(&prefs).unwrap()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .save_preferences("u1", &prefs)
        .await
        .unwrap();
}

#[tokio::test]
async fn add_reaction_posts_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/reactions"))
        .and(body_json(
            json!({"user_id": "u1", "post_id": "p1", "emoji_name": "smile"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"user_id": "u1", "post_id": "p1", "emoji_name": "smile", "create_at": 8}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .add_reaction("u1", "p1", "smile")
        .await
        .unwrap();
    assert_eq!((got.emoji_name.as_str(), got.create_at), ("smile", 8));
}

#[tokio::test]
async fn remove_reaction_encodes_plus() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .remove_reaction("u1", "p1", "+1")
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests[0]
            .url
            .path()
            .ends_with("/users/u1/posts/p1/reactions/%2B1")
    );
}

#[tokio::test]
async fn patch_post_puts_message() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/posts/p1/patch"))
        .and(body_json(json!({"message": "new"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"id": "p1", "message": "new", "edit_at": 5, "channel_id": "c1"}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).patch_post("p1", "new").await.unwrap();
    assert_eq!((got.message.as_str(), got.edit_at), ("new", 5));
}

#[tokio::test]
async fn delete_post_deletes() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v4/posts/p1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&server)
        .await;
    client(&server).delete_post("p1").await.unwrap();
}

#[tokio::test]
async fn publish_typing_posts_parent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/u1/typing"))
        .and(body_json(json!({"channel_id": "c1", "parent_id": "r1"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .publish_typing("u1", "c1", "r1")
        .await
        .unwrap();
}

#[tokio::test]
async fn custom_emoji_pages() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/emoji"))
        .and(query_param("page", "1"))
        .and(query_param("per_page", "200"))
        .and(query_param("sort", "name"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{"id": "e1", "name": "party"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).custom_emoji(1, 200).await.unwrap();
    assert_eq!(got[0].name, "party");
}
