//! A late project refusal during interrupted-send recovery must explain how to recover its failed model hold.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use serde_json::json;
use vw_supervisor::{ApiKey, ModelRequestHold, ModelRequests, SecretError, SecretProvider};

use super::test_server::Rig;
use crate::Origin;

#[derive(Default)]
struct Fence {
    created: AtomicUsize,
    abandoned: AtomicUsize,
    released: AtomicUsize,
}
struct Hold {
    fence: Arc<Fence>,
    inner: Box<dyn ModelRequestHold>,
    released: bool,
}
impl ModelRequestHold for Hold {
    fn release(&mut self) -> Result<(), SecretError> {
        self.inner.release()?;
        self.released = true;
        self.fence.released.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
impl Drop for Hold {
    fn drop(&mut self) {
        if !self.released {
            self.fence.abandoned.fetch_add(1, Ordering::SeqCst);
        }
    }
}
struct Requests {
    fence: Arc<Fence>,
    inner: Arc<dyn ModelRequests>,
}
impl ModelRequests for Requests {
    fn hold(
        &self,
        session: &str,
        turn: &str,
        inputs: &[String],
        timeout: Duration,
    ) -> Result<Box<dyn ModelRequestHold>, SecretError> {
        let inner = self.inner.hold(session, turn, inputs, timeout)?;
        self.fence.created.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Hold {
            fence: self.fence.clone(),
            inner,
            released: false,
        }))
    }
    fn new_turn(&self, session: &str, turn: &str, input: Option<&str>) {
        self.inner.new_turn(session, turn, input);
    }
    fn user_input(&self, session: &str, turn: &str, input: &str) {
        self.inner.user_input(session, turn, input);
    }
    fn stop(&self, session: &str) {
        self.inner.stop(session);
    }
    fn shutdown(&self) {
        self.inner.shutdown();
    }
}
struct Secrets {
    provider: vw_keyproxy::ProxySecretProvider,
    requests: Arc<Requests>,
}
impl SecretProvider for Secrets {
    fn model_requests(&self) -> Option<Arc<dyn ModelRequests>> {
        Some(self.requests.clone())
    }
    fn mistral_api_key(&self) -> Result<Option<ApiKey>, SecretError> {
        self.provider.mistral_api_key()
    }
    fn mcp_forward_token(&self) -> Option<ApiKey> {
        self.provider.mcp_forward_token()
    }
}

#[tokio::test]
async fn a_late_refusal_with_an_interrupted_hold_explains_reopening_and_allows_a_retry() {
    exercise(false).await;
}

#[tokio::test]
async fn a_late_plugin_refusal_keeps_its_details_and_explains_reopening() {
    exercise(true).await;
}

async fn exercise(plugin: bool) {
    let fence = Arc::new(Fence::default());
    let provider =
        vw_keyproxy::ProxySecretProvider::new(Arc::new(vw_keyproxy::TokenSlot::default()));
    let Some(inner) = provider.model_requests() else {
        panic!("the proxy provider did not supply its model admission controller");
    };
    let requests = Arc::new(Requests {
        fence: fence.clone(),
        inner,
    });
    let secrets = Arc::new(Secrets { provider, requests });
    let name = if plugin {
        "late-held-plugin"
    } else {
        "late-held-project"
    };
    let rig = Rig::with_secrets(name, secrets).await;
    rig.interrupted_turn();
    rig.hold_next_lease_read();
    let params = json!({"sessionId":"chat","message":[{"type":"text","text":"Continue"}]});
    let core = rig.core.clone();
    let message = params.clone();
    let call =
        tokio::spawn(async move { core.forward(Origin::Ui, "turn/start", message, None).await });
    rig.reached("lease-held").await;
    rig.hold_next_open();
    rig.release_lease();
    let channel = rig.reached("open-held").await;
    assert_eq!(fence.created.load(Ordering::SeqCst), 1);
    if plugin {
        rig.write_plugin_config();
    } else {
        rig.write_config("[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n");
    }
    rig.release();
    let Ok(Err(error)) = call.await else {
        panic!("the interrupted chat resumed despite the command server, or the task failed");
    };
    let guidance = vw_vocabulary::texts::PROJECT_COMMAND_SERVER_RECOVERY_BLOCKED;
    if plugin {
        assert_eq!(
            error.server_code.as_deref(),
            Some("projectPluginCommandServerBlocked")
        );
        assert!(error.message.starts_with(guidance));
        assert!(
            error
                .message
                .contains(vw_vocabulary::texts::PROJECT_PLUGIN_COMMAND_SERVER_BLOCKED)
        );
        assert!(error.message.contains("Plugin: \"probe\"."));
        assert!(error.message.contains("File: "));
    } else {
        assert_eq!(
            error.server_code.as_deref(),
            Some("projectCommandServerBlocked")
        );
        assert_eq!(error.message, guidance);
    }
    assert_eq!(rig.sent("session/resume"), 0);
    assert_eq!(rig.sent("turn/start"), 0);
    rig.closed(&channel).await;
    assert_eq!(fence.abandoned.load(Ordering::SeqCst), 1);
    assert_eq!(fence.released.load(Ordering::SeqCst), 0);
    assert!(!rig.core.shared.channels.is_restoring("chat"));
    if plugin {
        rig.remove_plugin_config();
    } else {
        rig.remove_config();
    }
    rig.core
        .forward(Origin::Ui, "turn/start", params, None)
        .await
        .unwrap_or_else(|error| panic!("reopening failed: {error:?}"));
    assert_eq!(rig.sent("session/resume"), 1);
    assert_eq!(rig.sent("turn/start"), 1);
    assert_eq!(fence.released.load(Ordering::SeqCst), 1);
    rig.finish().await;
}
