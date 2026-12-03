//! A request that was sent and whose answer is lost may have been carried out by the core, so the failure the
//! agent reads starts with "Outcome unknown:" for every tool it can call, never with "Not run". A failure before
//! anything was sent (the core cannot be reached) stays a plain reason that the reply layer labels "Not run".
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::time::Duration;
use vw_agent_tools::wire::{self, tools};

/// Accepts `count` connections, reads each request line and closes without an answer.
fn silent_core(count: usize) -> (String, std::thread::JoinHandle<()>) {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        panic!("cannot listen on loopback");
    };
    let Ok(address) = listener.local_addr() else {
        panic!("no local address");
    };
    let server = std::thread::spawn(move || {
        for _ in 0..count {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
        }
    });
    (address.to_string(), server)
}

#[test]
fn a_lost_answer_says_the_outcome_is_unknown_for_every_tool_the_agent_can_call() {
    let names: Vec<&str> = tools::SESSION_TOOLS
        .iter()
        .chain(tools::CHROME_TOOLS.iter())
        .copied()
        .collect();
    let (address, server) = silent_core(names.len());
    let mut failures = Vec::new();
    for tool in names {
        match wire::call(
            &address,
            "credential",
            tool,
            json!({}),
            Duration::from_secs(5),
        ) {
            Err(reason) if reason.starts_with(wire::UNKNOWN_OUTCOME) => {}
            other => failures.push(format!("{tool}: {other:?}")),
        }
    }
    let _ = server.join();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_core_that_cannot_be_reached_stays_a_plain_reason_because_nothing_was_sent() {
    let (address, server) = silent_core(0);
    let _ = server.join();
    let Err(reason) = wire::call(
        &address,
        "credential",
        tools::BROWSER_ACT,
        json!({}),
        None::<Duration>,
    ) else {
        panic!("no core listens, so the call cannot succeed");
    };
    assert!(!reason.starts_with(wire::UNKNOWN_OUTCOME), "{reason}");
    assert!(reason.contains("not reachable"), "{reason}");
}
