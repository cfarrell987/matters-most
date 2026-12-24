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

/// One scripted connection for `spawn_ws_server_seq`.
pub struct WsScript {
    pub frames: Vec<String>,
    /// Close after sending the frames; otherwise stay open until the client
    /// goes away.
    pub close: bool,
}

/// Like `spawn_ws_server`, but accepts successive connections, serving
/// `scripts[i]` to the i-th one. Headers of each upgrade request are sent on
/// the returned channel. Connections beyond the scripts are refused.
pub async fn spawn_ws_server_seq(
    scripts: Vec<WsScript>,
) -> (SocketAddr, tokio::sync::mpsc::UnboundedReceiver<HeaderMap>) {
    use futures_util::{SinkExt, StreamExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        for script in scripts {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let mut headers = HeaderMap::new();
            let Ok(mut ws) = accept_hdr_async(tcp, |req: &Request, resp: Response| {
                headers = req.headers().clone();
                Ok(resp)
            })
            .await
            else {
                continue;
            };
            let _ = tx.send(headers);
            for msg in script.frames {
                let _ = ws.send(Message::text(msg)).await;
            }
            if script.close {
                let _ = ws.close(None).await;
            } else {
                tokio::spawn(async move { while let Some(Ok(_)) = ws.next().await {} });
            }
        }
        // Dropping the listener refuses further connections.
    });
    (addr, rx)
}
