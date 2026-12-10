//! Server-free fixture for feature boundary tests; owns a scratch profile and refuses every native prompt.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer};
static NEXT: AtomicUsize = AtomicUsize::new(0);
struct NoPrompt;
impl Confirmer for NoPrompt {
    async fn confirm(&self, _: &ConfirmationRequest) -> Confirmation {
        panic!("unexpected prompt");
    }
}
pub(crate) struct Fixture {
    pub core: crate::Core,
    pub root: PathBuf,
}
impl Fixture {
    pub async fn new() -> Self {
        Self::with_confirmer(NoPrompt).await
    }
    /// The fixture with `confirmer` answering native prompts (a test that expects one).
    pub async fn with_confirmer(confirmer: impl Confirmer + 'static) -> Self {
        Self::build(confirmer, None, None).await
    }
    /// The fixture whose chats lease ports from `first..=last` only. Tests that start real servers while other core
    /// tests run in the same process take a range of their own: every fixture has its own lease table, so from the
    /// default range two tests are handed the same port before either server has bound it.
    pub async fn with_lease_range(first: u16, last: u16) -> Self {
        Self::build(NoPrompt, None, Some((first, last))).await
    }
    pub async fn with_selected_vibe() -> Self {
        Self::with_selected_vibe_at("external/vibe-env").await
    }
    /// The fixture whose selected Vibe installation is `runtime`, a folder name below the scratch root.
    pub async fn with_selected_vibe_at(runtime: &str) -> Self {
        Self::build(NoPrompt, Some(runtime), None).await
    }
    async fn build(
        confirmer: impl Confirmer + 'static,
        selected_vibe: Option<&str>,
        lease_range: Option<(u16, u16)>,
    ) -> Self {
        let root = std::env::temp_dir().join(format!(
            "vw-feature-core-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let home = root.join("app-data/vibe");
        let program = if let Some(runtime) = selected_vibe {
            let runtime = root.join(runtime);
            let bin = runtime.join(if cfg!(windows) { "Scripts" } else { "bin" });
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(runtime.join("pyvenv.cfg"), "").unwrap();
            std::fs::create_dir_all(runtime.join("Lib/site-packages/vibe")).unwrap();
            let python = if cfg!(windows) {
                "python.exe"
            } else {
                "python"
            };
            std::fs::write(bin.join(python), "fixture").unwrap();
            let program = bin.join(vw_supervisor::BINARY_NAME);
            std::fs::write(&program, "#!/bin/sh\n").unwrap();
            program
        } else {
            root.join("no-vibe-spawned")
        };
        std::fs::create_dir_all(&home).unwrap();
        let root = vw_platform::canonical_plain(&root).unwrap();
        let home = root.join("app-data/vibe");
        let mut config = crate::CoreConfig {
            start_vibe: false,
            agent_tools: Some(crate::AgentToolsConfig::new(
                root.join("no-tools-spawned"),
                root.join("app-data/tools"),
                None,
            )),
            instructions: crate::InstructionsConfig {
                cli_home: Some(root.join("cli")),
            },
            ..crate::CoreConfig::default()
        };
        if let Some((first, last)) = lease_range {
            config.procmon.leases.first = first;
            config.procmon.leases.last = last;
        }
        // Browser probes must never inherit the machine's installed add-ons.
        config.chrome_control.user_home = Some(root.join("browser-home"));
        let core = Box::pin(crate::Core::start(
            vw_supervisor::SupervisorConfig::new(program, home, root.clone()),
            Arc::new(vw_supervisor::NoSecret),
            confirmer,
            config,
        ))
        .await
        .unwrap();
        Self { core, root }
    }
    pub fn load(&self, id: &str, cwd: &Path, extra: &[PathBuf], active: bool) {
        std::fs::create_dir_all(cwd).unwrap();
        let _ = self.core.shared.store.load(serde_json::json!({"session":{"id":id,"cwd":cwd,"workspaceRoots":extra,"status":{"type":if active {"running"}else{"idle"}}},"entries":[],"turns":[]}),vw_session::LoadKind::New).unwrap();
    }
    pub async fn finish(self) {
        self.core.shutdown().await;
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

#[tokio::test]
async fn fixtures_with_their_own_lease_range_never_share_a_port() {
    let (a, b) = (
        Fixture::with_lease_range(28500, 28519).await,
        Fixture::with_lease_range(28520, 28539).await,
    );
    let lease = |f: &Fixture| {
        f.core
            .shared
            .procmon
            .leases()
            .lease("s", &|_| false)
            .unwrap()
    };
    let (ports_a, ports_b) = (lease(&a), lease(&b));
    assert!(
        ports_a.iter().all(|port| (28500..=28519).contains(port)),
        "{ports_a:?}"
    );
    assert!(
        ports_b.iter().all(|port| (28520..=28539).contains(port)),
        "{ports_b:?}"
    );
    a.finish().await;
    b.finish().await;
}
