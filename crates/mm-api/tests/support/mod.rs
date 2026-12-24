//! Local WebSocket test server, self-contained so it can be copied into other
//! crates' tests.
#![allow(dead_code)]

use std::net::SocketAddr;

use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderMap;

/// Binds 127.0.0.1:0, accepts one WebSocket client, sends each `script` entry
/// as a text frame, then closes. The join handle yields the headers of the
/// client's upgrade request.
pub async fn spawn_ws_server(script: Vec<String>) -> (SocketAddr, JoinHandle<HeaderMap>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut headers = HeaderMap::new();
        let mut ws = accept_hdr_async(tcp, |req: &Request, resp: Response| {
            headers = req.headers().clone();
            Ok(resp)
        })
        .await
        .unwrap();
        use futures_util::SinkExt;
        for msg in script {
            ws.send(Message::text(msg)).await.unwrap();
        }
        ws.close(None).await.unwrap();
        headers
    });
    (addr, handle)
}

/// Accepts one WebSocket client and sends `script`. Then, with `answer_pings`,
/// keeps reading (tungstenite answers pings while reading); otherwise holds
/// the connection open without ever reading or writing again.
pub async fn spawn_ws_server_open(script: Vec<String>, answer_pings: bool) -> SocketAddr {
    use futures_util::{SinkExt, StreamExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        for msg in script {
            ws.send(Message::text(msg)).await.unwrap();
        }
        if answer_pings {
            while let Some(Ok(_)) = ws.next().await {}
        } else {
            let _ws = ws;
            std::future::pending::<()>().await;
        }
    });
    addr
}

/// Accepts one client and refuses its WebSocket upgrade with `status`.
pub async fn spawn_rejecting_server(status: u16) -> SocketAddr {
    use tokio_tungstenite::tungstenite::handshake::server::ErrorResponse;
    use tokio_tungstenite::tungstenite::http::StatusCode;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let _ = accept_hdr_async(tcp, |_: &Request, _: Response| {
            let mut err = ErrorResponse::new(None);
            *err.status_mut() = StatusCode::from_u16(status).unwrap();
            Err(err)
        })
        .await;
    });
    addr
}

/// Accepts TCP connections and never answers.
pub async fn spawn_blackhole() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((tcp, _)) = listener.accept().await {
            held.push(tcp);
        }
    });
    addr
}
