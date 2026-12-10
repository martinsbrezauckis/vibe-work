//! Predecessor Stop completes only through the original owner's attached channel.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn out_of_order_lineage_and_reopen_keep_original_owners() {
    let f = Fixture::new().await;
    let work = f.root.join("chain");
    for id in ["first", "second", "third"] {
        load(&f, id, &work, &[]);
    }
    let mut old = child();
    let mut fresh = child();
    let old_id = vw_procmon::identity(old.id().unwrap()).unwrap();
    let fresh_id = vw_procmon::identity(fresh.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, old_id).await;
    // B->C bookkeeping finishes before delayed A->B bookkeeping; B later starts another process.
    crate::handoff::move_running(&f.core.shared, "second", "third").await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    track(&f, "second", "fresh", fresh_id).await;
    assert!(
        f.core
            .shared
            .procmon
            .registry()
            .for_session("first")
            .iter()
            .any(|p| p.process == old_id)
    );
    assert!(
        f.core
            .shared
            .procmon
            .registry()
            .for_session("second")
            .iter()
            .any(|p| p.process == fresh_id)
    );
    let in_second = listed(f.core.session_panel("second").await.unwrap());
    assert!(
        in_second
            .iter()
            .any(|p| p.pid == Some(fresh_id.pid) && p.kind == "vibe")
    );
    let in_third = listed(f.core.session_panel("third").await.unwrap());
    for identity in [old_id, fresh_id] {
        assert!(
            in_third
                .iter()
                .any(|p| p.pid == Some(identity.pid) && p.kind == "vibeEarlier")
        );
    }
    old.kill().await.unwrap();
    fresh.kill().await.unwrap();
    old.wait().await.unwrap();
    fresh.wait().await.unwrap();
    f.finish().await;
}

async fn attached_confirmation(status: &'static str) {
    let f = Fixture::with_confirmer(Answer {
        approved: true,
        prompts: Arc::new(Mutex::new(Vec::new())),
    })
    .await;
    let work = f.root.join("earlier-confirmation");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    let (client, server) = tokio::io::duplex(16_384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    f.core.shared.channels.bind_test_peer("first", conn, (0, 1));
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        // The monitor tick may read output on an open channel; only Stop is under test.
        let request = loop {
            let line = tokio::time::timeout(Duration::from_secs(4), lines.next_line()).await;
            let Ok(Ok(Some(line))) = line else {
                return None;
            };
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            if request["method"] == "session/backgroundProcess/stop" {
                break request;
            }
            let skipped = json!({"jsonrpc":"2.0", "id":request["id"], "error":{"code":-32000,"message":"not under test"}});
            write
                .write_all(format!("{skipped}\n").as_bytes())
                .await
                .unwrap();
        };
        if status == "timeout" {
            tokio::time::sleep(Duration::from_secs(3)).await;
            return Some(request);
        }
        let reply = if status == "error" {
            json!({"jsonrpc":"2.0", "id":request["id"], "error":{"code":-32000,"message":"fixture"}})
        } else {
            json!({"jsonrpc":"2.0", "id":request["id"], "result":{"processId":VIBE_ID, "status":status}})
        };
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        Some(request)
    });
    let items = listed(f.core.session_panel("second").await.unwrap());
    let item = items.iter().find(|p| p.pid == Some(identity.pid)).unwrap();
    let result = f
        .core
        .processes(crate::Origin::Ui, stop_request("second", &item.id))
        .await;
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap()
        .unwrap();
    let request = peer.await.unwrap();
    f.finish().await;
    assert!(!vw_procmon::is_alive(identity));
    let request = request.expect("the original owner's attached channel must receive Stop");
    assert_eq!(request["method"], "session/backgroundProcess/stop");
    assert_eq!(
        request["params"],
        json!({"sessionId":"first", "processId":VIBE_ID})
    );
    if status == "stopped" {
        assert!(result.is_ok());
    } else {
        assert_eq!(
            result.unwrap_err().message,
            "The process has stopped, but Vibe could not confirm its own record."
        );
    }
}

#[tokio::test]
async fn earlier_stop_confirms_the_attached_original_owner_record() {
    attached_confirmation("stopped").await;
}

#[tokio::test]
async fn earlier_stop_reports_a_nonterminal_original_owner_record() {
    attached_confirmation("running").await;
}

#[tokio::test]
async fn earlier_stop_reports_an_error_from_the_original_owner() {
    attached_confirmation("error").await;
}

#[tokio::test]
async fn earlier_stop_reports_a_timed_out_original_owner() {
    attached_confirmation("timeout").await;
}

#[tokio::test]
async fn deleted_unattached_original_is_not_reopened_and_its_stop_is_confirmed() {
    let f = Fixture::with_confirmer(Answer {
        approved: true,
        prompts: Arc::new(Mutex::new(Vec::new())),
    })
    .await;
    let work = f.root.join("deleted-unattached");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    // A second chat is active beside the stopped one, with its own live process.
    load(&f, "beside", &f.root.join("beside"), &["beside-1"]);
    let mut process = child();
    let mut kept = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    let kept_identity = vw_procmon::identity(kept.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    track(&f, "beside", "beside-1", kept_identity).await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    crate::session_end::deleted(&f.core.shared, "first").await;
    assert!(!f.core.shared.channels.has_channel("first"));
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    let items = listed(f.core.session_panel("second").await.unwrap());
    let item = items.iter().find(|p| p.pid == Some(identity.pid)).unwrap();
    let result = f
        .core
        .processes(crate::Origin::Ui, stop_request("second", &item.id))
        .await;
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap()
        .unwrap();
    let calls = fake.calls.lock().unwrap().clone();
    let still_detached = !f.core.shared.channels.has_channel("first");
    let beside_kept = vw_procmon::is_alive(kept_identity);
    kept.kill().await.unwrap();
    kept.wait().await.unwrap();
    f.finish().await;
    assert!(
        calls.is_empty(),
        "a deleted original must not be reopened or sent Stop: {calls:?}"
    );
    assert!(still_detached);
    assert!(!vw_procmon::is_alive(identity));
    assert!(
        beside_kept,
        "the second chat's own process must keep running"
    );
    // The monitor proved the exact process ended, so the result is the same success an open chat's Stop gives.
    assert!(matches!(
        result.unwrap(),
        ProcessesResult::StoppedSession { ref id } if *id == item.id
    ));
}
