//! Live native input and page evaluation for the Tauri engine. Depends on the mount registry and visibility lock;
//! `PreviewEngine` calls these bounded operations. The OS adapter validates the active window again on the UI thread.

use super::{DRAIN_WAIT, TauriEngine};
use std::sync::{Arc, Mutex, PoisonError};
use vw_preview::{EngineError, MountId, NativeClickGuard, NativeClickPoint};

impl TauriEngine {
    pub(super) fn remember_initializer(&self, spec: &vw_preview::MountSpec) -> String {
        let trusted = spec
            .console_script
            .replace("const TRUSTED = false;", "const TRUSTED = true;");
        self.initializers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(spec.id.label.clone(), trusted.clone());
        trusted
    }
    pub(super) fn isolated_script(&self, id: &MountId, script: &str) -> String {
        let init = self
            .initializers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id.label)
            .cloned()
            .unwrap_or_default();
        format!("{init}\n{script}")
    }
    pub(super) async fn native_click_inner(
        &self,
        id: MountId,
        point: NativeClickPoint,
        guard: NativeClickGuard,
    ) -> Result<(), EngineError> {
        let _visibility = self.visibility.lock().await;
        let shown = self
            .shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id.label)
            .is_some_and(|shown| shown.visible);
        // A pane that is not shown (window hidden, minimized, in the tray) still admits the inputs the person allowed
        // hidden input for; the OS adapter then checks its own window and gives its own answer for the rest.
        if !shown && !vw_platform::native_click::hidden_input_allowed() {
            require_shown(false)?;
        }
        let webview = self.webview(&id)?;
        let known = self
            .persons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id.label)
            .cloned();
        let person = if let Some(person) = known {
            person
        } else {
            self.watch_person(&webview, &id.label).await?
        };
        let keyboard = guard
            .validation
            .as_ref()
            .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
            .filter(|request| request["keyboard"]["text"].is_string());
        let fence = if let Some(request) = &keyboard {
            Some(
                crate::keyboard_fence::Fence::install(
                    &webview,
                    request["receipt"]
                        .as_str()
                        .ok_or(EngineError::NotMounted)?
                        .to_owned(),
                )
                .await?,
            )
        } else {
            None
        };
        let sent = guard.sent.clone();
        let person_interval = guard.person.clone();
        let result = crate::native_click::native_click(
            &webview,
            (point.x, point.y),
            (point.viewport_width, point.viewport_height),
            guard,
            person,
        )
        .await;
        if let Some(fence) = fence
            && (result.is_ok() || !sent.load(std::sync::atomic::Ordering::Acquire))
        {
            fence
                .finish(
                    keyboard
                        .as_ref()
                        .and_then(|r| r["page"].as_str())
                        .ok_or(EngineError::NotMounted)?,
                    sent.load(std::sync::atomic::Ordering::Acquire),
                    &person_interval,
                )
                .await?;
        }
        result
    }

    /// Native frame registries, trusted initialization and pointer watches before the first navigation.
    pub(super) async fn native_watches(
        &self,
        webview: &tauri::Webview<tauri::Wry>,
        label: &str,
    ) -> Result<(), EngineError> {
        crate::agent_frames::install(webview).await?;
        self.install_dialogs(webview, label).await?;
        let requests = crate::request_log::install(webview, label, self.hooks()?).await;
        self.request_logs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(label.into(), requests);
        #[cfg(target_os = "linux")]
        crate::linux_agent::install_point_guard(webview).await?;
        #[cfg(target_os = "macos")]
        {
            let source = self
                .initializers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(label)
                .cloned()
                .ok_or(EngineError::NotMounted)?;
            crate::mac_agent::install_initializer(
                webview,
                format!("{}\n{source}", vw_preview::POINT_GUARD),
            )
            .await?;
        }
        #[cfg(windows)]
        {
            let label = label.to_owned();
            let act_view = webview.clone();
            crate::platform::with_native(
                webview,
                "watching file pickers and full screen",
                std::time::Duration::from_secs(5),
                move |native, reply| {
                    if let Err(error) = crate::frames_win::watch_act(&native, label, act_view) {
                        tracing::warn!("file pickers and full screen are not watched: {error}");
                        // A view without its native refusal watches cannot admit agent input.
                        crate::frames_win::forget(&native);
                    }
                    let _ = reply.send(Ok(()));
                },
            )
            .await?;
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let label = label.to_owned();
            crate::platform::with_native(
                webview,
                "watching file pickers",
                std::time::Duration::from_secs(5),
                move |native, reply| {
                    #[cfg(target_os = "linux")]
                    crate::act_window::install(&native.inner(), label);
                    #[cfg(target_os = "macos")]
                    crate::act_window::install(native.inner() as usize, label);
                    let _ = reply.send(Ok(()));
                },
            )
            .await?;
        }
        let watched = self.watch_person(webview, label).await;
        // Windows: a pointer hook the system refuses must not keep the page from opening. The next checked
        // click tries again and is refused while the watch stays unavailable.
        #[cfg(windows)]
        if let Err(error) = &watched {
            tracing::warn!("the person's pointer is not watched: {error}");
            return Ok(());
        }
        watched.map(drop)
    }

    /// Watches the person's own pointer on this mount's native view from now on (mount, or a first click).
    pub(super) async fn watch_person(
        &self,
        webview: &tauri::Webview<tauri::Wry>,
        label: &str,
    ) -> Result<Arc<vw_preview::PersonPointer>, EngineError> {
        let person = crate::person_watch::install(webview, label).await?;
        self.persons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(label.to_owned(), person.clone());
        Ok(person)
    }

    /// Native evaluation with a JSON answer (no IPC): the console drain and trusted viewer operations. A page that
    /// navigates away before answering drops the callback: answered as an empty JSON string value.
    pub(super) async fn evaluate_inner(
        &self,
        id: &MountId,
        script: String,
    ) -> Result<String, EngineError> {
        // A cancelled Linux snapshot must finish restoring native zoom before the capture's page cleanup runs.
        #[cfg(target_os = "linux")]
        let _visibility = self.visibility.lock().await;
        let webview = self.webview(id)?;
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        let tx = Mutex::new(Some(tx));
        webview
            .eval_with_callback(script, move |json| {
                if let Some(tx) = tx.lock().unwrap_or_else(PoisonError::into_inner).take() {
                    let _ = tx.send(json);
                }
            })
            .map_err(|e| EngineError::Platform(e.to_string()))?;
        match tokio::time::timeout(DRAIN_WAIT, rx).await {
            Ok(Ok(json)) => Ok(json),
            Ok(Err(_)) => Ok("\"\"".to_owned()),
            Err(_) => Err(EngineError::Timeout("evaluating a page script".to_owned())),
        }
    }
}

/// A native input needs the pane to be shown. A pane that is not shown (window hidden to the tray, minimized, never
/// placed) is the same "not in front" outcome the OS adapters give, so the agent gets the one refusal on every OS.
fn require_shown(shown: bool) -> Result<(), EngineError> {
    if shown {
        Ok(())
    } else {
        Err(EngineError::FocusRequired)
    }
}

#[cfg(test)]
mod tests {
    // PREDICT (before the fix): a pane whose window is hidden in the tray is not "shown", so `require_shown` returned
    // EngineError::Platform with its own text instead of FocusRequired, the error every OS adapter's not-in-front
    // outcome maps to. The agent's hover and type then got a second wording on Linux, Windows and macOS alike.
    use super::{EngineError, require_shown};

    #[test]
    fn a_pane_that_is_not_shown_gives_the_one_not_in_front_refusal() {
        assert!(matches!(
            require_shown(false),
            Err(EngineError::FocusRequired)
        ));
        assert!(require_shown(true).is_ok());
    }
}
