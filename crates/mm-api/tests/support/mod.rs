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
