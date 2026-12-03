//! Pinned Python regressions for the launcher's root and child scheduled-turn guard.
//! Native admission runs with a recording turn body and no provider credentials.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::process::Command;

#[test]
fn scheduled_turn_uses_its_saved_model_or_refuses_before_dispatch() {
    let python = std::env::var_os("VIBE_PYTHON").map_or_else(
        || {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../data")
                .join(format!(
                    "vibe-{}/venv",
                    include_str!("../../../tools/public/codegen/vibe.pin").trim()
                ))
                .join(if cfg!(windows) {
                    "Scripts/python.exe"
                } else {
                    "bin/python"
                })
        },
        PathBuf::from,
    );
    let tests = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/public/python");
    for file in [
        "test_scheduled_model_guard.py",
        "test_child_scheduled_model_after_restart.py",
    ] {
        let output = Command::new(&python)
            .args(["-I", "-B"])
            .arg(tests.join(file))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{file}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
