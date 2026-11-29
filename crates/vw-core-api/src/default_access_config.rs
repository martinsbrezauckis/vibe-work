//! Normalizes the default access mode in Vibe Work's own `VIBE_HOME/config.toml` before Vibe starts.
//!
//! Depends on `toml_edit` and private file writes. Called by core startup; the new-session path
//! reads the normalized value. Only `default_approval_policy` is edited, and an unsafe config is
//! left alone.

use std::io;
use std::path::Path;

use toml_edit::{DocumentMut, Item, Value};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const ACCEPT_EDITS: &str = "accept-edits";
const FULL_ACCESS: &str = "auto-approve";

#[derive(PartialEq, Eq)]
enum Found {
    Missing,
    Text(String),
}

fn read_guarded(path: &Path) -> io::Result<Found> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Found::Missing),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Vibe config is not a regular file of supported size",
        ));
    }
    std::fs::read_to_string(path).map(Found::Text)
}

fn selected(doc: &DocumentMut) -> Option<&'static str> {
    match doc.get("default_approval_policy")?.as_str()? {
        ACCEPT_EDITS => Some(ACCEPT_EDITS),
        FULL_ACCESS => Some(FULL_ACCESS),
        _ => None,
    }
}

/// Reads the two supported settings values without following unsafe config files.
pub(crate) fn configured_default(home: &Path) -> Option<&'static str> {
    let Found::Text(source) = read_guarded(&home.join("config.toml")).ok()? else {
        return None;
    };
    let doc: DocumentMut = source.parse().ok()?;
    selected(&doc)
}

/// Saves the Accept edits landing mode once for a missing or retired/invalid setting.
///
/// # Errors
/// An unsafe, unparsable, or concurrently changed config is left untouched. Callers should log
/// the fixed error category without logging the TOML text, which may contain secrets.
pub(crate) fn normalize(home: &Path) -> io::Result<bool> {
    let path = home.join("config.toml");
    for _ in 0..2 {
        let found = read_guarded(&path)?;
        let source = match &found {
            Found::Missing => "",
            Found::Text(source) => source,
        };
        let mut doc: DocumentMut = source.parse().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "Vibe config is not valid TOML")
        })?;
        if selected(&doc).is_some() {
            return Ok(false);
        }
        if doc
            .get("default_approval_policy")
            .is_some_and(|item| item.as_value().is_none())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Vibe config default is not a scalar value",
            ));
        }
        let decor = doc
            .get("default_approval_policy")
            .and_then(Item::as_value)
            .map(|value| value.decor().clone());
        let mut replacement = Value::from(ACCEPT_EDITS);
        if let Some(decor) = decor {
            *replacement.decor_mut() = decor;
        }
        doc["default_approval_policy"] = Item::Value(replacement);
        let after = doc.to_string();
        if after.parse::<toml::Table>().is_err() || after.len() as u64 > MAX_CONFIG_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Vibe config default could not be saved safely",
            ));
        }
        if read_guarded(&path)? != found {
            continue;
        }
        match found {
            Found::Missing => {
                std::fs::create_dir_all(home)?;
                vw_platform::write_private_new(&path, after.as_bytes())
                    .map_err(io::Error::other)?;
            }
            Found::Text(_) => {
                vw_platform::replace_private(&path, after.as_bytes()).map_err(io::Error::other)?;
            }
        }
        return Ok(true);
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "Vibe config changed while its default was normalized",
    ))
}

#[cfg(test)]
#[path = "default_access_config_tests.rs"]
mod tests;
