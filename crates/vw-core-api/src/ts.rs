//! TypeScript bindings of the core API for the UI (`ui/src/protocol/core/{index,sessions,status,terminal,keys,instructions,changes,documents,speech,preview,connectors,market,worktrees,files,work,events}.ts`), rendered by
//! `ts-rs` from the Rust types so the two can never drift (the drift check in
//! `scripts/public/check.sh` regenerates and compares).
//!
//! Depends on: `ts-rs` (feature `ts`), every public API type. Called by: the `gen-core-ts`
//! binary.
//! Invariant: every type that appears in a `Command`, `CommandResult`, `CoreEvent` or `CoreError`
//! is declared in the output; a missing one fails the UI typecheck.

use ts_rs::{Config, TS};

mod declarations;
use declarations::{
    callbacks_decls, changes_decls, connectors_decls, core_decls, documents_decls, errors_decls,
    events_decls, files_decls, git_browser_decls, git_request_decls, instructions_decls,
    keys_decls, market_decls, push_decls, secrets_decls, sessions_decls, speech_decls,
    status_decls, terminal_decls, trim_decl_lines, vibe_decls, work_decls, worktrees_decls,
};

mod feedback;
mod git;
mod network;
mod new_chat;
use git::git_decls;
use network::network_decls;

mod pages;
mod preview;
mod skills;
use pages::{handbook_decls, pages_decls, projects_decls};
use preview::{browser_decls, preview_decls, proposal_decls};

/// The outer git loop, in its own module for the same size reason.
/// The submodules that also import `SecretInput` from `keys.ts`: `secrets.ts` and `connectors.ts`
/// (a key server's new secret).
fn keys_importing_modules(
    header: &str,
    secrets: &[String],
    core: &[String],
    cfg: &Config,
) -> [(String, String); 2] {
    let keys = keys_decls(cfg);
    let connectors = connectors_decls(cfg);
    let module = |decls: &[String], file: &str| {
        (
            format!("{file}.ts"),
            add_import(&submodule(header, decls, core), decls, &keys, "keys"),
        )
    };
    [
        module(secrets, "secrets"),
        module(&connectors, "connectors"),
    ]
}

/// The type name a `decl` declares (`type Name = ...`).
fn declared_name(decl: &str) -> &str {
    decl.trim_start_matches("type ")
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or("")
}

/// True when `text` mentions `name` as a whole word.
fn mentions(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        !word(before) && !word(after)
    })
}

/// `text` without its `/* ... */` comments (the generated doc comments).
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start..].find("*/") {
            Some(end) => rest = &rest[start + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// `import type { ... } from "./<module>";` for the names of `decls` that `body` uses.
fn imports(body: &str, decls: &[String], module: &str) -> String {
    // names that only appear in doc comments are not imports (TypeScript refuses unused ones).
    let code = without_comments(body);
    let used: Vec<&str> = decls
        .iter()
        .map(|d| declared_name(d))
        .filter(|name| mentions(&code, name))
        .collect();
    if used.is_empty() {
        String::new()
    } else {
        format!(
            "import type {{ {} }} from \"./{module}\";\n",
            used.join(", ")
        )
    }
}

/// A submodule that also uses types of one sibling module (`pages.ts` uses `Rect` from `preview.ts`; `preview.ts`
/// uses `Picked` from `pages.ts`).
fn submodule_with(
    header: &str,
    decls: &[String],
    core: &[String],
    sibling: &[String],
    name: &str,
) -> String {
    add_import(&submodule(header, decls, core), decls, sibling, name)
}

/// `text` (a submodule built from `decls`) with an import of what it uses from the sibling module `name`.
fn add_import(text: &str, decls: &[String], sibling: &[String], name: &str) -> String {
    let mut body = String::new();
    push_decls(&mut body, decls);
    let import = imports(&body, sibling, name);
    if import.is_empty() {
        return text.to_owned();
    }
    match text.find("\nexport ") {
        Some(at) => format!("{}{import}{}", &text[..=at], &text[at + 1..]),
        None => format!("{text}{import}"),
    }
}

/// A submodule: header, its imports from `index` (`JsonValue`, core types), its declarations.
fn submodule(header: &str, decls: &[String], core: &[String]) -> String {
    let mut body = String::new();
    push_decls(&mut body, decls);
    let mut from_index = core.to_vec();
    // `JsonValue` is declared by hand in index.ts; a stand-in declaration lets `imports` find it.
    from_index.push("type JsonValue = never".to_owned());
    let mut out = String::from(header);
    let import = imports(&body, &from_index, "index");
    if !import.is_empty() {
        out.push('\n');
        out.push_str(&import);
    }
    out.push_str(&body);
    out
}

/// `events.ts` (`CoreEvent`): it uses types of many modules, one import line per sibling module it uses.
fn events_module(
    header: &str,
    events: &[String],
    core: &[String],
    siblings: &[(&[String], &str)],
) -> String {
    siblings
        .iter()
        .filter(|(_, module)| *module != "events")
        .fold(submodule(header, events, core), |text, (decls, module)| {
            add_import(&text, events, decls, module)
        })
}

/// `index.ts`: the header, `JsonValue`, an import of what the core declarations use from each sibling module, a
/// re-export of every sibling module, then the core declarations.
fn index_module(header: &str, core: &[String], siblings: &[(&[String], &str)]) -> String {
    use std::fmt::Write as _;
    let mut body = String::new();
    push_decls(&mut body, core);
    let body = body.as_str();
    let mut index = String::from(header);
    index.push_str(
        "/** Any JSON value (Vibe structures the core passes through untyped). */\n\
         export type JsonValue = number | string | boolean | Array<JsonValue> | { [key in string]?: JsonValue } | null;\n\n",
    );
    for (decls, module) in siblings {
        index.push_str(&imports(body, decls, module));
    }
    for (_, module) in siblings {
        let _ = writeln!(index, "export type * from \"./{module}\";");
    }
    index.push_str(body);
    index
}
/// The generated modules as `(file name, text)`: `index.ts` (the command API, `JsonValue`, and
/// re-exports of the other modules), `status.ts` (status and diagnostics views) and `terminal.ts`
/// (terminal types), `keys.ts`, `vibe.ts`, `instructions.ts`, `changes.ts`, `documents.ts`,
/// `speech.ts`, `preview.ts`, `projects.ts`, `files.ts`, `handbook.ts`, `git.ts`, `network.ts`,
/// `git_request.ts`, `market.ts`, `work.ts`, `sessions.ts` (session list and tools),
/// `events.ts` (`CoreEvent`), `errors.ts` (`CoreError`, `ErrorCode`, `AlertKind`), and `secrets.ts` (project secrets and
/// safety reminders).
/// Each file stays under the 800-line limit.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn typescript_modules(header: &str) -> Vec<(String, String)> {
    let cfg = Config::default();
    let core = core_decls(&cfg);
    // Shared by skills and marketplace; keep the command index within its size limit.
    let tools_install = vec![crate::ToolsInstallOffer::decl(&cfg)];
    let sessions = sessions_decls(&cfg);
    let status = status_decls(&cfg);
    let changes = changes_decls(&cfg);
    let preview = preview_decls(&cfg);
    let browser = browser_decls(&cfg);
    let pages = pages_decls(&cfg);
    let handbook = handbook_decls(&cfg);
    let worktrees = worktrees_decls(&cfg);
    let files = files_decls(&cfg);
    let git_request = git_request_decls(&cfg);
    let git = git_decls(&cfg);
    let events = events_decls(&cfg);
    let secrets = secrets_decls(&cfg);
    let errors = errors_decls(&cfg);
    // Plain modules: only `index` imports from them (their declarations are used nowhere else).
    let plain = [
        (proposal_decls(&cfg), "proposals"),
        (terminal_decls(&cfg), "terminal"),
        (keys_decls(&cfg), "keys"),
        (callbacks_decls(&cfg), "callbacks"),
        (instructions_decls(&cfg), "instructions"),
        (documents_decls(&cfg), "documents"),
        (speech_decls(&cfg), "speech"),
        (connectors_decls(&cfg), "connectors"),
        (market_decls(&cfg), "market"),
        (skills::decls(&cfg), "skills"),
        (network_decls(&cfg), "network"),
        (projects_decls(&cfg), "projects"),
        (vibe_decls(&cfg), "vibe"),
        (git.clone(), "git"),
        (git_browser_decls(&cfg), "git_browser"),
        (work_decls(&cfg), "work"),
        (crate::github_reads_view::declarations(&cfg), "github_reads"),
        (
            vec![
                vw_ask::Requester::decl(&cfg),
                crate::Ask::decl(&cfg),
                crate::AskRecord::decl(&cfg),
                crate::Outcome::decl(&cfg),
                crate::Choice::decl(&cfg),
                crate::AnsweredBy::decl(&cfg),
                crate::Scope::decl(&cfg),
                crate::Surface::decl(&cfg),
                crate::AskGrantsRequest::decl(&cfg),
                vw_ask::SessionGrant::decl(&cfg),
                vw_ask::GrantPermission::decl(&cfg),
                vw_ask::CoversPart::decl(&cfg),
                vw_ask::GrantOffer::decl(&cfg),
                crate::VibeRulesRequest::decl(&cfg),
                crate::RuleRef::decl(&cfg),
                crate::VibeRule::decl(&cfg),
            ]
            .into_iter()
            .chain(crate::chrome_control::declarations(&cfg))
            .map(|decl| trim_decl_lines(&decl))
            .collect(),
            "ask",
        ),
        (
            vec![
                crate::KeepAwakeStatus::decl(&cfg),
                crate::KeepAwakeView::decl(&cfg),
                crate::KeepAwakeRequest::decl(&cfg),
            ],
            "keep_awake",
        ),
        (
            vec![
                crate::PausedTool::decl(&cfg),
                crate::PausedToolsView::decl(&cfg),
                crate::PausedToolsRequest::decl(&cfg),
            ],
            "paused_tools",
        ),
        (crate::knowledge_view::declarations(&cfg), "knowledge"),
        (new_chat::decls(&cfg), "new_chat"),
        (feedback::decls(&cfg), "feedback"),
        (
            vec![
                crate::SecretScanSettings::decl(&cfg),
                crate::SecretScanRequest::decl(&cfg),
                crate::SecretScanStatus::decl(&cfg),
                crate::SecretLeakName::decl(&cfg),
                crate::SecretLeakState::decl(&cfg),
                crate::SecretLeakFinding::decl(&cfg),
                crate::SecretScanView::decl(&cfg),
            ]
            .into_iter()
            .map(|decl| trim_decl_lines(&decl))
            .collect(),
            "secret_scan",
        ),
    ];
    let mut siblings: Vec<(&[String], &str)> = vec![
        (&sessions, "sessions"),
        (&status, "status"),
        (&changes, "changes"),
        (&preview, "preview"),
        (&browser, "browser"),
        (&pages, "pages"),
        (&handbook, "handbook"),
        (&worktrees, "worktrees"),
        (&files, "files"),
        (&events, "events"),
        (&secrets, "secrets"),
        (&git_request, "git_request"),
        (&errors, "errors"),
        (&tools_install, "tools_install"),
    ];
    siblings.extend(
        plain
            .iter()
            .map(|(decls, module)| (decls.as_slice(), *module)),
    );
    // Modules that also import from a sibling module are built by hand; every other sibling is a plain submodule
    // that imports only from `index`, keeping this function within clippy's line limit as modules are added.
    let mut modules = vec![
        (
            "tools_install.ts".to_owned(),
            submodule(header, &tools_install, &core),
        ),
        (
            "changes.ts".to_owned(),
            submodule_with(header, &changes, &core, &git, "git"),
        ),
        (
            "index.ts".to_owned(),
            index_module(header, &core, &siblings),
        ),
        (
            "sessions.ts".to_owned(),
            submodule_with(header, &sessions, &core, &status, "status"),
        ),
        (
            "errors.ts".to_owned(),
            submodule_with(header, &errors, &core, &preview, "preview"),
        ),
        (
            "preview.ts".to_owned(),
            submodule_with(header, &preview, &core, &pages, "pages"),
        ),
        (
            "browser.ts".to_owned(),
            submodule_with(header, &browser, &core, &preview, "preview"),
        ),
        (
            "pages.ts".to_owned(),
            add_import(
                &submodule_with(header, &pages, &core, &preview, "preview"),
                &pages,
                &handbook,
                "handbook",
            ),
        ),
        (
            "handbook.ts".to_owned(),
            submodule_with(header, &handbook, &core, &pages, "pages"),
        ),
        (
            "worktrees.ts".to_owned(),
            add_import(
                &submodule_with(header, &worktrees, &core, &changes, "changes"),
                &worktrees,
                &sessions,
                "sessions",
            ),
        ),
        (
            "files.ts".to_owned(),
            add_import(
                &submodule_with(header, &files, &core, &pages, "pages"),
                &files,
                &preview,
                "preview",
            ),
        ),
        (
            "events.ts".to_owned(),
            events_module(header, &events, &core, &siblings),
        ),
        (
            "git_request.ts".to_owned(),
            submodule_with(header, &git_request, &core, &git, "git"),
        ),
        (
            "git_browser.ts".to_owned(),
            add_import(
                &submodule_with(header, &git_browser_decls(&cfg), &core, &git, "git"),
                &git_browser_decls(&cfg),
                &changes,
                "changes",
            ),
        ),
    ];
    modules.extend(keys_importing_modules(header, &secrets, &core, &cfg));
    for (decls, module) in &siblings {
        let name = format!("{module}.ts");
        if modules.iter().all(|(built, _)| *built != name) {
            modules.push((
                name,
                add_import(
                    &submodule_with(header, decls, &core, &browser, "browser"),
                    decls,
                    &tools_install,
                    "tools_install",
                ),
            ));
        }
    }
    modules
}
