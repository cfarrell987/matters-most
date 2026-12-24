use mm_api::{ApiError, Client, ExternalFetcher, MAX_MEDIA_BYTES};
use wiremock::matchers::{header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn file_preview_sends_bearer_and_returns_bytes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/files/f1/preview"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1u8, 2, 3]))
        .expect(1)
        .mount(&server)
        .await;
    let client = Client::new(&server.uri()).unwrap().with_token("t".into());
    assert_eq!(client.file_preview("f1").await.unwrap(), vec![1, 2, 3]);
}

#[tokio::test]
async fn emoji_image_sends_bearer_and_returns_bytes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/emoji/e1/image"))
        .and(header("Authorization", "Bearer t"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![9u8, 8]))
        .expect(1)
        .mount(&server)
        .await;
    let client = Client::new(&server.uri()).unwrap().with_token("t".into());
    assert_eq!(client.emoji_image("e1").await.unwrap(), vec![9, 8]);
}

#[tokio::test]
async fn media_401_maps_to_unauthorized() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let client = Client::new(&server.uri()).unwrap().with_token("bad".into());
    assert_eq!(
        client.file_preview("f1").await.unwrap_err(),
        ApiError::Unauthorized
    );
    assert_eq!(
        client.emoji_image("e1").await.unwrap_err(),
        ApiError::Unauthorized
    );
}

#[tokio::test]
async fn external_fetch_sends_no_authorization() {
    let server = MockServer::start().await;
    // Mounted first so the more specific "has Authorization" mock wins if it matches.
    Mock::given(method("GET"))
        .and(path("/img.png"))
        .and(header_exists("Authorization"))
        .respond_with(ResponseTemplate::new(400))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img.png"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![7u8]))
        .expect(1)
        .mount(&server)
        .await;
    let fetcher = ExternalFetcher::new().unwrap();
    let bytes = fetcher
        .fetch(&format!("{}/img.png", server.uri()))
        .await
        .unwrap();
    assert_eq!(bytes, vec![7]);
}

#[tokio::test]
async fn external_fetch_aborts_past_size_cap() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8; 65 * 1024 * 1024]))
        .mount(&server)
        .await;
    let fetcher = ExternalFetcher::new().unwrap();
    let err = fetcher
        .fetch(&format!("{}/big", server.uri()))
        .await
        .unwrap_err();
    assert_eq!(err, ApiError::Decode("too large".into()));
    assert_eq!(MAX_MEDIA_BYTES, 64 * 1024 * 1024);
}

#[tokio::test]
async fn external_fetch_reads_large_body_under_cap() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8; 21 * 1024 * 1024]))
        .mount(&server)
        .await;
    let fetcher = ExternalFetcher::new().unwrap();
    let bytes = fetcher
        .fetch(&format!("{}/big", server.uri()))
        .await
        .unwrap();
    assert_eq!(bytes.len(), 21 * 1024 * 1024);
}

#[tokio::test]
async fn external_fetch_rejects_non_http_url() {
    let fetcher = ExternalFetcher::new().unwrap();
    assert!(matches!(
        fetcher.fetch("file:///etc/passwd").await,
        Err(ApiError::InvalidUrl(_))
    ));
}

#[tokio::test]
async fn external_fetch_rejects_non_http_redirect() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "file:///x"))
        .mount(&server)
        .await;
    let fetcher = ExternalFetcher::new().unwrap();
    assert!(fetcher.fetch(&format!("{}/r", server.uri())).await.is_err());
}

#[tokio::test]
async fn external_fetch_follows_one_redirect() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/a"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/b"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/b"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![5u8, 5]))
        .mount(&server)
        .await;
    let fetcher = ExternalFetcher::new().unwrap();
    let bytes = fetcher.fetch(&format!("{}/a", server.uri())).await.unwrap();
    assert_eq!(bytes, vec![5, 5]);
}

/// Serves `/r0` → `/r1` → … → `/r{hops}`, the last answering 200.
async fn redirect_chain(hops: usize) -> MockServer {
    let server = MockServer::start().await;
    for i in 0..hops {
        Mock::given(method("GET"))
            .and(path(format!("/r{i}")))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", format!("/r{}", i + 1)),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("/r{hops}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![7u8]))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn external_fetch_follows_at_most_five_redirects() {
    let fetcher = ExternalFetcher::new().unwrap();
    let five = redirect_chain(5).await;
    let bytes = fetcher.fetch(&format!("{}/r0", five.uri())).await.unwrap();
    assert_eq!(bytes, vec![7]);
    let six = redirect_chain(6).await;
    assert!(fetcher.fetch(&format!("{}/r0", six.uri())).await.is_err());
}
