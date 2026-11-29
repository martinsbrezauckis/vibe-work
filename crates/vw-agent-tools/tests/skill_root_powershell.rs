//! The shipped folder-hook binary checks managed PowerShell tool leaves before they can write skill files.
//! Uses disposable paths, a synthetic rule-root reply, and the real guard entrypoint.

#![cfg(any(unix, windows))]

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[path = "support/rule_roots.rs"]
mod rule_roots;

#[test]
fn managed_powershell_skill_write_is_refused_in_both_access_modes() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("app-data/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(project.join(".agents/skills")).unwrap();
    let core = rule_roots::TestCore::new(temp.path(), &project);
    for mode in ["accept_edits", "full_access"] {
        for tool in ["powershell", "powershell_stdin"] {
            let mut child = Command::new(env!("CARGO_BIN_EXE_vw-agent-tools"))
                .args(["guard", "folder", "--endpoint-file"])
                .arg(core.endpoint())
                .env("VIBE_HOME", &home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let command = format!(
                "Set-Content -Path {} -Value text",
                project.join(".agents/skills/new/SKILL.md").display()
            );
            let payload = json!({
                "session_id":"test", "cwd":project, "tool_name":tool,
                "tool_call_id":"skill-write", "approval_policy":mode,
                "tool_input":{"command":command}
            });
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{tool} {mode}: {output:?}");
            let answer: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
            assert_eq!(answer["decision"], "deny", "{tool} {mode}: {answer}");
            assert!(
                answer["reason"]
                    .as_str()
                    .unwrap()
                    .contains("propose_protected_change")
            );
        }
    }
}
