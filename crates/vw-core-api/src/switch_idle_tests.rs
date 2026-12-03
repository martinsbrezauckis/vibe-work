//! Background switch application regressions; mock RPCs exercise publication, send locks and idle/running state.
use super::*;

#[tokio::test]
async fn background_reload_drains_before_restart_writer() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let core = start_with_keys("switch-reload-restart-order", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "quiet", 1, false, true, &calls, ok);
    core.shared.channels.bump_switch_generation();
    let (entered, reached) = tokio::sync::oneshot::channel();
    let (resume, continued) = tokio::sync::oneshot::channel();
    crate::switch_apply::barrier::install(
        &core.shared,
        crate::switch_apply::barrier::Hook {
            entered,
            resume: continued,
        },
    );
    let shared = core.shared.clone();
    let reload = tokio::spawn(async move {
        crate::switch_apply::after_turn(shared, "quiet".to_owned()).await;
    });
    tokio::time::timeout(Duration::from_secs(2), reached)
        .await
        .expect("reload answered")
        .expect("reload reached the mark barrier");
    assert_eq!(count(&calls, Some("quiet"), "config/reload"), 1);
    let writer = core.shared.supervisor.hold_restart();
    tokio::pin!(writer);
    assert!(
        matches!(
            writer
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        ),
        "restart writer must wait for the background reload's admitted store effect"
    );
    resume.send(()).unwrap();
    reload.await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), writer)
        .await
        .expect("writer drains after reload");
    core.shutdown().await;
}

#[tokio::test]
async fn published_reload_drains_before_restart_writer() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let core = start_with_keys("switch-published-restart-order", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "quiet", 1, false, true, &calls, ok);
    core.shared.channels.bump_switch_generation();
    let (entered, reached) = tokio::sync::oneshot::channel();
    let (resume, continued) = tokio::sync::oneshot::channel();
    crate::switch_apply::barrier::install(
        &core.shared,
        crate::switch_apply::barrier::Hook {
            entered,
            resume: continued,
        },
    );
    crate::switch_apply::published(&core.shared);
    tokio::time::timeout(Duration::from_secs(2), reached)
        .await
        .expect("reload answered")
        .expect("reload reached the mark barrier");
    assert_eq!(count(&calls, Some("quiet"), "config/reload"), 1);
    let writer = core.shared.supervisor.hold_restart();
    tokio::pin!(writer);
    assert!(matches!(
        writer
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while core.shared.channels.switch_stale("quiet") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("published reload marked the chat before the writer");
    tokio::time::timeout(Duration::from_secs(1), writer)
        .await
        .expect("writer drains after published reload");
    core.shutdown().await;
}

async fn applied(core: &Core, ids: &[&str]) {
    until(|| ids.iter().all(|id| !core.shared.channels.switch_stale(id))).await;
}

#[tokio::test]
async fn idle_off_and_on_publish_before_send_lock_then_reload_each_chat_once() {
    let core = start_with_keys("loopapply-publish", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "one", 1, false, false, &calls, ok);
    chat(&core, "two", 2, false, true, &calls, ok);
    for enabled in [false, true] {
        let one = core.shared.plugin_refresh.lock("one").await;
        let two = core.shared.plugin_refresh.lock("two").await;
        Box::pin(frozen(async {
            let before = count(&calls, None, "config/reload");
            // Both send locks remain held and virtual time cannot expire a blocked apply.
            switch(&core, enabled).await;
            assert_eq!(core.shared.developer_permissions.enabled(), enabled);
            assert_eq!(config_disabled(&core), !enabled);
            assert_eq!(count(&calls, None, "config/reload"), before);
            for id in ["one", "two"] {
                assert!(core.shared.channels.switch_stale(id));
            }
            drop(one);
            drop(two);
            applied(&core, &["one", "two"]).await;
            for id in ["one", "two"] {
                assert_eq!(
                    count(&calls, Some(id), "config/reload"),
                    if enabled { 2 } else { 1 }
                );
            }
            assert_eq!(count(&calls, None, "mcp_catalog/refresh"), 0);
        }))
        .await;
    }
    core.shutdown().await;
}

#[tokio::test]
async fn idle_apply_leaves_running_chat_until_its_turn_ends() {
    let core = start_with_keys("loopapply-busy", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "busy", 1, true, true, &calls, ok);
    chat(&core, "idle", 2, false, false, &calls, ok);
    switch(&core, false).await;
    applied(&core, &["idle"]).await;
    assert_eq!(count(&calls, Some("busy"), "config/reload"), 0);
    assert!(core.shared.channels.switch_stale("busy"));
    let _ = core.shared.store.load(json!({
        "session": {"id": "busy", "cwd": core.shared.default_cwd, "status": {"type": "idle"}},
        "entries": [], "turns": [{"id": "t1"}]
    }), vw_session::LoadKind::New).unwrap();
    crate::switch_apply::after_turn(core.shared.clone(), "busy".to_owned()).await;
    assert_eq!(count(&calls, Some("busy"), "config/reload"), 1);
    assert!(!core.shared.channels.switch_stale("busy"));
    core.shutdown().await;
}

#[tokio::test]
async fn failed_idle_reload_preserves_never_ran_chat_and_stale_generation() {
    let core = start_with_keys("loopapply-failure", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "new", 1, false, false, &calls, reload_fails);
    for (index, enabled) in [false, true].into_iter().enumerate() {
        switch(&core, enabled).await;
        until(|| count(&calls, Some("new"), "config/reload") > index).await;
        let held = core.shared.plugin_refresh.lock("new").await;
        assert!(core.shared.channels.has_channel("new"));
        assert!(core.shared.channels.switch_stale("new"));
        assert_eq!(count(&calls, Some("new"), "config/reload"), index + 1);
        assert_eq!(count(&calls, None, "mcp_catalog/refresh"), 0);
        drop(held);
    }
    core.shutdown().await;
}

#[tokio::test]
async fn a_blocked_chat_does_not_delay_another_and_all_share_one_budget() {
    let core = start_with_keys("loopapply-budget", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "blocked", 1, false, false, &calls, ok);
    chat(&core, "ready", 2, false, false, &calls, ok);
    let held = core.shared.plugin_refresh.lock("blocked").await;
    switch(&core, false).await;
    applied(&core, &["ready"]).await;
    tokio::time::pause();
    tokio::time::advance(core.shared.config.reopen_timeout + Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    drop(held);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(count(&calls, Some("blocked"), "config/reload"), 0);
    assert!(core.shared.channels.switch_stale("blocked"));
    let held = core.shared.plugin_refresh.lock("blocked").await;
    crate::switch_apply::before_work(&core.shared, "turn/start", &json!({"sessionId": "blocked"}))
        .await
        .unwrap();
    assert!(!core.shared.channels.switch_stale("blocked"));
    drop(held);
    core.shutdown().await;
}

#[tokio::test]
async fn empty_or_missing_command_config_needs_no_runtime_reload() {
    for (name, config) in [("missing", ""), ("empty", "mcp_servers = []\n")] {
        let core = start_with_keys(&format!("loopapply-{name}"), None, true, config).await;
        let calls: Calls = Arc::default();
        chat(&core, "new", 1, false, false, &calls, ok);
        switch(&core, false).await;
        assert!(!core.shared.developer_permissions.enabled());
        switch(&core, true).await;
        assert!(core.shared.developer_permissions.enabled());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(sent_by_switch(&calls), 0);
        core.shutdown().await;
    }
}

#[tokio::test]
async fn a_chat_that_starts_running_while_the_worker_waits_is_not_reloaded() {
    let core = start_with_keys("loopapply-late-busy", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "late", 1, false, true, &calls, ok);
    let held = core.shared.plugin_refresh.lock("late").await;
    switch(&core, false).await;
    let _ = core.shared.store.load(json!({
        "session": {"id": "late", "cwd": core.shared.default_cwd, "status": {"type": "running"}},
        "entries": [], "turns": [{"id": "t1"}]
    }), vw_session::LoadKind::New).unwrap();
    drop(held);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(count(&calls, Some("late"), "config/reload"), 0);
    assert!(core.shared.channels.switch_stale("late"));
    assert!(core.shared.channels.has_channel("late"));
    core.shutdown().await;
}

#[tokio::test]
async fn a_slow_reload_and_mutation_lock_wait_share_the_same_deadline() {
    let core = start_with_keys("loopapply-slow", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    for (number, id) in [(1, "one"), (2, "two")] {
        chat(&core, id, number, false, false, &calls, |method| {
            if method == "config/reload" {
                Answer::Slow(Duration::from_secs(120))
            } else {
                Answer::Ok
            }
        });
    }
    Box::pin(frozen(async {
        switch(&core, false).await;
        until(|| count(&calls, None, "config/reload") >= 1).await;
        assert_eq!(count(&calls, None, "config/reload"), 1);
        tokio::time::advance(core.shared.config.reopen_timeout + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        for id in ["one", "two"] {
            let held = core.shared.plugin_refresh.lock(id).await;
            assert!(core.shared.channels.switch_stale(id));
            assert!(core.shared.channels.has_channel(id));
            drop(held);
        }
        assert_eq!(
            count(&calls, None, "config/reload"),
            1,
            "one budget, not a fresh timeout per chat"
        );
        assert_eq!(count(&calls, None, "mcp_catalog/refresh"), 0);
    }))
    .await;
    core.shutdown().await;
}

#[tokio::test]
async fn failed_background_reload_keeps_saved_chats_and_their_background_processes() {
    let core = start_with_keys("loopapply-saved-failure", None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "saved", 1, false, true, &calls, reload_fails);
    chat(&core, "process", 2, false, true, &calls, reload_fails);
    let _ = core.shared.store.load(json!({
        "session": {"id": "process", "cwd": core.shared.default_cwd, "status": {"type": "idle"}},
        "entries": [], "turns": [{"id": "t1"}], "backgroundProcesses": [{"status": "running"}]
    }), vw_session::LoadKind::New).unwrap();
    switch(&core, false).await;
    until(|| count(&calls, None, "config/reload") >= 2).await;
    assert_eq!(count(&calls, None, "config/reload"), 2);
    for id in ["saved", "process"] {
        let held = core.shared.plugin_refresh.lock(id).await;
        assert!(core.shared.channels.switch_stale(id));
        assert!(core.shared.channels.has_channel(id));
        drop(held);
    }
    core.shutdown().await;
}

#[tokio::test]
async fn a_later_switch_waits_for_the_prior_apply_budget_then_publishes() {
    let core = start_with_keys("loopapply-next-switch", None, true, ENABLED_ROW).await;
    switch(&core, false).await;
    let calls: Calls = Arc::default();
    // Drive the real apply future ourselves. Background workers cannot race this controlled apply.
    let send = core.shared.plugin_refresh.lock("slow").await;
    chat(&core, "slow", 1, false, false, &calls, |method| {
        if method == "config/reload" {
            Answer::Slow(Duration::from_secs(120))
        } else {
            Answer::Ok
        }
    });
    Box::pin(frozen(async {
        let published = tokio::time::Instant::now();
        let budget = core.shared.config.reopen_timeout;
        let before_budget = budget
            .checked_sub(Duration::from_millis(10))
            .expect("apply budget must exceed the timer-resolution margin");
        switch(&core, true).await;
        let mut apply = Box::pin(crate::switch_apply::reload(
            &core.shared,
            "slow",
            Some(published + budget),
        ));
        assert_pending(apply.as_mut()).await;
        // Admission can wait for file inspection before sending; keep polling this manually driven future.
        tokio::select! {
            result = apply.as_mut() => panic!("apply ended before the reload was observed: {result}"),
            () = until(|| count(&calls, None, "config/reload") >= 1) => {}
        }
        assert_eq!(count(&calls, None, "config/reload"), 1);
        let mut ownership = Box::pin(core.shared.developer_permissions.mutation_lock());
        assert_pending(ownership.as_mut()).await;
        let mut off = Box::pin(switch(&core, false));
        assert_pending(off.as_mut()).await;
        assert!(core.shared.developer_permissions.enabled());
        assert!(!config_disabled(&core));
        tokio::time::advance(before_budget).await;
        // Poll apply itself: an expired transport cannot hide in an unpolled background task.
        assert_pending(apply.as_mut()).await;
        assert_pending(ownership.as_mut()).await;
        assert_pending(off.as_mut()).await;
        assert!(core.shared.developer_permissions.enabled());
        assert!(!config_disabled(&core));
        assert_eq!(tokio::time::Instant::now() - published, before_budget);
        drop(ownership);
        tokio::time::advance(Duration::from_millis(11)).await;
        assert!(!apply.await, "unanswered apply must exhaust its budget");
        off.await;
        assert_eq!(
            tokio::time::Instant::now() - published,
            budget + Duration::from_millis(1)
        );
        assert!(!core.shared.developer_permissions.enabled());
        assert!(config_disabled(&core));
    }))
    .await;
    drop(send);
    core.shutdown().await;
}
