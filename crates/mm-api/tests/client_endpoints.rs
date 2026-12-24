use mm_api::{Channel, ChannelType, Client, Post, PostList, Team, User};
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
            nickname: "".into()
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
    let got: PostList = client(&server).channel_posts("c1", 2, 30).await.unwrap();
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
        .channel_posts_since("c1", 1234)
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
