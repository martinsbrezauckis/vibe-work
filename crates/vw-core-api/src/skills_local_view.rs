//! Typed personal and project local-skill requests for the window and Debug API.
//! Depends on serde; the handler validates Vibe's generated protocol replies before projecting them.
//! Called by the core dispatcher and generated TypeScript client.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// An app-owned local-skill operation for the window or Debug API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SkillsLocalRequest {
    /// List the skills in one scope and the names reserved by the merged catalog.
    List {
        /// A known project folder, or no folder for personal skills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        project_root: Option<String>,
    },
    /// Read one skill folder before opening its editor.
    Read {
        /// The folder name of the skill.
        name: String,
        /// A known project folder, or no folder for personal skills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        project_root: Option<String>,
    },
    /// Create a skill or save a versioned edit.
    Write {
        /// The folder name of the skill.
        name: String,
        /// The skill description shown in lists.
        description: String,
        /// The instruction body without front matter.
        body: String,
        /// Every readable support file, retained byte for byte on edit.
        assets: BTreeMap<String, String>,
        /// The version read before an edit; absent for a new skill.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        expected_version: Option<String>,
        /// A known project folder, or no folder for personal skills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        project_root: Option<String>,
    },
    /// Change whether Vibe offers one local skill.
    SetEnabled {
        /// The folder name of the skill.
        name: String,
        /// Whether the skill should be offered.
        enabled: bool,
        /// A known project folder, or no folder for personal skills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        project_root: Option<String>,
    },
    /// Delete one skill folder after a native confirmation.
    Delete {
        /// The folder name of the skill.
        name: String,
        /// A known project folder, or no folder for personal skills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        project_root: Option<String>,
    },
}

/// The summary fields Vibe supplies on local list, without a scope claim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct LocalSkillSummary {
    /// The skill's folder name.
    pub name: String,
    /// The name declared in its front matter.
    pub skill_name: String,
    /// The skill's list description.
    pub description: String,
    /// The folder path returned by Vibe.
    pub path: String,
    /// Whether Vibe currently offers the skill.
    pub enabled: bool,
    /// Whether Vibe's settings lock its enabled state.
    pub locked: bool,
}

/// The complete editable Vibe view, with support files retained as read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct LocalSkillView {
    /// The skill's folder name.
    pub name: String,
    /// The name declared in its front matter.
    pub skill_name: String,
    /// The description declared in its front matter.
    pub description: String,
    /// The instruction body without front matter.
    pub body: String,
    /// Readable support files keyed by relative path.
    pub assets: BTreeMap<String, String>,
    /// Support paths Vibe could not show in the editor.
    pub skipped_paths: Vec<String>,
    /// The folder path returned by Vibe.
    pub path: String,
    /// Vibe's version for optimistic edits.
    pub version: String,
    /// Whether Vibe currently offers the skill.
    pub enabled: bool,
    /// Whether Vibe's settings lock its enabled state.
    pub locked: bool,
}

/// Open chats affected by one changed skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SkillsLocalApplied {
    /// Open chats reloaded or closed to pick up the change.
    pub reopened: u32,
    /// Busy chats scheduled to close when quiet.
    pub waiting: u32,
}

/// The closed result shape returned by an app-owned local-skill operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SkillsLocalResult {
    /// One scope's own skills and merged reserved names.
    List {
        /// Own skill rows validated against the requested scope.
        skills: Vec<LocalSkillSummary>,
        /// Names already offered by the merged catalog.
        reserved_names: Vec<String>,
    },
    /// A complete skill view, optionally with mutation and load status.
    Skill {
        /// The skill as Vibe read it after the operation.
        skill: LocalSkillView,
        /// Effects on open chats after a successful mutation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        applied: Option<SkillsLocalApplied>,
        /// Whether the saved folder is Vibe's active copy of its declared name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        loaded: Option<bool>,
        /// Why load status could not be checked after the save.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        load_note: Option<String>,
    },
    /// A deleted skill and its effects on open chats.
    Deleted {
        /// The deleted folder name.
        name: String,
        /// Effects on open chats after deletion.
        applied: SkillsLocalApplied,
    },
}
