use mm_api::{CategoryType, Client, SidebarCategory};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> Client {
    Client::new(&server.uri()).unwrap().with_token("t".into())
}

fn category_json() -> serde_json::Value {
    json!({"id": "cat1", "user_id": "u1", "team_id": "t1", "type": "custom",
           "display_name": "Work", "sorting": "", "sort_order": 30, "muted": false,
           "collapsed": true, "channel_ids": ["c1"]})
}

#[tokio::test]
async fn sidebar_categories_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/u1/teams/t1/channels/categories"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"categories": [category_json()], "order": ["cat1"]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .sidebar_categories("u1", "t1")
        .await
        .unwrap();
    assert_eq!(got.order, ["cat1"]);
    assert_eq!(got.categories[0].kind, CategoryType::Custom);
    assert!(got.categories[0].collapsed);
}

#[tokio::test]
async fn update_category_puts_full_body() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/users/u1/teams/t1/channels/categories/cat1"))
        .and(header("Authorization", "Bearer t"))
        .and(body_json(category_json()))
        .respond_with(ResponseTemplate::new(200).set_body_json(category_json()))
        .expect(1)
        .mount(&server)
        .await;
    let cat: SidebarCategory = serde_json::from_value(category_json()).unwrap();
    let got = client(&server).update_sidebar_category(&cat).await.unwrap();
    assert_eq!(got, cat);
}

#[tokio::test]
async fn my_channel_members_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t1/channels/members"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel_id": "c1", "user_id": "u1", "msg_count": 3, "mention_count": 2,
             "msg_count_root": 1, "mention_count_root": 1, "last_viewed_at": 5,
             "notify_props": {"mark_unread": "mention"}}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).my_channel_members("t1").await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].mention_count, 2);
    assert_eq!(got[0].notify_props.mark_unread, "mention");
}

#[tokio::test]
async fn channel_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c1"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id": "c1", "team_id": "", "type": "D", "name": "a__b", "total_msg_count_root": 4}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).channel("c1").await.unwrap();
    assert_eq!(got.id, "c1");
    assert_eq!(got.total_msg_count_root, 4);
}

#[tokio::test]
async fn my_channel_member_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c1/members/me"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"channel_id": "c1", "user_id": "u1", "mention_count": 7})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).my_channel_member("c1").await.unwrap();
    assert_eq!(got.mention_count, 7);
}

#[tokio::test]
async fn view_channel_sends_crt_flag() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/channels/members/me/view"))
        .and(header("Authorization", "Bearer t"))
        .and(body_json(json!({
            "channel_id": "c1", "prev_channel_id": "", "collapsed_threads_supported": true
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status": "OK", "last_viewed_at_times": {"c1": 9}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    client(&server).view_channel("c1", None).await.unwrap();
}

#[tokio::test]
async fn view_channel_sends_prev_channel() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/channels/members/me/view"))
        .and(body_json(json!({
            "channel_id": "c2", "prev_channel_id": "c1", "collapsed_threads_supported": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&server)
        .await;
    client(&server)
        .view_channel("c2", Some("c1"))
        .await
        .unwrap();
}

#[tokio::test]
async fn my_teams_unread_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/unread"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"team_id": "t1", "msg_count": 5, "mention_count": 2,
             "msg_count_root": 3, "mention_count_root": 1}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).my_teams_unread().await.unwrap();
    assert_eq!(got[0].team_id, "t1");
    assert_eq!(got[0].mention_count_root, 1);
}

#[tokio::test]
async fn my_preferences_decodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/preferences"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"user_id": "u1", "category": "display_settings",
             "name": "collapsed_reply_threads", "value": "on"}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).my_preferences().await.unwrap();
    assert_eq!(got[0].name, "collapsed_reply_threads");
    assert_eq!(got[0].value, "on");
}

#[tokio::test]
async fn client_config_is_authenticated() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .and(query_param("format", "old"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"CollapsedThreads": "always_on", "SiteName": "Mattermost"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server).client_config().await.unwrap();
    assert_eq!(got.collapsed_threads, "always_on");
}

#[tokio::test]
async fn user_statuses_posts_ids() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/status/ids"))
        .and(header("Authorization", "Bearer t"))
        .and(body_json(json!(["u1", "u2"])))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"user_id": "u1", "status": "online"}, {"user_id": "u2", "status": "away"}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let got = client(&server)
        .user_statuses(&["u1".into(), "u2".into()])
        .await
        .unwrap();
    assert_eq!(got[1].status, "away");
}

#[tokio::test]
async fn user_statuses_empty_makes_no_request() {
    let server = MockServer::start().await;
    let got = client(&server).user_statuses(&[]).await.unwrap();
    assert!(got.is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());
}
