//! Closed shapes for the five local-skill calls. Paths remain byte-exact on the wire after checks.
//!
//! Depends on: shape, picked folders, the current project-root snapshot. Called by: privileged
//! and gate's confirmed delete branch. Only an exact known root can name project skill files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use crate::error::GateError;
use crate::picked::PickedFolders;
use crate::privileged::Ctx;
use crate::shape::{Field, Kind, check, invalid, opt, req};

const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_ASSET_BYTES: usize = 256 * 1024;
const MAX_ASSET_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_ASSETS: usize = 200;
const NAME: Kind = Kind::Text(64);
const ROOT: Kind = Kind::Text(4096);

const LIST: &[Field] = &[opt("projectRoot", ROOT), opt("trustWorkspace", Kind::Bool)];
const READ: &[Field] = &[
    req("name", NAME),
    opt("projectRoot", ROOT),
    opt("trustWorkspace", Kind::Bool),
];
const WRITE: &[Field] = &[
    req("name", NAME),
    req("description", Kind::Text(1024)),
    req("body", Kind::Any),
    opt("assets", Kind::Any),
    opt("expectedVersion", Kind::Text(128)),
    opt("enabled", Kind::Bool),
    opt("projectRoot", ROOT),
    opt("trustWorkspace", Kind::Bool),
];
const TOGGLE: &[Field] = &[
    req("name", NAME),
    req("enabled", Kind::Bool),
    opt("projectRoot", ROOT),
    opt("trustWorkspace", Kind::Bool),
];
const DELETE: &[Field] = &[
    req("name", NAME),
    opt("projectRoot", ROOT),
    opt("otherProjectRoots", Kind::Any),
];

pub(crate) fn check_local(method: &str, params: &Value, ctx: &Ctx<'_>) -> Result<(), GateError> {
    let fields = match method {
        "skills/local/list" => LIST,
        "skills/local/read" => READ,
        "skills/local/write" => WRITE,
        "skills/local/setEnabled" => TOGGLE,
        _ => return Err(invalid(method, "unknown local skill operation")),
    };
    let object = check(method, params, fields)?;
    if method != "skills/local/list" {
        check_name(method, object)?;
    }
    check_scope(method, object, ctx.picked, ctx.local_skill_roots)?;
    if method == "skills/local/write" {
        check_write(method, object)?;
    }
    Ok(())
}

pub(crate) fn check_delete(
    method: &str,
    params: &Value,
    picked: &PickedFolders,
    roots: &HashSet<PathBuf>,
) -> Result<(), GateError> {
    let object = check(method, params, DELETE)?;
    check_name(method, object)?;
    check_scope(method, object, picked, roots)?;
    if let Some(values) = object.get("otherProjectRoots") {
        let Some(values) = values.as_array().filter(|v| v.len() <= 32) else {
            return Err(invalid(
                method,
                "otherProjectRoots must be a list of at most 32 folders",
            ));
        };
        for root in values {
            let Some(root) = root.as_str() else {
                return Err(invalid(method, "otherProjectRoots must contain folders"));
            };
            check_root(method, root, picked, roots)?;
        }
    }
    Ok(())
}

fn check_name(method: &str, object: &Map<String, Value>) -> Result<(), GateError> {
    let Some(name) = object.get("name").and_then(Value::as_str) else {
        return Err(invalid(method, "name is required"));
    };
    if name.len() > 64
        || name.split('-').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    {
        return Err(invalid(
            method,
            "name must use lower-case letters, numbers and single hyphens, up to 64 characters",
        ));
    }
    if reserved_windows_device(name) {
        return Err(invalid(method, "name is reserved on Windows"));
    }
    Ok(())
}

fn reserved_windows_device(part: &str) -> bool {
    // Windows treats these basenames as devices even when an extension follows them.
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    let stem = stem.to_ascii_lowercase();
    matches!(
        stem.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) || ["com", "lpt"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn check_scope(
    method: &str,
    object: &Map<String, Value>,
    picked: &PickedFolders,
    roots: &HashSet<PathBuf>,
) -> Result<(), GateError> {
    if let Some(value) = object.get("trustWorkspace")
        && value != &Value::Bool(false)
    {
        return Err(invalid(
            method,
            "trustWorkspace must be false when supplied",
        ));
    }
    if let Some(root) = object.get("projectRoot").and_then(Value::as_str) {
        check_root(method, root, picked, roots)?;
    }
    Ok(())
}

fn check_root(
    method: &str,
    root: &str,
    picked: &PickedFolders,
    roots: &HashSet<PathBuf>,
) -> Result<(), GateError> {
    if root.len() > 4096 || root.chars().any(char::is_control) {
        return Err(invalid(method, "projectRoot has the wrong type or value"));
    }
    let path = Path::new(root);
    if !path.is_absolute() {
        return Err(invalid(method, "projectRoot must be a known folder"));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| invalid(method, "projectRoot must be a known folder"))?;
    if !canonical.is_dir() || !(roots.contains(&canonical) || picked.roots().contains(&canonical)) {
        return Err(invalid(method, "projectRoot must be a known folder"));
    }
    Ok(())
}

fn check_write(method: &str, object: &Map<String, Value>) -> Result<(), GateError> {
    let Some(body) = object.get("body").and_then(Value::as_str) else {
        return Err(invalid(method, "body must be text"));
    };
    if body.trim().is_empty()
        || body.len() > MAX_BODY_BYTES
        || body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(invalid(method, "body must be non-empty and at most 256 KB"));
    }
    if body
        .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .starts_with("---")
    {
        return Err(invalid(
            method,
            "body must not start with a front-matter fence",
        ));
    }
    if object.get("assets").is_none() && object.get("expectedVersion").is_some_and(|v| !v.is_null())
    {
        return Err(invalid(
            method,
            "an edit must carry the complete assets map",
        ));
    }
    if let Some(assets) = object.get("assets") {
        let Some(assets) = assets.as_object().filter(|m| m.len() <= MAX_ASSETS) else {
            return Err(invalid(
                method,
                "assets must be an object with at most 200 files",
            ));
        };
        let mut total = 0_usize;
        let mut names = HashSet::new();
        for (path, content) in assets {
            // Filesystems may treat composed and decomposed spellings as the same name.
            // Preserve the original wire spelling, but compare case-insensitive NFC names.
            if !safe_asset_path(path)
                || !names.insert(path.to_lowercase().nfc().collect::<String>())
            {
                return Err(invalid(
                    method,
                    "assets contains an unsafe or colliding path",
                ));
            }
            let Some(content) = content.as_str() else {
                return Err(invalid(method, "asset contents must be text"));
            };
            if content.len() > MAX_ASSET_BYTES {
                return Err(invalid(method, "an asset exceeds 256 KB"));
            }
            total += content.len();
            if total > MAX_ASSET_TOTAL_BYTES {
                return Err(invalid(method, "assets exceed the 4 MB request limit"));
            }
        }
    }
    Ok(())
}

fn safe_asset_path(path: &str) -> bool {
    if path.is_empty()
        || path.trim() != path
        || path.len() > 4096
        || path.starts_with('/')
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.eq_ignore_ascii_case("SKILL.md")
    {
        return false;
    }
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.trim() != part
            || part.ends_with('.')
            || reserved_windows_device(part)
        {
            return false;
        }
        if parts.peek().is_some() && part.starts_with('.') {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::check_write;
    use serde_json::{Map, json};

    #[test]
    fn asset_names_reject_unicode_normalization_collisions() {
        let mut object = Map::new();
        object.insert("body".into(), json!("Use the notes."));
        for (first, second) in [
            ("caf\u{e9}.txt", "cafe\u{301}.txt"),
            ("Notes/\u{1e0a}.txt", "notes/d\u{307}.txt"),
        ] {
            let mut assets = Map::new();
            assets.insert(first.into(), json!("first"));
            assets.insert(second.into(), json!("second"));
            object.insert("assets".into(), json!(assets));
            assert!(
                check_write("skills/local/write", &object).is_err(),
                "{first} / {second}"
            );
        }
        object.insert(
            "assets".into(),
            json!({"caf\u{e9}.txt":"first", "notes.txt":"second"}),
        );
        assert!(check_write("skills/local/write", &object).is_ok());
    }
}
