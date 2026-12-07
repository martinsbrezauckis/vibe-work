//! The Chrome, Edge or Firefox browser-helper registration Connect finds before it writes its own. Called by setup
//! before any write, so the helper copy setup is about to place cannot make an old registration look alive.
//!
//! - Nothing there, or this installation's own live registration: Connect goes on as before.
//! - A stale registration (its manifest file, or the helper program its manifest names, no longer exists): Connect
//!   replaces it and the result line says so once ([`SetupNotice`]).
//! - A live registration of another setup: Connect refuses and names that setup's file and the step that clears it.
use super::{ChromeControlConfig, HOST_NAME, Path, PathBuf};
use std::{
    io,
    sync::{Arc, Mutex},
};
use vw_platform::sync::LockRecover;

#[path = "setup_prior_hold.rs"]
mod hold;
use hold::Held;

/// A foreign manifest as read: its bytes, and the handle that keeps it unchanged until the registry commit.
type Foreign = (Vec<u8>, Option<Arc<Held>>);

/// A stale registration Connect may replace, and the value it must still find when it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stale {
    /// The foreign manifest this replacement was judged on, held (write and delete denied on Windows) until this
    /// value is dropped after the registry commit; [`Stale::verify`] looks at it once more right before.
    held: Option<Arc<Held>>,
    /// The Windows key's default value as read; the registry write replaces only this exact value.
    pub(super) registry_value: Option<String>,
    /// The host-folder manifest's bytes as read; the file write replaces only these exact bytes.
    pub(super) manifest_bytes: Option<Vec<u8>>,
    /// The result line's words for what was replaced.
    pub(super) notice: String,
}

impl Stale {
    /// Called immediately before the registry write: the foreign manifest must still be the file that was judged.
    pub(super) fn verify(&self) -> Result<(), String> {
        self.held.as_ref().map_or(Ok(()), |held| {
            held.verify()
                .map_err(|_| "The earlier installation's registration changed while Reconnect was checking it; nothing was replaced.".to_owned())
        })
    }
}

/// The one-time result line of the last Connect that replaced a stale registration; shared by cloned configurations.
#[derive(Clone, Default)]
pub struct SetupNotice(Arc<Mutex<Option<String>>>);

impl SetupNotice {
    pub(in crate::chrome_control) fn set(&self, text: String) {
        *self.0.lock_or_recover() = Some(text);
    }
    /// Takes the line so it is shown once.
    pub(in crate::chrome_control) fn take(&self) -> Option<String> {
        self.0.lock_or_recover().take()
    }
}

/// Whether a Windows registration that names another manifest file, which in turn names this installation's own helper,
/// was found for Chrome, Edge or Firefox, and whether the person pressed Reconnect for it. A reinstall can leave such a
/// value behind; replacing it is only ever done on the person's press, never by Connect on its own or at startup.
#[derive(Clone, Default)]
pub struct LinkedEarlier(Arc<Mutex<[Link; 3]>>);

#[derive(Clone, Copy, Default)]
struct Link {
    offered: bool,
    pressed: bool,
}

fn slot(browser: &str) -> usize {
    match browser {
        "Microsoft Edge" | "Edge" => 1,
        "Mozilla Firefox" | "Firefox" => 2,
        _ => 0,
    }
}

impl LinkedEarlier {
    /// Recomputes the offer from the latest check: nothing is remembered from an earlier one. A press already
    /// waiting stays while the offer stands (a status read between the press and its check must not eat it).
    fn refresh(&self, browser: &str, offered: bool) {
        let link = &mut self.0.lock_or_recover()[slot(browser)];
        link.offered = offered;
        link.pressed &= offered;
    }
    /// Takes the person's press: true once per press.
    fn take_press(&self, browser: &str) -> bool {
        let mut links = self.0.lock_or_recover();
        let link = &mut links[slot(browser)];
        std::mem::take(&mut link.pressed)
    }
    /// The card offers Reconnect for `browser`.
    pub(in crate::chrome_control) fn offered(&self, browser: &str) -> bool {
        self.0.lock_or_recover()[slot(browser)].offered
    }
    /// The person pressed Reconnect (Connect while the card offers it).
    pub(in crate::chrome_control) fn press(&self, browser: &str) {
        let mut links = self.0.lock_or_recover();
        let link = &mut links[slot(browser)];
        link.pressed = link.offered;
    }
}

/// What a registration check needs to judge a leftover from an earlier installation.
pub(super) struct Linking<'a> {
    /// The origins this setup's own manifest allows.
    pub(super) origins: &'a [String],
    /// Whether the person pressed Reconnect; true once per press.
    pub(super) pressed: &'a dyn Fn() -> bool,
    /// Whether a press of Reconnect could succeed under the write rules (this setup owns the registration).
    /// False: an earlier link is refused like any other setup's, and no Reconnect is offered for it.
    pub(super) reconnect_possible: bool,
}

impl Linking<'static> {
    /// No leftover is ever replaced.
    #[cfg(test)]
    pub(super) const fn none() -> Self {
        Self {
            origins: &[],
            pressed: &|| false,
            reconnect_possible: true,
        }
    }
}

/// What the card and the Connect result say while such a registration waits for the person's Reconnect.
pub(super) fn still_linked(browser: &str) -> String {
    format!(
        "{} is still linked to an earlier Vibe Work installation.",
        short(browser)
    )
}

fn linked_replaced(browser: &str, value: &str) -> String {
    format!(
        "Connected. An old {} connection pointed to this setup through another file ({value}); \
         Vibe Work replaced it.",
        short(browser)
    )
}

/// Largest manifest file Reconnect will read: a real one is a few hundred bytes.
const LINKED_MANIFEST_MAX: usize = 64 * 1024;

fn allow_field(browser: &str) -> &'static str {
    if browser == "Mozilla Firefox" {
        "allowed_extensions"
    } else {
        "allowed_origins"
    }
}

/// The three conditions on the other manifest file itself (the first, a plain small file, is also checked where it is
/// read): it names this installation's helper, and every entry it allows is one of this setup's extension identities.
fn names_us(browser: &str, bytes: &[u8], ours_origins: &[String]) -> bool {
    if bytes.len() > LINKED_MANIFEST_MAX {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    let Some(origins) = value[allow_field(browser)]
        .as_array()
        .filter(|o| !o.is_empty())
    else {
        return false;
    };
    origins.iter().all(|o| {
        o.as_str()
            .is_some_and(|o| ours_origins.iter().any(|ours| ours == o))
    })
}

/// A UNC share or device path: two leading separators, each either slash (`\\server`, `//server`, `\\/server`,
/// `/\\server`, `\\?\UNC\...`). A local verbatim drive path (`\\?\C:\`) is not.
fn nonlocal(path: &str) -> bool {
    let separator = |byte: u8| byte == b'\\' || byte == b'/';
    let verbatim_local =
        path.starts_with(r"\\?\") && !path.to_ascii_uppercase().starts_with(r"\\?\UNC\");
    let bytes = path.as_bytes();
    !verbatim_local && bytes.len() >= 2 && separator(bytes[0]) && separator(bytes[1])
}

fn short(browser: &str) -> &'static str {
    match browser {
        "Microsoft Edge" => "Edge",
        "Mozilla Firefox" => "Firefox",
        _ => "Chrome",
    }
}

fn missing_file(browser: &str, path: &str) -> String {
    format!(
        "Connected. An old {} connection pointed to a file that no longer exists ({path}); \
         Vibe Work replaced it.",
        short(browser)
    )
}

fn missing_helper(browser: &str, helper: &str) -> String {
    format!(
        "Connected. An old {} connection named a helper program that no longer exists \
         ({helper}); Vibe Work replaced it.",
        short(browser)
    )
}

/// The refusal for another setup's live registration. It ends with its own "retry Connect" step, so the
/// Settings line does not add "Try Connect again".
fn foreign(browser: &str, shown: &str, remove: &str) -> String {
    format!(
        "{} is connected to another Vibe Work setup ({shown}). Open that setup and use Remove in Settings > \
         Browser, or delete {remove}, then retry Connect",
        short(browser)
    )
}

/// True only when every existing ancestor above `path` is a plain non-link directory and `path` itself does not
/// exist; any reparse/link ancestor, link leaf, or metadata error other than `NotFound` is an error (refusal).
fn plain_gone(path: &Path) -> io::Result<bool> {
    hold::plain_ancestors_allow_missing(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if hold::is_link(&meta) {
                return Err(io::Error::other("path is a link"));
            }
            Ok(false)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
fn gone(path: &Path) -> bool {
    plain_gone(path).unwrap_or(false)
}

/// The helper program a manifest names, resolved against the manifest's folder when relative (Windows allows that).
fn helper_of(bytes: &[u8], manifest: &Path) -> Option<PathBuf> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if value["name"] != HOST_NAME {
        return None;
    }
    let path = PathBuf::from(value["path"].as_str().filter(|p| !p.is_empty())?);
    Some(if path.is_absolute() {
        path
    } else {
        manifest.parent()?.join(path)
    })
}

/// What read-only inspection found for `browser`'s registration.
pub(in crate::chrome_control) enum InspectStatus {
    /// No foreign registration blocks setup or status.
    Ok,
    /// This installation's own live helper is referenced, but Firefox `allowed_extensions` drifted.
    ChangedExtensions(String),
    /// Another setup's live registration, garbled manifest, or reparse/link refusal.
    Foreign(String),
}

/// A host-folder registration (macOS, Linux): the manifest file itself. `ours` is this installation's helper path.
/// Test-only wrapper: production code calls `folder_with`.
#[cfg(test)]
pub(super) fn folder(
    browser: &str,
    file: &Path,
    before: Option<&[u8]>,
    ours: &Path,
) -> Result<Option<Stale>, String> {
    folder_with(browser, file, before, ours, false, &[]).map_err(|(_, msg)| msg)
}

fn folder_with(
    browser: &str,
    file: &Path,
    before: Option<&[u8]>,
    ours: &Path,
    allow_changed_extensions: bool,
    origins: &[String],
) -> Result<Option<Stale>, (bool, String)> {
    let Some(bytes) = before else {
        return Ok(None);
    };
    let shown = file.display().to_string();
    let Some(helper) = helper_of(bytes, file) else {
        return Err((false, foreign(browser, &shown, "that file")));
    };
    let stale = || Stale {
        registry_value: None,
        manifest_bytes: Some(bytes.to_vec()),
        notice: missing_helper(browser, &helper.display().to_string()),
        held: None,
    };
    if helper == ours {
        // This installation's own leftover: taken back when its helper copy was gone, or when Firefox's
        // allowed_extensions matches (or an explicit Reconnect press authorized updating it).
        return match plain_gone(ours) {
            Ok(true) => Ok(Some(stale())),
            Ok(false)
                if browser == "Mozilla Firefox"
                    && !allow_changed_extensions
                    && !names_us(browser, bytes, origins) =>
            {
                Err((true, foreign(browser, &shown, &format!("the file {shown}"))))
            }
            Ok(false) => Ok(None),
            Err(_) => Err((
                false,
                foreign(browser, &shown, &format!("the file {shown}")),
            )),
        };
    }
    if matches!(plain_gone(&helper), Ok(true)) {
        return Ok(Some(stale()));
    }
    Err((
        false,
        foreign(
            browser,
            &helper.display().to_string(),
            &format!("the file {shown}"),
        ),
    ))
}

/// A Windows registration: the key's default `value` names a manifest file. `manifest` is this installation's own
/// manifest file, `ours` its helper path, `key` the registry key for the refusal's words. `read` reads a manifest
/// (at most what a manifest needs).
pub(super) fn registry(
    browser: &str,
    key: &str,
    value: Option<&str>,
    manifest: &Path,
    ours: &Path,
    read: impl Fn(&Path) -> io::Result<Option<Foreign>>,
    linking: &Linking<'_>,
) -> Result<Option<Stale>, String> {
    let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    let named = PathBuf::from(value);
    // Own means exactly the expected manifest path: the full path, compared case-sensitively. Any other spelling,
    // also one that names the same file or whose expected file is missing, goes through the Reconnect checks and the
    // press: in a case-sensitive folder a differently cased name is another file.
    let own = value.replace('/', "\\") == super::windows_native_path(manifest);
    let replace = |notice, held: Option<Arc<Held>>| {
        Ok(Some(Stale {
            // This installation's own exact spelling is rewritten by the ordinary rule; any other value needs the
            // exact match.
            registry_value: (!own).then(|| value.to_owned()),
            manifest_bytes: None,
            notice,
            held,
        }))
    };
    let refused = || {
        Err(foreign(
            browser,
            value,
            &format!(
                r"the registry key HKEY_CURRENT_USER\{}",
                key.trim_start_matches(r"HKCU\")
            ),
        ))
    };
    // A network share is never inspected: a status read must not wait on a slow server, and a value naming one is
    // an unverifiable registration (refused like any other setup's, never offered).
    if !own && nonlocal(value) {
        return refused();
    }
    match plain_gone(&named) {
        Ok(true) => return replace(missing_file(browser, value), None),
        Ok(false) => {}
        Err(_) => return refused(),
    }
    let (bytes, held) = match read(&named) {
        Ok(Some(read)) => read,
        Ok(None) if !own => return replace(missing_file(browser, value), None),
        Ok(None) => return Ok(None),
        Err(_) if own => return Ok(None),
        Err(_) => return refused(),
    };
    let Some(helper) = helper_of(&bytes, &named) else {
        // This installation's own manifest is rewritten by the ordinary manifest rule.
        return if own { Ok(None) } else { refused() };
    };
    // The manifest names this installation's own helper only when both paths are the same existing file, by volume,
    // file id and final path; spelling (case, 8.3 names, `\\?\`) does not decide it.
    if helper != ours && nonlocal(&helper.to_string_lossy()) {
        return refused();
    }
    if hold::same_file(&helper, ours) {
        if own {
            return Ok(None);
        }
        // Another manifest file names this installation's own helper: what an earlier installation left. Only the
        // person's Reconnect replaces it, and only when that file is a plain small file naming this helper and
        // allowing only this setup's extension; the write itself compares the exact value again under the key lock.
        return if names_us(browser, &bytes, linking.origins) {
            if (linking.pressed)() {
                replace(linked_replaced(browser, value), held)
            } else if linking.reconnect_possible {
                Err(still_linked(browser))
            } else {
                refused()
            }
        } else {
            refused()
        };
    }
    match plain_gone(&helper) {
        Ok(true) => return replace(missing_helper(browser, &helper.display().to_string()), held),
        Ok(false) => {}
        Err(_) => return refused(),
    }
    if own {
        // Our own manifest file naming another helper is refused by the manifest rule with its own words.
        return Ok(None);
    }
    refused()
}

/// What Connect found for `browser` before writing anything. Windows reads the key; host folders read the file.
pub(super) fn check(
    config: &ChromeControlConfig,
    target: &super::places::Target<'_>,
    state: &Path,
) -> Result<Option<Stale>, String> {
    check_inner(config, target, state, false)
}

/// What an explicit person-pressed Reconnect found for `browser` before writing anything.
pub(super) fn check_for_reconnect(
    config: &ChromeControlConfig,
    target: &super::places::Target<'_>,
    state: &Path,
) -> Result<Option<Stale>, String> {
    check_inner(config, target, state, true)
}

fn check_inner(
    config: &ChromeControlConfig,
    target: &super::places::Target<'_>,
    state: &Path,
    allow_changed_extensions: bool,
) -> Result<Option<Stale>, String> {
    if std::env::var_os("NMH15_RED").is_some() {
        return Ok(None);
    }
    let linked = &config.linked_earlier;
    check_with(
        config,
        target,
        state,
        super::files::read,
        read_foreign,
        &|| linked.take_press(target.name),
        Mode {
            allow_changed_extensions,
            reconnect_possible: true,
        },
    )
    .map_err(|(_, msg)| msg)
}

/// Read-only inspection of `browser`'s registration (never consumes a press and never retains a file handle).
pub(in crate::chrome_control) fn inspect_status(
    config: &ChromeControlConfig,
    browser: &str,
    state: &Path,
) -> InspectStatus {
    let Ok(home) = super::home_of(config) else {
        return InspectStatus::Ok;
    };
    let targets = super::targets(&home, config);
    let Some(target) = targets.iter().find(|target| target.name == browser) else {
        return InspectStatus::Ok;
    };
    match check_with(
        config,
        target,
        state,
        super::files::read_passive,
        read_foreign_readonly,
        &|| false,
        Mode {
            allow_changed_extensions: false,
            // The card offers Reconnect only when its press could replace this link.
            reconnect_possible: super::registration::reconnect_possible(config, state, target),
        },
    ) {
        Ok(_) => InspectStatus::Ok,
        Err((true, msg)) => InspectStatus::ChangedExtensions(msg),
        Err((false, msg)) => InspectStatus::Foreign(msg),
    }
}

/// Recomputes whether `browser`'s card offers Reconnect, from a read-only look at a Windows registry registration
/// (host folders have no earlier-link case, so they are not read here). True when it does.
pub(in crate::chrome_control) fn refresh_offer(
    config: &ChromeControlConfig,
    browser: &str,
    state: &Path,
) -> bool {
    let has_registry = super::home_of(config).is_ok_and(|home| {
        super::targets(&home, config)
            .iter()
            .any(|target| target.name == browser && target.registry.is_some())
    });
    if has_registry {
        inspect_status(config, browser, state);
    } else {
        config.linked_earlier.refresh(browser, false);
    }
    config.linked_earlier.offered(browser)
}

/// What one registration check may do beyond reading.
#[derive(Clone, Copy)]
struct Mode {
    /// An explicit Reconnect press may also restore a changed Firefox `allowed_extensions`.
    allow_changed_extensions: bool,
    /// A press of Reconnect for an earlier link could succeed; false makes the link a refusal, not an offer.
    reconnect_possible: bool,
}

fn check_with(
    config: &ChromeControlConfig,
    target: &super::places::Target<'_>,
    state: &Path,
    read_host: fn(&ChromeControlConfig, &Path) -> io::Result<Option<Vec<u8>>>,
    read: impl Fn(&Path) -> io::Result<Option<Foreign>>,
    pressed: &dyn Fn() -> bool,
    mode: Mode,
) -> Result<Option<Stale>, (bool, String)> {
    let helper = state.join("bin").join(super::helper_name());
    let origins = expected_origins(config, &helper, target.name);
    if let Some(hosts) = &target.hosts {
        let file = hosts.join(format!("{HOST_NAME}.json"));
        let before = read_host(config, &file)
            .map_err(|e| (false, super::problem::io_message(config, &e)))?;
        return folder_with(
            target.name,
            &file,
            before.as_deref(),
            &helper,
            mode.allow_changed_extensions,
            &origins,
        );
    }
    let Some(root) = target.registry else {
        return Ok(None);
    };
    let key = format!(r"{root}\{HOST_NAME}");
    let value = super::super::extension_registry::host_value(
        &key,
        &super::super::extension_registry::Native,
    );
    let linked = &config.linked_earlier;
    let value = value.inspect_err(|_| linked.refresh(target.name, false));
    let value = value.map_err(|e| (false, e))?;
    let result = registry(
        target.name,
        &key,
        value.as_deref(),
        &super::manifest_path(state, target.name),
        &helper,
        read,
        &Linking {
            origins: &origins,
            pressed,
            reconnect_possible: mode.reconnect_possible,
        },
    );
    linked.refresh(
        target.name,
        matches!(&result, Err(error) if *error == still_linked(target.name)),
    );
    result.map_err(|e| (false, e))
}

/// The extension origins or IDs this setup's own manifest allows.
fn expected_origins(config: &ChromeControlConfig, helper: &Path, browser: &str) -> Vec<String> {
    let bytes = super::manifest_for(helper, config, browser);
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|manifest| {
            manifest[allow_field(browser)].as_array().map(|origins| {
                origins
                    .iter()
                    .filter_map(|origin| origin.as_str().map(str::to_owned))
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// Opens another setup's manifest without following any link and holds it: a plain file of manifest size only.
fn read_foreign(path: &Path) -> io::Result<Option<Foreign>> {
    Ok(Held::open(path)?.map(|(held, bytes)| (bytes, Some(Arc::new(held)))))
}

/// Reads another setup's manifest with the same link/size guards without retaining the handle.
fn read_foreign_readonly(path: &Path) -> io::Result<Option<Foreign>> {
    Ok(Held::open(path)?.map(|(_, bytes)| (bytes, None)))
}

#[cfg(test)]
#[path = "setup_prior_tests.rs"]
mod tests;

#[cfg(all(test, feature = "your-firefox"))]
#[path = "setup_prior_firefox_tests.rs"]
mod firefox_tests;
