//! Stdio bridge for a person-approved command MCP server. The core owns the real child and its vault value; this
//! process has only the authenticated pipe and passes JSON-RPC bytes between Vibe and the core.
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde_json::json;

use crate::hook::EndpointFile;
use crate::wire::{Answer, Request};

/// The private bridge request name. It is not an advertised MCP tool.
pub(crate) const TOOL: &str = "mcp_vault_bridge";

fn valid_id(id: &str) -> bool {
    id.strip_prefix("vibe-work-mcp-").is_some_and(|suffix| {
        suffix.len() == 16
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn handshake(stream: &mut TcpStream) -> Result<(), String> {
    let mut line = Vec::with_capacity(128);
    let mut byte = [0_u8; 1];
    while line.len() <= 4096 {
        match stream.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => break,
            Ok(1) => line.push(byte[0]),
            _ => return Err("the app's vault command bridge did not answer".into()),
        }
    }
    if line.len() > 4096 {
        return Err("the app's vault command bridge answered too much data".into());
    }
    match serde_json::from_slice::<Answer>(&line) {
        Ok(Answer::Ok(value)) if value == json!({"stream":true}) => Ok(()),
        Ok(Answer::Error(reason)) => Err(reason),
        _ => Err("the app's vault command bridge answered unexpectedly".into()),
    }
}

/// Connects a Vibe-launched bridge to the app-owned child, without returning a key on the wire.
pub(crate) fn run(id: &str, endpoint_file: &Path) -> Result<(), String> {
    if !valid_id(id) {
        return Err("the server binding id is invalid".into());
    }
    if endpoint_file.as_os_str().is_empty() {
        return Err("its private endpoint is unavailable".into());
    }
    let bytes = std::fs::read(endpoint_file)
        .map_err(|_| "its private endpoint is unavailable".to_owned())?;
    if bytes.len() > 4096 {
        return Err("its private endpoint is invalid".into());
    }
    let file: EndpointFile =
        serde_json::from_slice(&bytes).map_err(|_| "its private endpoint is invalid".to_owned())?;
    let address: SocketAddr = file
        .endpoint
        .parse()
        .map_err(|_| "its private endpoint is invalid".to_owned())?;
    if !address.ip().is_loopback() {
        return Err("its private endpoint is invalid".into());
    }
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(3))
        .map_err(|_| "the app core is unavailable".to_owned())?;
    let request = Request {
        credential: file.credential,
        tool: TOOL.into(),
        args: json!({"bindingId":id}),
    };
    let mut line =
        serde_json::to_vec(&request).map_err(|_| "the bridge request is invalid".to_owned())?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|_| "the app core is unavailable".to_owned())?;
    handshake(&mut stream)?;

    // The input pump ends when Vibe closes this server's stdin. The core owns the child and closes it when the
    // socket closes. There is no app-managed output buffering or value-bearing diagnostic here.
    let mut input_socket = stream
        .try_clone()
        .map_err(|_| "the bridge could not open its input".to_owned())?;
    let input = std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut input_socket);
        let _ = input_socket.shutdown(Shutdown::Write);
    });
    // Vibe keeps this server's stdio open while it waits for each JSON-RPC reply. A long-lived stdout lock may
    // buffer a short reply until EOF, so pass each socket chunk through immediately.
    let output = (|| -> std::io::Result<()> {
        let mut stdout = std::io::stdout().lock();
        let mut buffer = [0_u8; 8192];
        loop {
            let n = stream.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            stdout.write_all(&buffer[..n])?;
            stdout.flush()?;
        }
    })();
    drop(input);
    output.map_err(|_| "the bridge output ended".to_owned())
}
