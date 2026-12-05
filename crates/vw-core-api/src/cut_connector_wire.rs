//! The guarded Vibe adapter's scoped loopback attachment to an already-running Cut MCP process.
//! No operation in this protocol can verify, start, install or reconfigure an executable.

use super::{CutConnector, running};
use crate::cut_connector::wire_message::{Message, Operation};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
};
use vw_rpc::{BoundedLine, encode_frame, read_bounded_line};

const MAX_REQUEST: usize = 64 * 1024;
pub(super) const MAX_REPLY: usize = 2 * 1024 * 1024;
const LOST: &str = "The verified ShellX Cut connection is no longer available.";

pub(super) async fn listen(connector: Weak<CutConnector>, listener: TcpListener, token: String) {
    let token: Arc<str> = token.into();
    let slots = Arc::new(Semaphore::new(16));
    while let Ok((socket, _)) = listener.accept().await {
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let connector = connector.clone();
        let token = token.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = tokio::time::timeout(Duration::from_secs(12), serve(connector, socket, &token))
                .await;
        });
    }
}

async fn serve(connector: Weak<CutConnector>, mut socket: TcpStream, token: &str) -> Option<()> {
    let mut reader = BufReader::new(&mut socket);
    let BoundedLine::Line(line) = read_bounded_line(&mut reader, MAX_REQUEST).await.ok()? else {
        return None;
    };
    let request: Message = serde_json::from_slice(&line).ok()?;
    if !matches_token(token, &request.token)
        || !(1..=128).contains(&request.session.len())
        || request.attachment.len() != 32
        || !request
            .attachment
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let owner = connector.upgrade()?;
    let reply = match attached(&owner, request).await {
        Ok(result) => json!({"result": result}),
        Err(reason) => json!({"error": reason}),
    };
    let mut data = encode_frame(&reply).ok()?;
    if data.len() > MAX_REPLY {
        data = encode_frame(&json!({"error": "The ShellX Cut reply was too large."})).ok()?;
    }
    socket.write_all(&data).await.ok()
}

async fn attached(owner: &CutConnector, request: Message) -> Result<Value, &'static str> {
    let (connection, method, params) = {
        let mut slot = owner.slot.lock().await;
        let absent = || {
            if matches!(request.request, Operation::Attach {} | Operation::Detach {}) {
                Ok(Value::Null)
            } else {
                Err(LOST)
            }
        };
        let Some(process) = slot.live.as_mut() else {
            return absent();
        };
        if !running(process) {
            return absent();
        }
        let current = process.attached.get(&request.session) == Some(&request.attachment);
        if matches!(request.request, Operation::Detach {}) {
            if current {
                process.attached.remove(&request.session);
            }
            return Ok(Value::Null);
        }
        if matches!(request.request, Operation::Attach {}) {
            if process.attached.len() >= 512 && !process.attached.contains_key(&request.session) {
                return Err("Too many chats are attached to ShellX Cut.");
            }
            process.attached.insert(request.session, request.attachment);
            return Ok(json!(process.generation));
        }
        if !current {
            return Err(LOST);
        }
        let (generation, method, params) = match request.request {
            Operation::Attach {} | Operation::Detach {} => return Err(LOST),
            Operation::List { generation, cursor } => (
                generation,
                "tools/list",
                cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor})),
            ),
            Operation::Call {
                generation,
                name,
                arguments,
            } => (
                generation,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            ),
        };
        if process.generation != generation {
            return Err(LOST);
        }
        (process.connection.clone(), method, params)
    };
    connection
        .request(method, params)
        .await
        .map_err(|_| "ShellX Cut could not answer this request.")
}

fn matches_token(expected: &str, candidate: &str) -> bool {
    let different = expected
        .bytes()
        .zip(candidate.bytes())
        .fold(0, |diff, (a, b)| diff | (a ^ b));
    expected.len() == candidate.len() && different == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_wire_compares_the_entire_token() {
        assert!(matches_token("sample", "sample"));
        assert!(!matches_token("sample", "samplE"));
        assert!(!matches_token("sample", "sample-extra"));
    }
}
