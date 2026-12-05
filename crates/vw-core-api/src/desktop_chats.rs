//! Compatibility checks for saved Session API chats shared by Vibe Desktop and the CLI.
//! Called by the catalog, project filing and open admission. Checks stored plugin pins without loading a runtime
//! or executing/repairing a plugin. Vibe remains responsible for restoring and validating the saved environment.
//!
//! A Session API stamp alone does not distinguish Desktop from the CLI. Keep a stamped chat out when its pinned
//! environment is missing or its saved generation cannot be understood. Other runtime paths keep their existing
//! admission rules, including older chats with no stamp.

use std::io::{self, Read};
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::core::Shared;
use crate::session_delete_files as files;
use crate::{CoreError, ErrorCode};

/// `serverCode` of the refusal.
pub(crate) const MADE_IN_DESKTOP: &str = "madeInDesktop";
const META_MAX: u64 = 256 * 1024;
// The pinned runtime allows a generation document of up to 64 MiB.
const STATE_MAX: u64 = 64 * 1024 * 1024;
const STORE_FORMAT: &str = "mistral.vibe.unified-session-store/v1";
const STORE_MINOR: u64 = 10;

#[derive(Clone, Copy)]
enum SavedChatBlock {
    Desktop,
    MissingCliPlugins,
}

impl SavedChatBlock {
    fn error(self, method: &str) -> CoreError {
        let text = match self {
            Self::Desktop => vw_vocabulary::texts::DESKTOP_CHAT_REFUSAL,
            Self::MissingCliPlugins => vw_vocabulary::texts::CLI_SAVED_PLUGINS_UNAVAILABLE,
        };
        let mut error = CoreError::new(ErrorCode::Denied, text).with_method(method);
        error.server_code = Some(MADE_IN_DESKTOP.to_owned());
        error
    }
}

/// The refusal for opening a Desktop-made chat.
pub(crate) fn refusal(method: &str) -> CoreError {
    SavedChatBlock::Desktop.error(method)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unrecognized saved chat data")
}

fn regular(dir: &Dir, name: &Path) -> io::Result<cap_std::fs::Metadata> {
    let meta = dir.symlink_metadata(name)?;
    files::plain(&meta)?;
    if !meta.is_file() {
        return Err(invalid());
    }
    Ok(meta)
}

fn read(dir: &Dir, name: &Path, max: u64) -> io::Result<Vec<u8>> {
    if regular(dir, name)?.len() > max {
        return Err(invalid());
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    let file = dir.open_with(name, &options)?;
    let meta = file.metadata()?;
    files::plain(&meta)?;
    if !meta.is_file() || meta.len() > max {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(invalid());
    }
    Ok(bytes)
}

fn parse(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| invalid())
}

fn digest(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .filter(|text| {
            text.len() == 64
                && text
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or_else(invalid)
}

fn verified_json(dir: &Dir, name: &str, hash: &Value, max: u64) -> io::Result<Value> {
    let expected = digest(hash)?;
    let bytes = read(dir, Path::new(name), max)?;
    let body = bytes.strip_suffix(b"\n").ok_or_else(invalid)?;
    if format!("{:x}", Sha256::digest(body)) != expected {
        return Err(invalid());
    }
    parse(body)
}

fn shard(plugins: &Dir, kind: &str, hash: &str) -> io::Result<Dir> {
    let kind = files::child(plugins, Path::new(kind))?;
    files::child(&kind, Path::new(&hash[..2]))
}

fn package(plugins: &Dir, hash: &str) -> io::Result<()> {
    let checkout =
        shard(plugins, "packages", hash).and_then(|dir| files::child(&dir, Path::new(hash)));
    match checkout {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // Vibe can rebuild a checkout from its manifest and blobs. Their presence is enough for the
    // catalog; Vibe checks package contents when a person actually opens a runtime.
    let manifest = read(
        &shard(plugins, "manifests", hash)?,
        Path::new(hash),
        STATE_MAX,
    )?;
    let manifest = parse(&manifest)?;
    if manifest["manifest_version"] != 1 || manifest["content_digest"] != hash {
        return Err(invalid());
    }
    for entry in manifest["entries"].as_array().ok_or_else(invalid)? {
        match entry["kind"].as_str() {
            Some("symlink") => {}
            Some("file") => {
                let hash = digest(&entry["sha256"])?;
                regular(&shard(plugins, "blobs", hash)?, Path::new(hash))?;
            }
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

fn pinned_environment(root: &Dir, chat: &Dir, id: &str) -> io::Result<Option<SavedChatBlock>> {
    // Follow the committed pointer. A newer temporary generation must not stand in for the one
    // the same session will restore. Check both file digests before using the lock.
    let current = parse(&read(chat, Path::new("CURRENT"), META_MAX)?)?;
    let generation = current["generation"]
        .as_str()
        .filter(|text| text.len() == 16 && text.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(invalid)?;
    if current["store_format"] != STORE_FORMAT
        || current["store_format_minor"] != STORE_MINOR
        || current["session_id"] != id
    {
        return Err(invalid());
    }
    let seq = current["snapshot_sequence"].as_u64().ok_or_else(invalid)?;
    let generations = files::child(chat, Path::new("generations"))?;
    let generation_dir = files::child(&generations, Path::new(generation))?;
    let manifest = verified_json(
        &generation_dir,
        "manifest.json",
        &current["manifest_sha256"],
        STATE_MAX,
    )?;
    if manifest["manifest_version"] != 1
        || manifest["session_id"] != id
        || manifest["generation"] != generation
        || manifest["snapshot_sequence"] != seq
        || manifest["runtime_state"]["path"] != "runtime-state.json"
    {
        return Err(invalid());
    }
    let state = verified_json(
        &generation_dir,
        "runtime-state.json",
        &manifest["runtime_state"]["sha256"],
        STATE_MAX,
    )?;
    if state["runtime_state_version"] != 3
        || state["session_id"] != id
        || state["snapshot_sequence"] != seq
    {
        return Err(invalid());
    }
    let lock = state.get("plugin_lock").ok_or_else(invalid)?;
    if lock.is_null() {
        return Ok(None);
    }
    if lock["lock_version"] != 1 {
        return Err(invalid());
    }
    let pins = lock["plugins"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|pin| {
            let name = pin["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(invalid)?;
            Ok((name, digest(&pin["content_digest"])?))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let snapshot = lock
        .get("snapshot_digest")
        .filter(|value| !value.is_null())
        .map(digest)
        .transpose()?;
    if pins.is_empty() && snapshot.is_none() {
        return Ok(None);
    }
    let available = || -> io::Result<()> {
        let plugins = files::child(root, Path::new("plugins"))?;
        if let Some(hash) = snapshot {
            let bytes = read(&shard(&plugins, "blobs", hash)?, Path::new(hash), STATE_MAX)?;
            if format!("{:x}", Sha256::digest(&bytes)) != hash {
                return Err(invalid());
            }
        }
        for (_, hash) in &pins {
            package(&plugins, hash)?;
        }
        Ok(())
    };
    match available() {
        Ok(()) => Ok(None),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && pins.iter().any(|(name, _)| *name == "vibe-cli") =>
        {
            Ok(Some(SavedChatBlock::MissingCliPlugins))
        }
        Err(error) => Err(error),
    }
}

fn blocked(save_dir: &Path, id: &str) -> Option<SavedChatBlock> {
    let inspect = || -> io::Result<Option<SavedChatBlock>> {
        if !files::uuid(id) {
            return Ok(None);
        }
        let root = files::root(save_dir)?;
        let unified = files::child(&root, Path::new("unified"))?;
        let chat = files::child(&unified, Path::new(id))?;
        let meta = parse(&read(&chat, Path::new("meta.json"), META_MAX)?)?;
        if meta["runtime_path"] != "session_api" {
            return Ok(None);
        }
        Ok(pinned_environment(&root, &chat, id).unwrap_or(Some(SavedChatBlock::Desktop)))
    };
    // Without a readable runtime stamp, keep the same behavior as an unstamped legacy chat.
    inspect().ok().flatten()
}

/// Whether a stored Session API chat cannot be admitted with the current saved environment.
pub(crate) fn made_in_desktop(save_dir: &Path, id: &str) -> bool {
    blocked(save_dir, id).is_some()
}

/// Drops unverified Session API chats from a listing. One blocking pass over the folder reads, off the runtime threads.
pub(crate) async fn hide(save_dir: PathBuf, items: Vec<Value>) -> Vec<Value> {
    let fallback = items.clone();
    tokio::task::spawn_blocking(move || {
        items
            .into_iter()
            .filter(|item| {
                !item["id"]
                    .as_str()
                    .is_some_and(|id| made_in_desktop(&save_dir, id))
            })
            .collect()
    })
    .await
    // A failed pass hides nothing: an unreadable folder must not empty the list.
    .unwrap_or(fallback)
}

/// Refuses to open a Session API chat with an unverified environment before Vibe is asked.
pub(crate) fn check_open(shared: &Shared, method: &str, params: &Value) -> Result<(), CoreError> {
    check_in(shared.deletes.save_dir(), method, params)
}

fn check_in(save_dir: &Path, method: &str, params: &Value) -> Result<(), CoreError> {
    if matches!(
        method,
        "session/resume" | "session/read" | "session/continue"
    ) && let Some(reason) = params["sessionId"]
        .as_str()
        .and_then(|id| blocked(save_dir, id))
    {
        return Err(reason.error(method));
    }
    Ok(())
}

/// Vibe's own validation text for a journal it cannot model, shown in place of the raw pydantic error.
pub(crate) fn friendly(method: &str, error: CoreError) -> CoreError {
    let opens = matches!(
        method,
        "session/resume" | "session/read" | "session/continue"
    );
    if opens
        && error.code == ErrorCode::ServerError
        && error.message.contains("Extra inputs are not permitted")
    {
        return refusal(method);
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DESKTOP: &str = "9c9660d5-07c5-63f1-8e5a-966f77f09519";
    const OURS: &str = "6532e742-0000-4000-8000-000000000001";
    const OLD: &str = "6532e742-0000-4000-8000-000000000002";

    /// Folder shapes synthesized from the research note (no real chat content).
    fn folder() -> tempfile::TempDir {
        // The no-follow reader must not encounter macOS's /var -> /private/var temp symlink.
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let dir = tempfile::tempdir_in(temp).unwrap();
        for (id, meta) in [
            (
                DESKTOP,
                json!({"session_id":DESKTOP,"runtime_path":"session_api","project":{"kind":"local","id":"p"}}),
            ),
            (OURS, json!({"session_id":OURS,"runtime_path":"direct"})),
            (OLD, json!({"session_id":OLD})),
        ] {
            let chat = dir.path().join("unified").join(id);
            std::fs::create_dir_all(&chat).unwrap();
            std::fs::write(chat.join("meta.json"), meta.to_string()).unwrap();
        }
        // The journal shape that Vibe 3.1.2 refuses.
        let journal = dir.path().join("unified").join(DESKTOP).join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        std::fs::write(
            journal.join("0.jsonl"),
            r#"{"type":"effect","title":"file_system.bash","toolCallId":"F8dkA9lPu"}"#,
        )
        .unwrap();
        dir
    }

    fn write_generation(dir: &Path, lock: &Value) -> PathBuf {
        let chat = dir.join("unified").join(DESKTOP);
        let generation = "0000000000000008";
        let target = chat.join("generations").join(generation);
        std::fs::create_dir_all(&target).unwrap();
        let state = json!({
            "session_id": DESKTOP,
            "runtime_state_version": 3,
            "snapshot_sequence": 8,
            "plugin_lock": lock,
        });
        let bytes = serde_json::to_vec(&state).unwrap();
        std::fs::write(
            target.join("runtime-state.json"),
            [&bytes[..], b"\n"].concat(),
        )
        .unwrap();
        let manifest = json!({
            "session_id": DESKTOP,
            "manifest_version": 1,
            "generation": generation,
            "snapshot_sequence": 8,
            "runtime_state": {
                "path": "runtime-state.json",
                "sha256": format!("{:x}", Sha256::digest(&bytes)),
            },
        });
        let bytes = serde_json::to_vec(&manifest).unwrap();
        std::fs::write(target.join("manifest.json"), [&bytes[..], b"\n"].concat()).unwrap();
        let current = json!({
            "session_id": DESKTOP,
            "store_format": STORE_FORMAT,
            "store_format_minor": STORE_MINOR,
            "generation": generation,
            "snapshot_sequence": 8,
            "manifest_sha256": format!("{:x}", Sha256::digest(&bytes)),
        });
        std::fs::write(chat.join("CURRENT"), current.to_string()).unwrap();
        target
    }

    #[test]
    fn admit_a_session_api_chat_without_saved_plugin_pins() {
        let dir = folder();
        write_generation(
            dir.path(),
            &json!({"lock_version":1, "plugins":[], "snapshot_digest":null}),
        );
        assert!(!made_in_desktop(dir.path(), DESKTOP));
        for method in ["session/read", "session/resume", "session/continue"] {
            assert!(check_in(dir.path(), method, &json!({"sessionId":DESKTOP})).is_ok());
        }
    }

    #[tokio::test]
    async fn catalog_keeps_a_cli_chat_with_pins_and_hides_it_when_the_saved_package_is_missing() {
        let dir = folder();
        let package_hash = "a".repeat(64);
        let snapshot = b"pinned plugin bindings";
        let snapshot_hash = format!("{:x}", Sha256::digest(snapshot));
        write_generation(
            dir.path(),
            &json!({"lock_version":1,
            "plugins":[{"content_digest":package_hash,"name":"fixture"}],
            "snapshot_digest":snapshot_hash}),
        );
        let stem = dir.path().join("plugins");
        let blobs = stem.join("blobs").join(&snapshot_hash[..2]);
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(snapshot_hash), snapshot).unwrap();
        let items = vec![json!({"id":DESKTOP}), json!({"id":OURS})];
        assert_eq!(
            hide(dir.path().to_path_buf(), items.clone()).await,
            items[1..]
        );
        let package = stem.join("packages/aa").join(&package_hash);
        std::fs::create_dir_all(&package).unwrap();
        assert_eq!(hide(dir.path().to_path_buf(), items.clone()).await, items);
        assert!(check_in(dir.path(), "session/resume", &json!({"sessionId":DESKTOP})).is_ok());
        std::fs::rename(package, stem.join("withheld-package")).unwrap();
        assert!(made_in_desktop(dir.path(), DESKTOP));
    }

    #[test]
    fn a_rebuildable_saved_package_does_not_need_a_materialized_checkout() {
        let dir = folder();
        let package_hash = "b".repeat(64);
        let content_hash = "c".repeat(64);
        write_generation(
            dir.path(),
            &json!({"lock_version":1,
            "plugins":[{"content_digest":package_hash,"name":"fixture"}], "snapshot_digest":null}),
        );
        let stem = dir.path().join("plugins");
        let manifests = stem.join("manifests/bb");
        std::fs::create_dir_all(&manifests).unwrap();
        std::fs::write(manifests.join(&package_hash), json!({"manifest_version":1,
            "content_digest":package_hash,"entries":[{"kind":"file","path":"plugin.json","sha256":content_hash}]}).to_string()).unwrap();
        assert!(made_in_desktop(dir.path(), DESKTOP));
        let blobs = stem.join("blobs/cc");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join(content_hash), "fixture").unwrap();
        assert!(!made_in_desktop(dir.path(), DESKTOP));
    }

    #[test]
    fn an_unknown_or_changed_generation_is_not_admitted_as_unpinned() {
        let dir = folder();
        let target = write_generation(dir.path(), &json!(null));
        assert!(!made_in_desktop(dir.path(), DESKTOP));
        std::fs::write(target.join("runtime-state.json"), "{}").unwrap();
        assert!(made_in_desktop(dir.path(), DESKTOP));
        write_generation(dir.path(), &json!({"lock_version":2,"plugins":[]}));
        assert!(made_in_desktop(dir.path(), DESKTOP));
    }

    #[test]
    fn missing_cli_plugins_and_an_older_desktop_chat_have_distinct_refusals() {
        let dir = folder();
        let params = json!({"sessionId":DESKTOP});
        let old = check_in(dir.path(), "session/read", &params).unwrap_err();
        assert_eq!(old.message, vw_vocabulary::texts::DESKTOP_CHAT_REFUSAL);
        write_generation(
            dir.path(),
            &json!({"lock_version":1,
            "plugins":[{"content_digest":"a".repeat(64),"name":"vibe-cli"}],
            "snapshot_digest":null}),
        );
        let missing = check_in(dir.path(), "session/read", &params).unwrap_err();
        assert_eq!(
            missing.message,
            vw_vocabulary::texts::CLI_SAVED_PLUGINS_UNAVAILABLE
        );
        assert_ne!(missing.message, old.message);
        assert_eq!(missing.server_code, old.server_code);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fixture_folder_uses_canonical_temp_root() {
        let dir = folder();
        assert_eq!(dir.path(), dir.path().canonicalize().unwrap());
    }

    #[test]
    fn only_the_session_api_stamp_marks_a_desktop_chat() {
        let dir = folder();
        assert!(made_in_desktop(dir.path(), DESKTOP));
        assert!(!made_in_desktop(dir.path(), OURS));
        assert!(!made_in_desktop(dir.path(), OLD));
        assert!(!made_in_desktop(
            dir.path(),
            "6532e742-0000-4000-8000-0000000000ff"
        ));
        assert!(!made_in_desktop(dir.path(), "../etc"));
    }

    #[test]
    fn unreadable_storage_keeps_chats_listed() {
        let missing = Path::new("/nonexistent-vw-dir");
        assert!(!made_in_desktop(missing, DESKTOP));
    }

    /// Through the real entry points of a started core: the fixture lives in the core's own chat folder.
    #[tokio::test]
    async fn a_started_core_refuses_to_open_a_desktop_chat_without_asking_vibe() {
        let core = crate::offline_core::start("vdchats-open").await;
        let save = core.shared.deletes.save_dir().to_path_buf();
        let chat = save.join("unified").join(DESKTOP);
        std::fs::create_dir_all(&chat).unwrap();
        std::fs::write(chat.join("meta.json"), r#"{"runtime_path":"session_api"}"#).unwrap();
        let error = core
            .forward(
                crate::Origin::Ui,
                "session/resume",
                json!({"sessionId":DESKTOP}),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.server_code.as_deref(),
            Some(MADE_IN_DESKTOP),
            "{error:?}"
        );
        let _ = std::fs::remove_dir_all(save.join("unified").join(DESKTOP));
    }

    #[tokio::test]
    async fn the_listing_hides_desktop_chats_and_keeps_the_rest() {
        let dir = folder();
        let items = vec![
            json!({"id":DESKTOP}),
            json!({"id":OURS}),
            json!({"id":OLD}),
            json!({"title":"no id"}),
        ];
        let kept = hide(dir.path().to_path_buf(), items).await;
        let ids: Vec<_> = kept.iter().map(|i| i["id"].as_str()).collect();
        assert_eq!(ids, [Some(OURS), Some(OLD), None]);
    }

    #[test]
    fn opening_a_desktop_chat_is_refused_in_plain_words() {
        let dir = folder();
        for method in ["session/resume", "session/read", "session/continue"] {
            let error = check_in(dir.path(), method, &json!({"sessionId":DESKTOP})).unwrap_err();
            assert_eq!(error.server_code.as_deref(), Some(MADE_IN_DESKTOP));
            assert!(error.message.contains("Vibe Desktop"));
            assert!(!error.message.contains("pydantic") && !error.message.contains("Extra inputs"));
            assert!(check_in(dir.path(), method, &json!({"sessionId":OURS})).is_ok());
        }
        assert!(check_in(dir.path(), "turn/start", &json!({"sessionId":DESKTOP})).is_ok());
    }

    #[test]
    fn a_raw_validation_error_never_reaches_the_person() {
        let raw = CoreError::new(
            ErrorCode::ServerError,
            "1 validation error for Entry\neffect.toolCallId\n  Extra inputs are not permitted",
        );
        let shown = friendly("session/resume", raw.clone());
        assert_eq!(shown.server_code.as_deref(), Some(MADE_IN_DESKTOP));
        assert!(!shown.message.contains("Extra inputs"));
        // Other methods and other errors pass through untouched.
        assert_eq!(friendly("turn/start", raw.clone()), raw);
        let other = CoreError::new(ErrorCode::ServerError, "disk full");
        assert_eq!(friendly("session/resume", other.clone()), other);
    }
}
