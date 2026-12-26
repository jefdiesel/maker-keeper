//! A minimal JSON-RPC-over-HTTP server in front of the mock maker, so the
//! real transport can be exercised end to end and the demo has something to
//! talk to. Not a general HTTP server.

use crate::mock::MockMaker;
use crate::rpc::read_http_message;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::io::{Read, Write};
use std::sync::Arc;

#[derive(Deserialize)]
struct Request<'a> {
    #[serde(borrow, default)]
    id: Option<&'a RawValue>,
    method: String,
    #[serde(borrow)]
    params: Vec<&'a RawValue>,
}

/// Handles one connection: one request, one reply, close.
pub fn serve_connection<S: Read + Write>(mut stream: S, maker: &MockMaker) {
    let body = match read_http_message(&mut stream, 1024 * 1024, false) {
        Ok((_, b)) => b,
        Err(_) => return,
    };
    let text = String::from_utf8_lossy(&body);
    let reply = match serde_json::from_str::<Request>(&text) {
        Ok(req) if req.params.len() == 1 => {
            let id = req.id.map(|r| r.get()).unwrap_or("null");
            match maker.handle(&req.method, req.params[0].get()) {
                Ok(result) => format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#),
                // A simulated lost reply: close without answering.
                Err(e) if e.code == i64::MIN => {
                    maker.set_fault(None);
                    return;
                }
                Err(e) => format!(
                    r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{},"message":{}}}}}"#,
                    e.code,
                    serde_json::to_string(&e.message).unwrap()
                ),
            }
        }
        _ => r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"params must be an array with one object"}}"#
            .to_string(),
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
}

/// Serves on a TCP listener until the process exits. Loopback only: the
/// owner API has no authentication.
pub fn serve_tcp(listener: std::net::TcpListener, maker: Arc<MockMaker>) {
    for stream in listener.incoming().flatten() {
        serve_connection(stream, &maker);
    }
}

/// Serves on a Unix-domain socket, the way a real maker does.
#[cfg(unix)]
pub fn serve_unix(listener: std::os::unix::net::UnixListener, maker: Arc<MockMaker>) {
    for stream in listener.incoming().flatten() {
        serve_connection(stream, &maker);
    }
}
