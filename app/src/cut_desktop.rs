//! Main-window Cut actions. The native document capability is separate from the
//! renderer's ordinary viewer-placement identifier. Only a native answer consents.

use tauri::{State, WebviewWindow};
use vw_core_api::{CutConnectorAction, CutConnectorReply, CutInstallAction, CutInstallReply};
use vw_host::HostHandle;

const WINDOW_REQUIRED: &str = "Use the ShellX Cut buttons in the Vibe Work window.";

#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) fn publish_document(webview: &tauri::Webview, host: &HostHandle) {
    if let Some(token) = host.mint_cut_document() {
        // On WebView2, navigation-time ExecuteScript is delivered to the new top-level document.
        // The token is lowercase hex and cannot introduce script syntax.
        if let Err(error) = webview.eval(format!("window.__VW_CUT_DOCUMENT = '{token}';")) {
            tracing::warn!(%error, "Could not publish the ShellX Cut document capability");
        }
    }
}

/// Reads or changes the installer offer for the trusted main document.
///
/// # Errors
/// The caller is outside the current main document, the offer expired, or Windows refused setup.
#[tauri::command]
pub async fn desktop_shellx_cut(
    window: WebviewWindow,
    host: State<'_, HostHandle>,
    doc: Option<String>,
    action: CutInstallAction,
    offer: Option<String>,
) -> Result<CutInstallReply, String> {
    if window.label() != crate::MAIN_WINDOW {
        return Err(WINDOW_REQUIRED.to_owned());
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let is_read = matches!(action, CutInstallAction::State);
        let document = checked_document(&host, doc.as_deref(), is_read)?;
        let parent = window.hwnd().map_err(|error| error.to_string())?.0 as isize;
        let started = host.get().await;
        let core = started
            .core()
            .ok_or_else(|| "Tools is still opening. This request made no changes to your installation. Wait for Tools to open, then try again.".to_owned())?;
        let current = || is_current(&host, doc.as_deref(), document);
        if matches!(action, CutInstallAction::Download)
            && !confirm(
                &window,
                core,
                current,
                "Download the ShellX Cut installer?\n\nVibe Work downloads it from theshellx.com and checks its signature before anything starts.",
                "Download",
            )
            .await?
        {
            return Ok(CutInstallReply::Available);
        }
        core.shellx_cut_installer(document, parent, current, action, offer.as_deref())
            .await
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = (host, doc, action, offer);
        Ok(CutInstallReply::Unavailable)
    }
}

/// Reads or changes the separately verified Cut connection from the trusted main document.
///
/// # Errors
/// The caller is outside the current main document or the native prompt cannot authorize it.
#[tauri::command]
pub async fn desktop_shellx_cut_connector(
    window: WebviewWindow,
    host: State<'_, HostHandle>,
    doc: Option<String>,
    action: CutConnectorAction,
) -> Result<CutConnectorReply, String> {
    if window.label() != crate::MAIN_WINDOW {
        return Err(WINDOW_REQUIRED.to_owned());
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let document = checked_document(
            &host,
            doc.as_deref(),
            matches!(action, CutConnectorAction::State),
        )?;
        let started = host.get().await;
        let Some(core) = started.core() else {
            return Ok(CutConnectorReply::Unavailable);
        };
        let current = || is_current(&host, doc.as_deref(), document);
        if matches!(action, CutConnectorAction::Add)
            && !confirm(
                &window,
                core,
                current,
                "Connect ShellX Cut?\n\nVibe Work starts ShellX Cut on this computer and gives the agent its tools.",
                vw_vocabulary::texts::CONNECTOR_CONNECT,
            )
            .await?
        {
            return Ok(CutConnectorReply::Declined);
        }
        Ok(core.shellx_cut_connector(current, action).await)
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = (host, doc, action);
        Ok(CutConnectorReply::Unavailable)
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn checked_document(host: &HostHandle, doc: Option<&str>, is_read: bool) -> Result<u64, String> {
    if is_read {
        return Ok(host.window_generation());
    }
    doc.and_then(|token| host.cut_document_generation(token))
        .ok_or_else(|| WINDOW_REQUIRED.to_owned())
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn is_current(host: &HostHandle, doc: Option<&str>, generation: u64) -> bool {
    doc.and_then(|token| host.cut_document_generation(token)) == Some(generation)
}

#[cfg(all(windows, target_arch = "x86_64"))]
async fn confirm(
    window: &WebviewWindow,
    core: &vw_core_api::Core,
    current: impl Fn() -> bool,
    text: &str,
    label: &str,
) -> Result<bool, String> {
    use tauri::Manager;
    if !core.admits_shellx_cut_window(current()) {
        return Err(WINDOW_REQUIRED.to_owned());
    }
    let labels = [label.to_owned(), "Cancel".to_owned()];
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        crate::dialogs::ask_person(window.app_handle(), text.to_owned(), &labels),
    )
    .await;
    if !core.admits_shellx_cut_window(current()) {
        return Err(WINDOW_REQUIRED.to_owned());
    }
    Ok(matches!(answer, Ok(Some(ref selected)) if selected == label))
}
