//! Rejects outside-tool credentials during agent vault binding and value release.
//! Depends on secret-run bindings, vault metadata and the agent item policy.
use super::{Bound, Job, ProjectSecret, Shared};
use vw_agent_tools::secretspec::RunSpec;

pub(super) fn check_bound(bound: &[Bound]) -> Result<(), String> {
    for binding in bound {
        crate::agent_access::check_item(&binding.secret.id)?;
    }
    Ok(())
}

impl Job {
    pub(super) fn check_scope(&self) -> Result<(), String> {
        check_bound(&self.bound)
    }
}

/// Checks the raw id before touching the vault, then resolves names against the same metadata
/// that command admission uses. A renamed entry still has its original id.
pub(super) async fn checked_secrets(
    shared: &Shared,
    spec: &RunSpec,
) -> Result<Vec<ProjectSecret>, String> {
    for binding in &spec.bindings {
        crate::agent_access::check_item(&binding.secret)?;
    }
    let secrets = super::secrets(shared).await?;
    for binding in &spec.bindings {
        if let Some(secret) = super::find_secret(&secrets, &binding.secret) {
            crate::agent_access::check_item(&secret.id)?;
        }
    }
    Ok(secrets)
}

/// Checks command inputs before the output-save card.
pub(crate) async fn check_inputs(shared: &Shared, spec: &RunSpec) -> Result<(), String> {
    if !spec.bindings.is_empty() {
        checked_secrets(shared, spec).await?;
    }
    Ok(())
}
