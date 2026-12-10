//! The core's command API and its one dispatcher.
//!
//! The UI (over Tauri IPC) and the Debug API are two clients of one API: [`Command`] in,
//! [`CommandResult`] or [`CoreError`] out, [`CoreEvent`]s on a [`CoreSubscription`]. Every command
//! is executed by [`Core::execute`], and every one that reaches Vibe goes through the method gate
//! TypeScript types for the UI are generated from these Rust types (feature
//! `ts`, binary `gen-core-ts`, output `ui/src/protocol/core/`).
//!
//! The core is a separate crate above vw-gate. The gate stays a pure policy crate over a
//! one-method transport; the core adds process
//! supervision, the store and the event pump, which the gate must not depend on. Dependency
//! direction: `app`/`vw-debug-api` -> `vw-core-api` -> `vw-gate` -> `vw-session` -> `vw-rpc` ->
//! `vw-protocol`, with `vw-supervisor` used by the core.
//!
//! Depends on: vw-gate, vw-session, vw-supervisor, vw-rpc, vw-protocol, vw-procmon (process and port
//! monitor), vw-keys (key and vault commands), vw-changes (Changes tab), vw-documents
//! (documents), vw-mistral (dictation audio), vw-preview (preview pane), vw-pages (Project Pages,
//! the File tab's viewer), vw-worktrees (worktree per session), tokio, serde.
//! Called by: vw-debug-api, app, tests.
//! Invariants:
//! - No path to Vibe that bypasses the gate: the core holds the gate and never the raw
//!   connection for requests (the connection is used only to subscribe to notifications).
//! - Every command carries its [`Origin`], logged with every refusal.

// The vault test switch exists only in debug builds made for the private e2e runs. A release build that
// asks for it does not compile, so no shipped binary can carry it (the private release-binary check proves it).
#[cfg(all(feature = "vault-e2e", not(debug_assertions)))]
compile_error!(
    "the vault-e2e feature is for debug test builds only; it must never be in a release build"
);

#[cfg(all(feature = "e2e-script", not(debug_assertions)))]
compile_error!("the e2e-script feature is for debug test builds only");

mod access;
mod agent_access;
pub(crate) mod agent_tools;
mod app_context;
mod app_settings;
mod approval_notice;
mod attachment_save;
mod audio_output;
mod background_output;
mod browser;
mod browser_accounts;
mod browser_auth;
mod browser_capture;
mod browser_clipboard;
mod browser_consent;
mod browser_data;
mod browser_delegation;
mod browser_dialogs;
pub use browser_dialogs::BrowserDialog;
mod browser_delegation_receipts;
mod browser_fill;
mod browser_guard;
mod browser_handover;
mod browser_input_block;
mod browser_local;
mod browser_outcomes;
mod browser_popups;
mod browser_receipt_projection;
mod browser_recording;
mod browser_ref_origins;
mod browser_secret;
mod browser_settings;
mod browser_shields;
mod browser_tab_tools;
mod browser_tabs;
mod browser_upload;
mod browser_view;
pub use browser_settings::{BrowserPreferences, ComposerBrowser};
mod browser_windows;
mod changes;
mod changes_children;
mod changes_effects;
mod changes_facts;
mod changes_ops;
mod changes_repo;
mod changes_slots;
mod changes_view;
mod channels;
mod chrome_control;
mod clock;
mod command;
mod command_pause;
mod command_result;
mod command_secret;
mod command_servers;
mod command_servers_config;
#[cfg(test)]
mod command_servers_race_tests;
mod command_vault_env;
mod date_text;
mod developer_permissions;
mod project_mcp;
mod read_exclusions;
mod receipt_command;
#[cfg(test)]
mod refresh_notice_tests;
#[cfg(test)]
mod release_modules_tests;
pub use chrome_control::{
    BROWSER_PAIRING_DIALOG_METHOD, BrowserProfile, ChatBrowserProfile, ChromeControlConfig,
    ChromeControlRequest, ChromeControlView, ChromeSelection, ChromeSetupView, ChromeShareKind,
    ChromeTab, ChromeWorkView, ProfileState, SafariView,
};
mod command_admission;
mod command_decode;
mod config_file;
pub use config_file::CheckedConfigFile;
mod config_validation;
#[cfg(test)]
mod config_validation_routes_tests;
mod confirmer;
mod connector_consent;
mod connectors;
mod connectors_config;
mod connectors_errors;
mod connectors_project;
mod connectors_view;
mod consent_gate;
mod context_composition;
mod core;
mod core_config;
mod core_viewers;
mod cut_connector;
pub use cut_connector::{CutConnectorAction, CutConnectorReply};
mod cut_install;
pub use cut_install::{CutInstallAction, CutInstallReply};
mod default_access_config;
mod default_model;
mod default_recovery;
mod detached_fields;
mod detached_reads;
mod detached_runtime;
mod dialog_texts;
mod dictation;
mod dispatch;
mod dispatch_call;
mod dispatch_compaction;
mod document_save;
mod documents;
mod documents_view;
pub mod edit_preview;
mod entry_permissions;
mod entry_projects;
mod error;
mod event;
mod explorer;
mod explorer_history;
mod explorer_read;
#[cfg(test)]
mod explorer_tests;
mod explorer_view;
#[cfg(test)]
mod export_contract_tests;
mod export_hooks;
mod export_md;
mod files;
mod files_lookup;
mod files_read;
mod files_saved;
pub mod files_scope;
mod files_view;
mod files_write;
mod fill_grants;
mod folder_access;
mod full_access_alert;
mod git_api;
mod git_browser;
mod git_browser_view;
mod git_browser_watch;
mod git_card;
mod git_cmd;
mod git_discovery;
mod git_draft;
mod git_identity;
mod git_identity_ask;
mod git_pr;
mod git_pr_list;
mod git_publish;
mod git_settings;
mod git_view;
mod guard_refusals;
mod import_setup;
mod import_view;
mod interrupted_send;
mod model_check;
mod model_choices;
mod model_facts;
mod resume_models;
mod saved_documents;
mod turn_start;
pub use guard_refusals::GuardKind;
mod github_reads;
mod github_reads_view;
mod handoff;
mod helper_chat;
pub(crate) mod install_offers;
mod instructions;
mod instructions_refresh;
mod instructions_view;
mod vibe_rules;
pub use github_reads_view::{GithubReadsRequest, GithubReadsStatus, GithubReadsView};
mod keep_awake;
mod knowledge;
mod knowledge_view;
pub use knowledge_view::{KnowledgeKind, KnowledgePlace, KnowledgeRequest, KnowledgeView};
mod keep_awake_view;
pub use keep_awake_view::{KeepAwakeRequest, KeepAwakeStatus, KeepAwakeView};
mod new_chat;
pub(crate) mod paused_tools;
mod paused_tools_commands;
mod paused_tools_gate;
mod paused_tools_view;
pub use browser_guard::LOCAL_NETWORK_DIALOG_METHOD;
pub use new_chat::NEW_CHAT_RESTORE_DIALOG_METHOD;
pub use paused_tools_view::{PausedTool, PausedToolsRequest, PausedToolsView};
mod new_chat_view;
pub use new_chat_view::{NewChatRequest, NewChatView};
#[cfg(test)]
mod keep_awake_tests;
mod key_events;
mod key_replace;
mod mistral_keys;
pub use mistral_keys::{MistralKeyTestView, MistralKeyView};
mod builtin_plugin;
mod keys;
mod left_running;
mod left_running_view;
mod line_comments;
mod line_comments_view;
mod market;
mod market_controls;
mod market_discovery;
mod market_local;
mod market_program;
mod market_project;
mod market_view;
mod mcp_keys;
mod mcp_keys_config;
mod mcp_rows;
mod names;
mod network;
mod network_facts;
mod network_python;
mod network_raw;
mod network_test;
mod network_view;
mod on_demand;
mod one_ask;
mod own_skill_reads;
mod pages;
mod pages_answers;
mod pages_data;
mod pages_look;
mod pages_more;
mod pages_overview;
mod pages_plan;
mod pages_share;
mod pages_view;
mod picture;
mod plan;
mod plan_profile;
mod plugin_approvals;
mod plugin_identity;
mod plugin_refresh;
mod plugin_switches;
mod preview_pick;
mod preview_ports;
mod preview_readiness;
mod preview_view;
mod previews;
mod processes;
mod protected_changes;
mod protected_changes_store;
mod protected_changes_validate;
mod protected_changes_view;
pub use protected_changes_view::{
    ProtectedChangeProblem, ProtectedChangeStatus, ProtectedChangeView, ProtectedFileView,
};

/// The destructive action shown when an agent proposes a change to protected files.
/// These internal methods use the person-only native fallback in the ask service.
#[derive(Clone, Copy)]
pub enum ProtectedFileDialog {
    /// Replace existing file contents.
    Overwrite,
    /// Remove existing files.
    Remove,
    /// Replace some files and remove others.
    OverwriteAndRemove,
}

impl ProtectedFileDialog {
    pub(crate) const fn method(self) -> &'static str {
        match self {
            Self::Overwrite => "vibe-work/protectedFileOverwrite",
            Self::Remove => "vibe-work/protectedFileRemove",
            Self::OverwriteAndRemove => "vibe-work/protectedFileOverwriteAndRemove",
        }
    }

    /// Identify an internal protected-file confirmation for native presentation.
    #[must_use]
    pub fn from_method(method: &str) -> Option<Self> {
        [Self::Overwrite, Self::Remove, Self::OverwriteAndRemove]
            .into_iter()
            .find(|kind| kind.method() == method)
    }
}

mod desktop_chats;
#[cfg(test)]
mod feature_test_core;
mod history_loading;
#[cfg(test)]
mod history_loading_tests;
#[cfg(test)]
mod history_test_vibe;
mod mcp_refresh;
#[cfg(all(test, unix))]
mod mcp_unguarded_tests;
#[cfg(test)]
mod offline_core;
mod own_server;
mod panel_read;
mod panel_view;
mod project_hooks;
mod project_instruction_files;
mod project_instruction_links;
mod project_instruction_ops;
mod project_instructions;
mod project_instructions_view;
mod projects;
mod projects_filing;
mod projects_view;
mod prompt_history;
mod prompt_history_command;
#[cfg(test)]
mod prompt_history_session_tests;
mod provider_errors;
mod pump;
mod queue_edit_locks;
mod queue_return;
mod read_aloud;
mod recovery;
mod recovery_schedules;
mod restore;
mod resync_budget;
mod routing;
mod safety;
mod safety_view;
mod save_file;
mod search;
mod search_agent;
mod search_files;
mod search_fuzzy;
mod search_html;
mod search_index;
mod search_read_rules;
mod search_text;
mod search_view;
mod search_walk;
mod secret_generate;
mod secret_path;
mod secret_replace;
mod secret_scan;
mod secret_scan_cache;
mod secret_scan_format;
#[cfg(test)]
mod secret_scan_tests;
mod secret_scan_view;
mod secret_scan_worker;
mod secret_scrub;
mod secret_uses;
mod secrets;
mod secrets_view;
mod session_delete;
mod session_delete_files;
mod session_end;
mod session_excerpt;
mod session_export;
mod session_folders;
mod session_holder;
mod session_lease;
mod session_listing;
mod session_loops;
mod session_ownership;
mod session_processes;
mod session_readonly;
mod session_tools;
mod session_tools_view;
mod sessions;
#[cfg(test)]
mod simple_stop_tests;
mod skill_times;
mod skills;
mod skills_local;
#[cfg(test)]
mod skills_local_tests;
mod skills_local_view;
mod skills_rows;
mod skills_view;
mod speech;
mod speech_view;
#[cfg(all(test, target_os = "linux"))]
mod stop_spawn_fallback_tests;
mod stop_tree;
#[cfg(test)]
mod stop_tree_tests;
mod stops;
mod stuck;
mod subagents_setting;
mod subscription;
mod switch_apply;
mod temporary;
mod terminal_procmon;
mod terminal_view;
mod terminals;
mod title_guard;
mod tools_list;
mod transport;
mod unsaved_stores;
mod utility_models;
mod vault_scope;
mod vibe_install;
mod vibe_processes;
mod view;
mod voice_prompts;
mod work;
mod work_view;
pub mod working_note;
mod worktrees;
mod worktrees_adopt;
mod worktrees_deleted;
mod worktrees_remove;
mod worktrees_restore;
mod worktrees_settle;
mod worktrees_start;
mod worktrees_view;

#[cfg(feature = "ts")]
pub mod ts;

pub use agent_tools::AgentToolsConfig;
pub use app_settings::{read_app_settings, write_app_settings};
pub use browser_view::{
    BrowserRequest, BrowserResult, BrowserShot, LocalNetworkSite, UnansweredSite,
};
pub use builtin_plugin::BuiltinPlugin;
pub use changes_facts::path_key;
pub use changes_slots::ChangesTestHooks;
pub use changes_view::{
    ChangesMode, ChangesRequest, ChangesResult, ChangesSubagent, ChangesView, FolderSession,
    RevertPrompt, TurnChanges, TurnFile, UndoPreview,
};
pub use command::{Command, CommandResult, Origin};
pub use command_decode::invalid_command;
pub use connectors_view::{
    CatalogLoad, CommandConfigView, CommandEnvInput, CommandEnvView, ConnectorView,
    ConnectorsRequest, ConnectorsResult, ConnectorsView, NewServerSecret, ServerKeyView,
    ServerView, ToolView,
};
pub use core::{Core, CoreConfig, CoreStartError};
pub use core_viewers::for_window_generation;
pub use dictation::SpeechConfig;
pub use documents::DocumentsConfig;
pub use documents_view::{
    DocumentRefusal, DocumentRefusalKind, DocumentSource, DocumentView, DocumentsRequest,
    DocumentsResult, DroppedFile, KeptUnitView, KeptView,
};
pub use error::{CoreError, ErrorCode, RepairTarget};
pub use event::{AlertKind, CoreEvent, SessionChange, SubagentCard};
pub use files_read::{FileKind, FileRead, IMAGE_LIMIT, TEXT_LIMIT, fingerprint, read_file};
pub use files_view::{
    FileChoice, FileContent, FileRefView, FilesRequest, FilesResult, MAX_RESOLVE,
};
pub use git_view::{
    BringPlanView, CommitPlanView, DraftSource, GitIdentitySettings, GitIdentitySource,
    GitLocation, GitRepoView, GitRequest, GitResult, GitSettings, GitStatusView, PrCreatedView,
    PrListView, PrPlanView, PrSource, PrStatusView, PrVia, PreparedKind, PushPlanView,
};
pub use import_view::{ImportDetected, ImportPick, ImportRequest, ImportResult, ImportSummary};
pub use instructions::InstructionsConfig;
pub use instructions_view::{
    InstructionsDoc, InstructionsRequest, InstructionsResult, InstructionsScope,
};
pub use keys::{
    KeyMetadataView, KeyRequest, KeySourceView, KeyStatusView, RateLimitsView, SecretInput,
    VaultChoice, VaultUnlockMethod, VibeKeySource, VibeKeyView,
};
pub use left_running_view::{
    LeftRunningView, ProcessesRequest, ProcessesResult, SessionProcessView,
};
pub use line_comments_view::{
    LineCommentState, LineCommentView, LineCommentsRequest, LineCommentsResult,
};
pub use market::MarketConfig;
pub use market_view::{
    CategoryView, ComponentView, DroppedView, InstallProgress, InstalledView, LocalPluginView,
    MarketEntryView, MarketRequest, MarketResult, MarketView, PluginServerView, ProgramFind,
    ProgramView, SessionPluginView, SkillStateView,
};
/// The native dialog's method name for giving an MCP server a vault secret (the host labels its buttons).
pub use mcp_keys::METHOD as MCP_KEY_DIALOG_METHOD;
pub use network_view::{
    NetworkChanges, NetworkFieldView, NetworkProblem, NetworkRequest, NetworkResult,
    NetworkTestKind, NetworkTestView, NetworkView,
};
pub use pages::PagesSetup;
pub use pages_view::{PagesRequest, PagesResult, ProjectHub};
pub use panel_view::{PanelEditor, PanelFiles, PanelSelection, PanelView};
pub use picture::Picture;
pub use preview_view::{
    BusyOption, BusyPortView, PickTarget, PreviewRequest, PreviewResult, PreviewTarget,
};
pub use previews::PreviewSetup;
pub use project_instructions_view::{
    ProjectInstructionApply, ProjectInstructionFile, ProjectInstructionsRequest,
    ProjectInstructionsResult,
};
pub use projects_view::{ProjectView, ProjectsRequest, ProjectsResult};
pub use resync_budget::{Budget, ResyncBudget};
pub use safety_view::{CustomRuleView, SafetyRequest, SafetyResult, SafetyRuleView};
pub use save_file::SaveDestination;
pub use search_view::{FileHit, IndexStatus, MessageHit, SearchRequest, SearchResult};
pub use secret_scan_view::{
    SecretLeakFinding, SecretLeakName, SecretLeakState, SecretScanRequest, SecretScanSettings,
    SecretScanStatus, SecretScanView,
};
pub use secrets_view::{
    EntryPermissionView, FillGrantView, LoginPassword, LoginView, PasswordOptions,
    ProjectSecretView, SecretUseView, SecretsRequest, SecretsResult, ServerGrantView,
};
pub use session_tools_view::{
    SessionExcerptView, SessionExportView, SessionToolsRequest, SessionToolsResult,
};
pub use skills_local_view::{
    LocalSkillSummary, LocalSkillView, SkillsLocalApplied, SkillsLocalRequest, SkillsLocalResult,
};
pub use skills_view::{
    SkillDetail, SkillIssue, SkillRow, SkillsAction, SkillsRequest, SkillsResult, SkillsView,
};
pub use speech::LANGUAGES;
pub use speech_view::{DictationMode, DictationUpdate, SpeechRequest, SpeechResult, VoiceView};
pub use subscription::CoreSubscription;
pub use terminal_view::{
    TerminalEventView, TerminalOutputView, TerminalRequest, TerminalResult, TerminalStateView,
    TerminalView,
};
/// The vault rule for the Debug API (the table, the native-only dialogs, the refusal word).
pub use vault_scope::{
    ACTS as VAULT_ACTS, AGENT_ONLY_DIALOG_METHODS as VAULT_AGENT_ONLY_DIALOG_METHODS,
    DIALOG_METHODS as VAULT_DIALOG_METHODS, VAULT_USER_ONLY, VAULT_USER_ONLY_MESSAGE, VaultAccess,
    vault_access, vault_act,
};
pub use vibe_install::VibeRequest;
pub use view::{
    AnomalyCountsView, AnomalyRecordView, AnomalyReport, CallbackInfo, ChannelView, ChannelsReport,
    CoreStatus, DeathView, DebugApiFlag, RecoveringView, ServerReport, ServerStatus,
    SessionRowView, SessionSnapshot, StuckView,
};
pub use vw_terminal::{AttachInfo, TerminalConfig, ViewerSink};
pub use work::{WorkConfig, image_costs, library_costs, mime_of, tokens_of};
pub use work_view::{
    ImagesRequest, ImagesResult, LibrariesRequest, LibrariesResult, LibraryDocumentView,
    LibraryFile, LibraryScope, LibrarySourceView, LibraryUploadRefusal, LibraryView, WorkCosts,
};
pub use worktrees_view::{
    BranchPlan, OrphanWorktree, RemoveOutcome, WorktreeInfo, WorktreeInspection, WorktreeOptions,
    WorktreeState, WorktreesRequest, WorktreesResult,
};

/// One-line statement of what this crate is responsible for, exposed so tests and diagnostics
/// can assert which crate they are looking at.
pub const CRATE_ROLE: &str = "core command API and its gated dispatcher";

/// Returns the crate version from Cargo metadata (the workspace version).
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Compile-time identity used to separate tool catalogs between builds of the same version.
#[must_use]
pub fn build_id() -> &'static str {
    env!("VW_TOOL_BUILD_ID")
}

pub use git_browser_view::{
    GitBrowserNode, GitBrowserRequest, GitBrowserResult, GitBrowserSnapshot,
};

pub use explorer_view::{
    ExplorerEntry, ExplorerHit, ExplorerRequest, ExplorerResult, ExplorerVersion,
};

mod ask;
pub use ask::{AskClock, AskGrantsRequest, SystemAskClock};
pub use install_offers::ToolsInstallOffer;
pub use vibe_rules::{RuleRef, VibeRule, VibeRulesRequest};
pub use vw_ask::{Answer, AnsweredBy, Ask, AskRecord, Choice, Outcome, Scope, Surface};

mod command_name;
mod command_origin;

#[cfg(test)]
#[path = "../../../tests/public/fixtures/readonly_package.rs"]
mod readonly_fixture;

#[cfg(feature = "video")]
mod video_history;

#[cfg(feature = "video")]
mod video_projection;

#[cfg(feature = "video")]
mod video_image;

#[cfg(feature = "video")]
mod video_files;

#[cfg(test)]
mod feedback_tests;

#[cfg(test)]
mod feedback_redaction_tests;

mod feedback;
mod feedback_redact;
mod feedback_screenshot;
mod feedback_system;
mod feedback_transport;
mod feedback_view;
pub use feedback_view::{
    FeedbackDraft, FeedbackKind, FeedbackReport, FeedbackRequest, FeedbackScreenshot,
    FeedbackSystem, FeedbackView,
};

#[cfg(test)]
mod queue_abandon_order_tests;
#[cfg(test)]
mod queue_edit_shutdown_tests;
#[cfg(test)]
mod queue_resume_return_race_tests;
#[cfg(test)]
mod queue_settle_tests;
