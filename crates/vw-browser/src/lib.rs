//! The agent-controlled browser: observe →
//! act → receipt on a session's built-in browser (the preview engine), the prompt guard on everything a page
//! says, redaction of secret and user-typed fields, and the per-session Stop and action log the user sees.
//!
//! `login_fill` puts a vault login into a sign-in field after ShellX-style document, origin and form checks; the core holds the
//! vault and the grant.
//!
//! User secret choices stay in a one-use native buffer until the window confirms a vault save; page reads hide
//! key-like text (`js/common.js` `hideKeys`).
//!
//! Depends on: vw-preview (the engine and service), serde, tokio, zeroize. Called by: vw-core-api (the `browser_read` /
//! `browser_act` agent tools and the `browser` command for the UI and the Debug API), tests.
//! Invariants:
//! - Page-derived data is untrusted: parsed as data, capped, and returned under `untrustedPageContent`; nothing in
//!   this crate ever follows page text.
//! - A ref action targets an observed node in the same document; secrets are never typed by the agent (a vault login is
//!   filled by the core, never through `type`).
//! - Every operation is bounded in time (see `driver`).

#[cfg(all(feature = "e2e-script", not(debug_assertions)))]
compile_error!("the consent fixture alias is available only in private debug e2e builds");

mod act;
mod act_effect;
mod act_notes;
mod action_loop;
pub mod annotate;
mod answers;
pub mod capture;
pub mod choice_context;
mod choices;
pub mod consent;
mod consent_driver;
pub mod control;
pub mod delegation;
mod delegation_driver;
pub mod diagnostics;
pub mod dialogs;
pub mod downloads;
mod driver;
pub mod element_inspection;
pub mod extraction;
mod form;
mod frame_wait;
pub mod frames;
pub mod guard;
mod host_action;
mod image_read;
mod inline_output;
mod input_marker;
mod keys;
mod labels;
mod login_fill;
pub mod model;
mod native_focus;
mod navigation_receipt;
pub mod observe;
pub mod output;
mod page;
pub mod playback;
mod point;
mod point_receipt;
mod point_resolve;
mod pointer;
mod postconditions;
mod protected_capture;
pub use protected_capture::protected_shown;
mod read;
pub mod receipt;
pub mod recording;
mod recording_gif;
mod recording_video;
mod refs;
pub mod screenshot_area;
pub mod scripts;
pub mod scroll_motion;
mod scroll_shown;
mod secret_capture;
mod selector;
mod sessions;
pub mod site_storage;
mod subtree;
pub use form::parse_form;
pub mod text;
mod text_paging;
mod upload;
mod visual;
pub mod wait_condition;

pub use act::{
    Action, Covering, DEFAULT_WAIT_MS, KEYS, MAX_TEXT, MAX_UPLOAD_BYTES, MAX_UPLOAD_FILES,
    MAX_WAIT_MS, PageAnswer, Target, UploadFile, parse,
};
pub use action_loop::POST_INPUT_FAILED;
pub use choices::ChoiceCursor;
pub use driver::{
    ActError, Browser, CANCELED_UNCONFIRMED, HEADLINE_KEY, NETWORK_GUARD_ACTIVE, NOTHING_OPEN,
    NavFuture, Navigate, STOPPED, STOPPED_UNCONFIRMED,
};
pub use login_fill::{FillRefusal, FillTarget, LoginRole};
pub use output::filter_agent_output;
pub use read::ReadOptions;
pub use secret_capture::CapturedSecret;
pub use selector::{Selector, SelectorKind};
pub use sessions::{
    ACTIVE_FOR_MS, Actor, BrowserState, LOG_CAP, LogEntry, Outcome, Sessions, now_ms,
};

mod agent_secret;
pub use agent_secret::AgentSecret;
pub use text_paging::TextCursor;

mod color_scheme;
mod viewport;

mod page_scripts;
pub use page_scripts::PAGE_SCRIPT_FAILED;
pub mod protected_origins;
mod script_reach;

mod network;
