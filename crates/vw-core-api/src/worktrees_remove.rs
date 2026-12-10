//! `worktrees inspect` and `worktrees remove`:
//! a copy is removed only after the user saw exactly what goes with it, never with Vibe's default
//! parameters, and only a copy Vibe Work made for that session.
//!
//! Authorization: the copy is found from the session's record (our own state), never from a path a client
//! names or the session's folder; its folder (git's worktree list for the recorded branch) must resolve,
//! without a symlink, inside Vibe's worktree folder (`$VIBE_HOME/worktrees`).
//! Inspect = our own reading (vw-worktrees `inspect`: unsaved files incl. ignored ones that are not build
//! output, nested repositories, commits no other branch holds, in-progress states; git never reads the working
//! tree) + the preflight + Vibe's side effect free probe (`{cwd, inspect: true}`, only after the preflight
//! passed, because it runs git in the copy) for "not Vibe's", "gone", "held". Every
//! origin gets the lists.
//! Remove = the same inspection again, before and after confirmation; its fingerprint must equal the one the user saw (else `stale`); the
//! session's channel is closed so its own hold goes; then `{cwd, force: true, deleteBranch, inspect: false}`
//! behind the native dialog (the window; the Debug API acts as the user and is not asked) naming the folder, up to 8 files and the branch
//! outcome. `force: true` because the user saw the list (no hidden `refs/vibe/reaped` ref of untracked files that
//! a mirror push would publish); `deleteBranch` only for a branch Vibe Work made that holds no commit missing
//! from every other branch and remote.
//!
//! Depends on: vw-worktrees, `worktrees` (state, helpers), `dialog_texts`, `dispatch` (`forward`), the gate.
//! Called by: `worktrees`, `confirmer` (`describe_raw`).
//! Invariant: the only removal call this core makes states `force`, `deleteBranch` and `inspect: false`; a
//! client's own removal call is refused (`worktrees::raw_worktree_refusal`) and the gate refuses defaults.

use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use vw_worktrees::{Decision, Inspection, Record};

use crate::command::{Origin, requester};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::worktrees::{blocking, core_error, find_path};
use crate::worktrees_view::{BranchPlan, RemoveOutcome, WorktreeInspection};

const METHOD: &str = "workspace/git/worktrees/remove";

async fn probe_until_unheld<F, Fut>(
    mut probe: F,
    wait: Duration,
) -> Result<(String, u32), CoreError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(String, u32), CoreError>>,
{
    let mut result = probe().await?;
    if result.0 != "kept_in_use" || result.1 != 1 {
        return Ok(result);
    }
    // A session-less Vibe probe counts the owning chat until its closing channel releases the
    // holder. Wait only while that single ambiguous holder remains; Vibe rechecks before removal.
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        result = probe().await?;
        if result.0 != "kept_in_use" || result.1 != 1 {
            break;
        }
    }
    Ok(result)
}
fn held_copy_reason(held: u32) -> String {
    match held {
        0 => "Vibe could not confirm that this copy is free; it was not removed.".to_owned(),
        1 => "A chat still uses this copy; it was not removed.".to_owned(),
        count => format!("{count} chats still use this copy; it was not removed."),
    }
}
fn names(paths: &[String]) -> String {
    paths
        .iter()
        .map(|p| vw_gate::dialog_quote(p))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The dialog sentence for a removal nobody prepared (a raw `call`, which the core refuses for clients; kept
/// for defence in depth): from the params only.
pub(crate) fn describe_raw(params: &Value) -> String {
    let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or("?");
    let force = params.get("force").and_then(Value::as_bool) == Some(true);
    let branch = params.get("deleteBranch").and_then(Value::as_bool) == Some(true);
    format!(
        "Remove the git worktree folder {}{}. Its branch is {}. The files it holds were not listed to you.",
        vw_gate::dialog_quote(cwd),
        if force {
            " and discard its uncommitted changes and new files without a copy"
        } else {
            ""
        },
        if branch { "deleted" } else { "kept" },
    )
}

/// The copy a request is about: always from the session's record.
struct Target {
    session_id: String,
    record: Record,
    /// The folder, checked to lie inside Vibe's worktree folder; `None` when git lists none for the branch.
    path: Option<PathBuf>,
    /// Why the folder may not be acted on (outside Vibe's folder, a symlink).
    misplaced: Option<String>,
}

/// Why `path` may not be removed: it must resolve, without a symlink, inside `root`.
pub(crate) fn placement(path: &Path, root: &Path) -> Option<String> {
    let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let inside = match (path.canonicalize(), root.canonicalize()) {
        (Ok(p), Ok(r)) => p.starts_with(&r) && p != r,
        _ => false,
    };
    (link || !inside).then(|| {
        "This copy's folder is not inside Vibe's worktree folder (or is reached through a link), so Vibe Work does not remove it.".to_owned()
    })
}

fn plan_branch(record: &Record, found: &Inspection) -> BranchPlan {
    if !record.created_branch {
        BranchPlan::Kept {
            reason: "Vibe Work did not create it".to_owned(),
        }
    } else if found.unmerged_total > 0 {
        BranchPlan::Kept {
            reason: format!(
                "it has {} commit(s) no other branch contains",
                found.unmerged_total
            ),
        }
    } else if found.branch.as_deref() != Some(record.branch.as_str()) {
        BranchPlan::Kept {
            reason: "the copy is on another branch now".to_owned(),
        }
    } else {
        BranchPlan::Deleted
    }
}

impl Core {
    fn worktree_target(&self, session_id: &str) -> Result<Target, CoreError> {
        let records = self.shared.worktrees.records()?;
        let cwd = self
            .shared
            .store
            .view(session_id)
            .and_then(|v| crate::changes_facts::facts(&v.state).cwd);
        if let Some(cwd) = cwd.as_deref() {
            crate::worktrees_adopt::adopt(
                &records,
                session_id,
                cwd,
                self.shared.worktrees.vibe_root(),
            );
        }
        let record = records.get(session_id).ok_or_else(|| {
            CoreError::new(ErrorCode::NotFound, "Vibe Work made no copy for this chat")
        })?;
        let path = find_path(&record.repo_root, &record.branch);
        let misplaced = path
            .as_deref()
            .and_then(|p| placement(p, self.shared.worktrees.vibe_root()));
        Ok(Target {
            session_id: session_id.to_owned(),
            record,
            path,
            misplaced,
        })
    }

    /// Explicit removal can end an idle owning chat, but never interrupts work or another owner.
    async fn session_block(&self, target: &Target) -> Option<String> {
        if target.record.session_deleted {
            return None;
        }
        if self.session_copy_state(&target.session_id).await.0
            == crate::worktrees::SessionCopyState::OtherList
        {
            return Some("This copy belongs to a chat in the other chat list.".to_owned());
        }
        if crate::recovery::working(&self.shared, &target.session_id) {
            return Some("Its chat is still working. Stop it first.".to_owned());
        }
        None
    }

    /// Vibe's probe: `(outcome, holders)`. Only called after the preflight passed.
    async fn vibe_probe(&self, origin: Origin, path: &str) -> Result<(String, u32), CoreError> {
        let reply = self
            .forward(origin, METHOD, json!({"cwd": path, "inspect": true}), None)
            .await?;
        let outcome = reply
            .result
            .get("outcome")
            .and_then(Value::as_str)
            .unwrap_or("kept_error")
            .to_owned();
        let holders = reply
            .result
            .get("holders")
            .and_then(Value::as_u64)
            .and_then(|h| u32::try_from(h).ok())
            .unwrap_or(0);
        Ok((outcome, holders))
    }

    /// The full inspection (lists included) and why a removal is blocked.
    async fn inspect_target(
        &self,
        origin: Origin,
        target: &Target,
    ) -> Result<(Inspection, Option<String>, Option<u32>), CoreError> {
        let scan = self.shared.worktrees.scan_dir()?;
        let (path, branch) = (target.path.clone(), target.record.branch.clone());
        let (found, risky) = blocking(move || -> Result<_, CoreError> {
            let Some(path) = path else {
                return Ok((Inspection::gone(), None));
            };
            let found = vw_worktrees::inspect(&path, Some(&branch), &scan).map_err(core_error)?;
            let risky = if found.exists {
                vw_worktrees::preflight(&path).map_err(core_error)?
            } else {
                None
            };
            Ok((found, risky))
        })
        .await??;
        let mut blocked = if !found.exists {
            Some("The copy's folder is gone; there is nothing to remove.".to_owned())
        } else if let Some(why) = &target.misplaced {
            Some(why.clone())
        } else if let Some(reason) = risky {
            Some(format!(
                "{reason} Remove this copy yourself (git worktree remove)."
            ))
        } else if !found.blockers.is_empty() {
            Some(found.blockers.join(" "))
        } else {
            self.session_block(target).await
        };
        let mut holders = None;
        if blocked.is_none()
            && let Some(path) = &target.path
        {
            let (outcome, held) = self.vibe_probe(origin, &path.display().to_string()).await?;
            holders = Some(held);
            let own_channel = self.shared.channels.has_channel(&target.session_id);
            blocked = match outcome.as_str() {
                "kept_unmanaged" => Some("Vibe did not make this folder (or no longer manages it), so Vibe Work does not remove it.".to_owned()),
                "not_found" => Some("The copy's folder is gone; there is nothing to remove.".to_owned()),
                // Its own session's hold goes when the channel closes (done before a removal).
                "kept_in_use" if !own_channel || held > 1 => Some(format!(
                    "{held} other {} this copy.",
                    if held == 1 { "chat uses" } else { "chats use" }
                )),
                "kept_error" => Some("Vibe could not check this copy.".to_owned()),
                _ => None,
            };
        }
        Ok((found, blocked, holders))
    }

    /// The view of an inspection (the same for every origin).
    fn shape(
        target: &Target,
        found: Inspection,
        blocked: Option<String>,
        holders: Option<u32>,
    ) -> WorktreeInspection {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        WorktreeInspection {
            session_id: target.session_id.clone(),
            path: target.path.as_ref().map(|p| p.display().to_string()),
            exists: found.exists,
            branch: found
                .branch
                .clone()
                .or_else(|| Some(target.record.branch.clone())),
            base: Some(target.record.base_name.clone()),
            file_count: count(found.files.len()),
            unmerged_total: found.unmerged_total,
            build_output: found.build_output,
            stash_count: count(found.stashes.len()),
            branch_plan: plan_branch(&target.record, &found),
            blocked,
            holders,
            fingerprint: found.fingerprint.clone(),
            files: found.files,
            unmerged: found.unmerged,
            stashes: found.stashes,
        }
    }

    /// `worktrees inspect`.
    ///
    /// # Errors
    /// `notFound` (no copy made here), `internal` (git failures: fail closed), Vibe's probe errors.
    pub(crate) async fn worktree_inspect(
        &self,
        origin: Origin,
        session_id: &str,
    ) -> Result<WorktreeInspection, CoreError> {
        let target = self.worktree_target(session_id)?;
        let (found, blocked, holders) = self.inspect_target(origin, &target).await?;
        Ok(Self::shape(&target, found, blocked, holders))
    }

    async fn finish_copy_removal(&self, origin: Origin, target: &Target) -> Result<(), CoreError> {
        // Archive only after the inspected removal was confirmed and completed. Archiving
        // before the dialog lets Vibe 3 reap the folder even when the person cancels.
        if !target.record.session_deleted {
            let params = json!({"sessionId": target.session_id, "archived": true});
            self.forward(origin, "session/archive", params, None)
                .await?;
        }
        let records = self.shared.worktrees.records()?;
        records
            .update(&target.session_id, |r| r.decision = Some(Decision::Removed))
            .map_err(core_error)?;
        self.shared
            .emit(crate::event::CoreEvent::WorktreesChanged {});
        Ok(())
    }

    async fn ensure_unheld_after_close(&self, origin: Origin, path: &str) -> Result<(), CoreError> {
        let (outcome, held) =
            probe_until_unheld(|| self.vibe_probe(origin, path), Duration::from_secs(30)).await?;
        if outcome == "kept_in_use" {
            return Err(CoreError::new(ErrorCode::Denied, held_copy_reason(held)));
        }
        Ok(())
    }

    /// `worktrees remove`.
    ///
    /// # Errors
    /// `denied` (blocked, see the inspection), `stale` (the state differs from `fingerprint`),
    /// `confirmationDeclined`.
    pub(crate) async fn worktree_remove(
        &self,
        origin: Origin,
        session_id: &str,
        fingerprint: &str,
    ) -> Result<RemoveOutcome, CoreError> {
        let _one_at_a_time = self.shared.worktrees.lock.lock().await;
        let target = self.worktree_target(session_id)?;
        let (found, blocked, _) = self.inspect_target(origin, &target).await?;
        if let Some(reason) = blocked {
            return Err(CoreError::new(ErrorCode::Denied, reason));
        }
        if found.fingerprint != fingerprint {
            return Err(CoreError::new(
                ErrorCode::Stale,
                "The copy changed since you looked: check it again before removing it.",
            ));
        }
        let Some(path) = target.path.clone() else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                "the copy's folder is gone",
            ));
        };
        let path_text = path.display().to_string();
        let plan = plan_branch(&target.record, &found);
        let delete_branch = plan == BranchPlan::Deleted;
        let params = json!({"cwd": path_text, "force": true, "deleteBranch": delete_branch, "inspect": false});
        self.shared
            .dialog_texts
            .set(METHOD, &params, removal_sentence(&path_text, &found, &plan));
        let token = self
            .shared
            .gate
            .request_confirmation_as(METHOD, &params, requester(origin))
            .await
            .map_err(|e| {
                let _ = self.shared.dialog_texts.take(METHOD, &params);
                CoreError::from_gate(METHOD, &e)
            })?;
        // Consent may stay open while another process edits the copy. Re-resolve its placement and
        // repeat the full inspection before sending the destructive call.
        let current = self.worktree_target(session_id)?;
        let (after, blocked, _) = self.inspect_target(origin, &current).await?;
        if current.path != target.path || after.fingerprint != fingerprint {
            return Err(CoreError::new(
                ErrorCode::Stale,
                "The copy changed since you looked: check it again before removing it.",
            ));
        }
        if let Some(reason) = blocked {
            return Err(CoreError::new(ErrorCode::Denied, reason));
        }
        // Removal finishes by archiving the chat. Refuse an unrestorable archive before closing
        // its channel or removing any files; inspection and a cancelled confirmation stay unchanged.
        if !target.record.session_deleted {
            crate::session_end::check_archive(
                &self.shared,
                "session/archive",
                &json!({"sessionId":target.session_id,"archived":true}),
            )?;
        }
        self.shared.channels.close(&target.session_id).await;
        self.ensure_unheld_after_close(origin, &path_text).await?;
        // Where the copy is, read while it exists (the empty folder that held it is tidied only if Vibe removed it).
        let copy = crate::worktrees_settle::Copy::of(&path, &target.record.repo_root);
        let reply = self
            .forward(origin, METHOD, params, Some(token.as_str().to_owned()))
            .await?;
        let text = |key: &str| {
            reply
                .result
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let vibe_outcome = text("outcome");
        wait_for_reaping(&path, &reply.result).await;
        let removed = !path.exists()
            && matches!(
                vibe_outcome.as_str(),
                "removed" | "kept_in_use" | "not_found" | "kept_unmanaged"
            );
        if removed {
            crate::worktrees_settle::tidy_after_removal(
                self.shared.worktrees.vibe_root(),
                &vibe_outcome,
                copy.as_ref(),
            );
            self.finish_copy_removal(origin, &target).await?;
        }
        Ok(RemoveOutcome {
            removed,
            branch_deleted: reply.result.get("branchDeleted").and_then(Value::as_bool)
                == Some(true),
            vibe_outcome,
            reasons: reply
                .result
                .get("reasons")
                .and_then(Value::as_array)
                .map(|r| {
                    r.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

#[cfg(test)]
#[path = "worktrees_remove_tests.rs"]
mod tests;

/// A never-run chat can start automatic cleanup when its channel closes. The reaper's
/// lock is not a session holder; wait briefly for that already-started removal, without retrying a write.
async fn wait_for_reaping(path: &Path, reply: &Value) {
    if reply.get("outcome").and_then(Value::as_str) != Some("kept_in_use")
        || reply.get("holders").and_then(Value::as_u64) != Some(0)
    {
        return;
    }
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await;
}

/// The native dialog's sentence for a prepared removal: the folder, what is discarded, the branch outcome.
fn removal_sentence(path: &str, found: &Inspection, plan: &BranchPlan) -> String {
    let branch = found.branch.as_deref().unwrap_or("(detached)");
    let mut text = format!(
        "Remove the copy {} (branch {}).",
        vw_gate::dialog_quote(path),
        vw_gate::dialog_quote(branch),
    );
    let paths: Vec<String> = found.files.iter().map(|f| f.path.clone()).collect();
    if paths.is_empty() {
        text.push_str(" It has no uncommitted changes and no other unsaved files.");
    } else {
        let _ = write!(
            text,
            " The unsaved state of {} file(s) is discarded for good: {}.",
            paths.len(),
            names(&paths)
        );
    }
    if found.build_output > 0 {
        let _ = write!(
            text,
            " {} build output item(s) go with the folder.",
            found.build_output
        );
    }
    match plan {
        BranchPlan::Deleted => {
            text.push_str(" The branch is deleted too (every commit on it is in another branch).");
        }
        BranchPlan::Kept { reason } => {
            let _ = write!(
                text,
                " The branch stays ({}).",
                vw_gate::dialog_line(reason)
            );
        }
    }
    text
}
