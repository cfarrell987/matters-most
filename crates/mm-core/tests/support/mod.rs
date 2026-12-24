//! Local WebSocket test server, self-contained so it can be copied into other
//! crates' tests.
#![allow(dead_code)]

use std::net::SocketAddr;

use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderMap, StatusCode};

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

/// One step of a scripted connection.
pub enum Step {
    /// Send a text frame.
    Text(String),
    /// Wait until the sender fires (or is dropped).
    Wait(oneshot::Receiver<()>),
    /// Close the connection; later steps are ignored.
    Close,
    /// Keep the TCP connection open but never read or write again, so pings
    /// go unanswered (a dead peer without a FIN).
    Silent,
}

/// One scripted connection for `spawn_ws_server_seq`.
pub enum WsScript {
    /// Accept the upgrade and run the steps. Unless a step closes or silences
    /// it, the connection then stays open and keeps reading (which answers
    /// pings) until the client goes away.
    Accept(Vec<Step>),
    /// Refuse the upgrade with this HTTP status.
    Reject(u16),
}

impl WsScript {
    /// Sends `frames`, then closes or stays open.
    pub fn frames(frames: Vec<String>, close: bool) -> WsScript {
        let mut steps: Vec<Step> = frames.into_iter().map(Step::Text).collect();
        if close {
            steps.push(Step::Close);
        }
        WsScript::Accept(steps)
    }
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
            let reject = match &script {
                WsScript::Reject(status) => Some(*status),
                WsScript::Accept(_) => None,
            };
            let accepted = accept_hdr_async(tcp, |req: &Request, resp: Response| {
                headers = req.headers().clone();
                match reject {
                    Some(status) => {
                        let mut err = ErrorResponse::new(None);
                        *err.status_mut() = StatusCode::from_u16(status).unwrap();
                        Err(err)
                    }
                    None => Ok(resp),
                }
            })
            .await;
            let _ = tx.send(headers);
            let (Ok(mut ws), WsScript::Accept(steps)) = (accepted, script) else {
                continue;
            };
            // Each connection runs on its own task so a waiting step does not
            // hold up the next accept.
            tokio::spawn(async move {
                for step in steps {
                    match step {
                        Step::Text(msg) => {
                            let _ = ws.send(Message::text(msg)).await;
                        }
                        Step::Wait(rx) => {
                            let _ = rx.await;
                        }
                        Step::Close => {
                            let _ = ws.close(None).await;
                            return;
                        }
                        Step::Silent => {
                            std::future::pending::<()>().await;
                        }
                    }
                }
                while let Some(Ok(_)) = ws.next().await {}
            });
        }
        // Dropping the listener refuses further connections.
    });
    (addr, rx)
}

pub mod harness;
