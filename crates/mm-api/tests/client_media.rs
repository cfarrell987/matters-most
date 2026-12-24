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

/// Serves one 200 response on a local port: `chunks` body chunks of 1 KB,
/// with `gap` before each. Content-Length announces the whole body.
async fn trickle_server(chunks: usize, gap: std::time::Duration) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 4096];
        let _ = socket.read(&mut request).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: image/png\r\n\r\n",
            chunks * 1024
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        for _ in 0..chunks {
            tokio::time::sleep(gap).await;
            if socket.write_all(&[1u8; 1024]).await.is_err() {
                return;
            }
        }
        let _ = socket.shutdown().await;
    });
    format!("http://{addr}/img.png")
}

fn short_timeouts(read_ms: u64, total_ms: u64) -> mm_api::MediaTimeouts {
    use std::time::Duration;
    mm_api::MediaTimeouts {
        connect: Duration::from_secs(5),
        read: Duration::from_millis(read_ms),
        total: Duration::from_millis(total_ms),
    }
}

#[tokio::test]
async fn external_fetch_survives_slow_steady_body() {
    // 12 chunks 100 ms apart: 1.2 s in all, three times the read timeout,
    // but never idle for longer than it.
    let url = trickle_server(12, std::time::Duration::from_millis(100)).await;
    let fetcher = ExternalFetcher::with_timeouts(short_timeouts(400, 10_000)).unwrap();
    let bytes = fetcher.fetch(&url).await.unwrap();
    assert_eq!(bytes.len(), 12 * 1024);
}

#[tokio::test]
async fn external_fetch_fails_on_stalled_body() {
    // The second chunk comes after 1.5 s, past the 400 ms read timeout.
    let url = trickle_server(2, std::time::Duration::from_millis(1500)).await;
    let fetcher = ExternalFetcher::with_timeouts(short_timeouts(400, 10_000)).unwrap();
    let started = std::time::Instant::now();
    assert!(matches!(
        fetcher.fetch(&url).await,
        Err(ApiError::Network(_))
    ));
    assert!(started.elapsed() < std::time::Duration::from_millis(1400));
}

#[tokio::test]
async fn external_fetch_bounded_by_total_timeout() {
    // Steady, but longer in all than the 600 ms total cap.
    let url = trickle_server(20, std::time::Duration::from_millis(100)).await;
    let fetcher = ExternalFetcher::with_timeouts(short_timeouts(400, 600)).unwrap();
    assert!(matches!(
        fetcher.fetch(&url).await,
        Err(ApiError::Network(_))
    ));
}

#[test]
fn media_timeouts_default_to_idle_read_and_generous_total() {
    let t = mm_api::MediaTimeouts::default();
    assert_eq!(t.read, std::time::Duration::from_secs(30));
    assert_eq!(t.total, mm_api::MEDIA_TOTAL_TIMEOUT);
    assert_eq!(
        mm_api::MEDIA_TOTAL_TIMEOUT,
        std::time::Duration::from_secs(300)
    );
}
