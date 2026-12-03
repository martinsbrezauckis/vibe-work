//! Synthetic core replies for folder-hook tests that need a valid person-rule root.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};

fn require<T, E: std::fmt::Display>(result: Result<T, E>, operation: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("synthetic core {operation}: {error}"),
    }
}

pub struct TestCore {
    endpoint: PathBuf,
    stop: Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl TestCore {
    pub fn new(directory: &Path, root: &Path) -> Self {
        let listener = require(TcpListener::bind("127.0.0.1:0"), "bind");
        require(listener.set_nonblocking(true), "set nonblocking");
        let endpoint = directory.join("hook-endpoint.json");
        require(std::fs::write(
            &endpoint,
            json!({"endpoint": require(listener.local_addr(), "local address").to_string(), "credential": "synthetic-hook"}).to_string(),
        ), "write endpoint");
        let roots = vec![root.to_path_buf()];
        let (stop, receiver) = mpsc::channel();
        let thread = thread::spawn(move || {
            while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        require(
                            stream.set_nonblocking(false),
                            "set blocking accepted socket",
                        );
                        require(
                            stream.set_read_timeout(Some(Duration::from_secs(2))),
                            "set read timeout",
                        );
                        require(
                            stream.set_write_timeout(Some(Duration::from_secs(2))),
                            "set write timeout",
                        );
                        let mut line = String::new();
                        require(BufReader::new(&stream).read_line(&mut line), "read request");
                        let request: Value = require(serde_json::from_str(&line), "parse request");
                        let response = match request["tool"].as_str() {
                            Some("rule_roots") => json!({"ok": {"roots": roots}}),
                            Some("copy_check") => {
                                json!({"ok": {"decision": "deny", "reason": "Not run: vault or app state is protected."}})
                            }
                            Some("guard_refused") => json!({"ok": {}}),
                            Some(other) => panic!("unexpected core request: {other}"),
                            None => panic!("synthetic core request has no tool"),
                        };
                        require(writeln!(stream, "{response}"), "write response");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        });
        Self {
            endpoint,
            stop,
            thread: Some(thread),
        }
    }

    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }
}

impl Drop for TestCore {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            if !thread::panicking() {
                assert!(result.is_ok(), "synthetic core thread panicked");
            }
        }
    }
}
