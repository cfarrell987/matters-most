use mm_api::{ApiError, Client, MFA_REQUIRED_ERROR_ID, normalize_server_url};
use serde_json::json;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn normalizes_server_urls() {
    let cases = [
        ("chat.example.com", "https://chat.example.com/"),
        ("https://chat.example.com", "https://chat.example.com/"),
        ("https://chat.example.com/", "https://chat.example.com/"),
        ("  https://chat.example.com  ", "https://chat.example.com/"),
        (
            "https://example.com/mattermost",
            "https://example.com/mattermost/",
        ),
        ("http://localhost:8065", "http://localhost:8065/"),
        (
            "https://chat.example.com/?x=1#y",
            "https://chat.example.com/",
        ),
    ];
    for (input, want) in cases {
        assert_eq!(
            normalize_server_url(input).unwrap().as_str(),
            want,
            "{input}"
        );
    }
    assert!(matches!(
        normalize_server_url(""),
        Err(ApiError::InvalidUrl(_))
    ));
    assert!(matches!(
        normalize_server_url("   "),
        Err(ApiError::InvalidUrl(_))
    ));
}

#[tokio::test]
async fn login_stores_token_from_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .and(body_partial_json(
            json!({"login_id": "alice", "password": "pw"}),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Token", "abc")
                .set_body_json(json!({"id": "u1", "username": "alice"})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(&server.uri()).unwrap();
    assert_eq!(client.token(), None);
    let user = client.login("alice", "pw", None).await.unwrap();
    assert_eq!(user.username, "alice");
    assert_eq!(client.token(), Some("abc"));
}

#[tokio::test]
async fn login_mfa_required() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ResponseTemplate::new(401).set_body_json(
            json!({"id": MFA_REQUIRED_ERROR_ID, "message": "mfa", "status_code": 401}),
        ))
        .mount(&server)
        .await;
    let mut client = Client::new(&server.uri()).unwrap();
    let err = client.login("a", "b", None).await.unwrap_err();
    assert!(matches!(err, ApiError::MfaRequired), "{err:?}");
}

#[tokio::test]
async fn login_bad_password_is_unauthorized() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ResponseTemplate::new(401).set_body_json(
            json!({"id": "api.user.login.invalid_credentials", "message": "no", "status_code": 401}),
        ))
        .mount(&server)
        .await;
    let mut client = Client::new(&server.uri()).unwrap();
    let err = client.login("a", "b", None).await.unwrap_err();
    assert!(matches!(err, ApiError::Unauthorized), "{err:?}");
}

#[tokio::test]
async fn server_error_maps_to_http() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({"id": "x", "message": "boom", "status_code": 500})),
        )
        .mount(&server)
        .await;
    let mut client = Client::new(&server.uri()).unwrap();
    let err = client.login("a", "b", None).await.unwrap_err();
    match err {
        ApiError::Http {
            status,
            id,
            message,
        } => {
            assert_eq!((status, id.as_str(), message.as_str()), (500, "x", "boom"));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn unparseable_bodies_map_sensibly() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ResponseTemplate::new(502).set_body_string("bad gateway"))
        .mount(&server)
        .await;
    let mut client = Client::new(&server.uri()).unwrap();
    let err = client.login("a", "b", None).await.unwrap_err();
    assert_eq!(
        err,
        ApiError::Http {
            status: 502,
            id: String::new(),
            message: "bad gateway".into()
        }
    );
}

#[tokio::test]
async fn login_missing_token_header_is_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": "u1", "username": "alice"})),
        )
        .mount(&server)
        .await;
    let mut client = Client::new(&server.uri()).unwrap().with_token("old".into());
    let err = client.login("alice", "pw", None).await.unwrap_err();
    assert!(matches!(err, ApiError::Decode(_)), "{err:?}");
    assert_eq!(client.token(), Some("old"));
}
