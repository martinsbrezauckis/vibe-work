//! Vault fill: `browser_act {action: "fill", ref, login}` puts a vault login into a sign-in field of the session's
//! built-in browser. The agent names the field (a ref of its latest read) and the login (its name, as `secret_list`
//! shows it); it may see the user name, never the password. Adapted from ShellX's vault fill
//! design, the order is strict: every check first, then the grant, then the password, then the write.
//!
//! Order: (1) vw-browser `fill_check` (Stop, the Lan rule, a current host-held observation listing the ref as a
//! password or user-name field, a secure page, a form that submits only to the page's origin, then the same checks in
//! the page): no vault access at all; (2) the login lookup (metadata) and "this login is for this site"; (3) a user
//! name goes in without a grant (it is not a secret); a password needs an active "always for this site" grant (read
//! now) or the native dialog (Allow once / Always for this site / Don't allow); (4) an "always" grant is read again
//! right before the password; (5) `KeyService::login_password` (counted, registered as a stored secret); (6) a fresh
//! grant check and the per-site effect lane before `fill_write` (the page script repeats every check in the same call
//! that writes). Revoke shares the lane and waits for an admitted effect or refuses success if it is unconfirmed.
//!
//! Who decides: only the native dialog. Its method is in `vault_scope::DIALOG_METHODS` (the confirmer reads it), so a Debug API
//! request (on the vault the Debug API has the agent's rights) gets the same dialog and never an automatic
//! answer; no client can send an "always".
//!
//! Depends on: vw-browser (`fill_check`, `fill_write`), vw-keys (logins), vw-vault (`login::fits`), vw-gate (dialog),
//! `fill_grants`, `secret_uses` (the use log). Called by: `agent_tools/browser_tools` (the agent), `browser` (the
//! `browser` command's `act` for the window and the Debug API).
//! Invariants: the password is never in an answer, an error, a log line, the action log or the use log; a refused
//! check never reaches the vault (`KeyService::login_counts` proves it in the tests).

use serde_json::{Value, json};
use vw_browser::{Actor, Browser, FillRefusal, FillTarget, LoginRole};
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer, Requester};
use vw_keys::Login;

use std::sync::Arc;

use vw_preview::PortOwner;

use crate::core::Shared;
use crate::fill_grants;
use crate::preview_ports::{port_owner, session_ports};
use crate::secrets_view::SecretUseView;

/// The dialog's method name (native dialog only: the confirmer never answers it for the Debug API).
pub(crate) const METHOD: &str = "vibe-work/fillLogin";
/// The dialog's "always" button.
pub(crate) const ALWAYS_LABEL: &str = "Always for this site";
const WITHDRAWN: &str = "the user withdrew vault access for this site";

/// One fill as the agent (or the Debug API) asked for it.
struct Wanted {
    reference: String,
    login: String,
}

fn parse(args: &Value) -> Result<Wanted, String> {
    let object = args.as_object().ok_or("fill takes {ref, login}")?;
    if let Some(other) = object
        .keys()
        .find(|k| !matches!(k.as_str(), "action" | "ref" | "login" | "target"))
    {
        return Err(format!(
            "fill takes only ref and login (not '{}')",
            other.chars().take(20).collect::<String>()
        ));
    }
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    Ok(Wanted {
        reference: text("ref").ok_or("fill needs ref: the field's ref from browser_read")?,
        login: text("login")
            .ok_or("fill needs login: the login's name as secret_list shows it under logins")?,
    })
}

fn refused(check: &str, text: &str) -> String {
    format!("not filled ({check}): {text}")
}

/// The login named `wanted` (name, id, site or host) among those that fit the page's host.
fn pick<'a>(logins: &'a [Login], wanted: &str, target: &FillTarget) -> Result<&'a Login, String> {
    let w = wanted.to_lowercase();
    let named: Vec<&Login> = logins
        .iter()
        .filter(|l| {
            l.name.to_lowercase() == w
                || l.id == wanted
                || l.origin.eq_ignore_ascii_case(wanted)
                || l.host == w
        })
        .collect();
    let fitting: Vec<&Login> = named
        .iter()
        .copied()
        .filter(|l| vw_vault::login::fits(l, &target.origin))
        .collect();
    match (named.len(), fitting.as_slice()) {
        (_, [one]) => Ok(one),
        (0, _) => Err(missing_login(wanted)),
        (_, []) => Err(refused(
            "login",
            &format!(
                "the login '{}' is for {}, not for this page ({}): a login is filled only on its own site",
                named[0].name, named[0].origin, target.origin
            ),
        )),
        (_, _) => Err(refused(
            "login",
            "more than one login with that name fits this site: use the login's id from secret_list",
        )),
    }
}

fn missing_login(wanted: &str) -> String {
    refused(
        "login",
        &format!(
            "no login named '{}' in the user's vault (secret_list shows the logins): ask the user to add it in Settings > Project secrets",
            wanted.chars().take(60).collect::<String>()
        ),
    )
}

/// The dialog: the session, the site, the login's name and user name, the field; never the password. `local` (a page
/// on this computer): who listens on its port, and no "always" button (any local program, the
/// agent's own servers included, can listen on a loopback port, so the user decides every time).
fn consent(
    title: &str,
    target: &FillTarget,
    login: &Login,
    requester: Requester,
    local: Option<&str>,
) -> ConfirmationRequest {
    // "Always" only for the agent on a web site: never on this computer, never for a Debug API request (the
    // Debug API has the agent's rights on the vault and never creates a permission, even through the user's button).
    let offer_always = local.is_none() && requester != Requester::DebugApi;
    ConfirmationRequest {
        method: METHOD.to_owned(),
        requester,
        summary: format!(
            "The agent of the chat {} wants to sign in on {} with your saved login {}{}: Vibe Work puts the \
             password into the field {} on that page. The agent never sees the password.{}",
            vw_gate::dialog_chat_quote(title),
            vw_gate::dialog_quote(&target.origin),
            vw_gate::dialog_quote(&login.name),
            if login.username.is_empty() {
                String::new()
            } else {
                format!(" (user {})", vw_gate::dialog_quote(&login.username))
            },
            vw_gate::dialog_quote(&target.label),
            local.map_or_else(String::new, |holder| format!(
                " This page is on this computer; its port is held by {}. Allow it only if that is the app you are \
                 testing (you are asked every time here).",
                vw_gate::dialog_quote(holder)
            )),
        ),
        params: json!({
            "site": target.origin,
            "login": login.name,
            "username": login.username,
            "field": target.label,
            "portHeldBy": local,
        }),
        always: offer_always.then(|| ALWAYS_LABEL.to_owned()),
    }
}

/// Runs one fill (module docs) and answers `{ok, Outcome, field, login, site}`.
///
/// # Errors
/// A plain-text refusal naming the failed check (`not filled (<check>): ...`), never the password.
#[allow(
    clippy::too_many_lines,
    reason = "fill validation and final permission checks are one ordered flow"
)]
pub(crate) async fn fill(
    shared: &Arc<Shared>,
    driver: &Browser,
    session_id: &str,
    args: &Value,
    by: Actor,
    requester: Requester,
) -> Result<Value, String> {
    prepare(shared, driver, session_id, args, by, requester)
        .await?
        .await
}

#[allow(
    clippy::too_many_lines,
    reason = "ordered validation, consent, then deferred write"
)]
pub(crate) async fn prepare(
    shared: &Arc<Shared>,
    driver: &Browser,
    session_id: &str,
    args: &Value,
    by: Actor,
    requester: Requester,
) -> Result<crate::ask::tool_calls::receipts::Execution, String> {
    crate::agent_access::check_for(shared, METHOD, session_id)?;
    let owner = crate::previews::hub(shared)
        .map_err(|error| error.message)?
        .service
        .owner_session_id(session_id)
        .ok_or_else(|| "browser page has no owning chat".to_owned())?;
    let wanted = parse(args)?;
    // (1) every check before the vault is touched.
    let target = driver
        .fill_check(session_id, &wanted.reference, by)
        .await
        .map_err(|e| note(driver, session_id, by, &wanted.reference, &e))?;
    let record = |text: &str| driver.fill_refused(session_id, by, &wanted.reference, text);
    let authorized = authorize(shared, &owner, &wanted.login, &target, requester, &record).await?;
    let shared = Arc::downgrade(shared);
    let session_id = session_id.to_owned();
    Ok(Box::pin(async move {
        let shared = shared.upgrade().ok_or("Vibe Work closed.")?;
        let driver = crate::browser::browser(&shared).map_err(|e| e.message)?;
        let session_id = session_id.as_str();
        let writer = BrowserLoginWriter {
            driver,
            session_id,
            by,
            #[cfg(test)]
            pause_before_effect: None,
        };
        let record = |text: &str| driver.fill_refused(session_id, by, &wanted.reference, text);
        // Consent can outlive the observed field. Check it without a value before reading the password.
        let current = driver
            .fill_check(session_id, &wanted.reference, by)
            .await
            .map_err(|e| note(driver, session_id, by, &wanted.reference, &e))?;
        if current != target {
            let refusal = vw_browser::FillRefusal {
                check: "observation",
                text: format!(
                    "ref {} is not on the page any more: call browser_read again",
                    wanted.reference
                ),
            };
            return Err(note(driver, session_id, by, &wanted.reference, &refusal));
        }
        authorized
            .write(&shared, &target, &writer, &record)
            .await
            .map(|filled| filled.summary)
    }))
}

/// A browser-specific write repeats the target checks without returning the password.
pub(crate) trait LoginWriter: Sync {
    fn write(
        &self,
        target: &FillTarget,
        login: &Login,
        value: &str,
        effect: &FillEffect<'_>,
    ) -> impl std::future::Future<Output = Result<Value, String>> + Send;
}

/// A writer enters this lane immediately before its page effect, after any asynchronous setup.
/// The held permit keeps a revoke from reporting success until the effect has finished.
pub(crate) struct FillEffect<'a> {
    shared: &'a Shared,
    login_id: &'a str,
    origin: &'a str,
    decision: &'static str,
    decided_ms: i64,
}

impl FillEffect<'_> {
    pub(crate) fn new<'a>(
        shared: &'a Shared,
        login_id: &'a str,
        origin: &'a str,
        decision: &'static str,
        decided_ms: i64,
    ) -> FillEffect<'a> {
        FillEffect {
            shared,
            login_id,
            origin,
            decision,
            decided_ms,
        }
    }

    async fn withdrawn(&self) -> bool {
        match self.decision {
            "grant" | "allowedAlways" => {
                !fill_grants::holds(self.shared, self.login_id, self.origin).await
                    || fill_grants::revoked_during(
                        self.shared,
                        self.login_id,
                        self.origin,
                        self.decided_ms,
                    )
                    .await
            }
            "allowedOnce" => {
                fill_grants::revoked_during(
                    self.shared,
                    self.login_id,
                    self.origin,
                    self.decided_ms,
                )
                .await
            }
            _ => false,
        }
    }

    pub(crate) async fn enter(&self) -> Result<fill_grants::EffectPermit, String> {
        let id = vw_vault::fill_grant::id_for(self.login_id, self.origin);
        let permit = self.shared.fill_effects.enter(&id).await;
        if permit.unconfirmed() {
            return Err(refused(
                "grant",
                "a previous browser fill has not been confirmed; close its tab and restart Vibe Work",
            ));
        }
        if self.withdrawn().await {
            return Err(refused("grant", WITHDRAWN));
        }
        Ok(permit)
    }
}
struct BrowserLoginWriter<'a> {
    driver: &'a Browser,
    session_id: &'a str,
    by: Actor,
    #[cfg(test)]
    pause_before_effect: Option<Arc<WriterPause>>,
}

#[cfg(test)]
struct WriterPause {
    reached: tokio::sync::watch::Sender<bool>,
    resume: tokio::sync::watch::Receiver<bool>,
}
impl LoginWriter for BrowserLoginWriter<'_> {
    async fn write(
        &self,
        target: &FillTarget,
        _login: &Login,
        value: &str,
        effect: &FillEffect<'_>,
    ) -> Result<Value, String> {
        #[cfg(test)]
        if let Some(pause) = &self.pause_before_effect {
            pause.reached.send_replace(true);
            let mut resume = pause.resume.clone();
            resume
                .wait_for(|ready| *ready)
                .await
                .map_err(|_| "fill interrupted")?;
        }
        let mut permit = effect.enter().await?;
        permit.dispatched();
        let result = self
            .driver
            .fill_write(self.session_id, target, value, self.by)
            .await;
        if result.is_ok() {
            permit.settled();
        }
        result.map_err(|e| refused(e.check, &e.text))?;
        Ok(Value::Null)
    }
}
pub(crate) struct FilledLogin {
    pub receipt: Value,
    pub summary: Value,
}

/// Records a refusal in the route's own action log (the built-in browser's); the Chrome route has none.
type Record<'a> = dyn Fn(&str) + Sync + 'a;

/// Steps (2) to (4), done: the login, the policy read for it and the user's decision. The write re-reads the policy.
struct Authorized {
    owner: String,
    project: crate::entry_permissions::Identity,
    policy: crate::entry_permissions::Policy,
    login: Login,
    decision: &'static str,
    /// When the decision was taken: a revoke of this login's grant on the site at or after it refuses the write.
    decided_ms: i64,
}

/// Steps (2) to (4) for both browser routes: the login, its entry policy, and the grant or the native dialog.
async fn authorize(
    shared: &Arc<Shared>,
    owner: &str,
    wanted: &str,
    target: &FillTarget,
    requester: Requester,
    record: &Record<'_>,
) -> Result<Authorized, String> {
    let fail = |check: &'static str, text: String| {
        record(&text);
        refused(check, &text)
    };
    // (2) the login.
    let keys = shared.config.keys.as_ref().ok_or_else(|| {
        fail(
            "vault",
            vw_vocabulary::texts::AGENT_VAULT_MISSING.to_owned(),
        )
    })?;
    let folders =
        crate::agent_tools::session::folders(shared, owner).map_err(|e| fail("project", e))?;
    let project = crate::agent_tools::permission_project_of(shared, owner, &folders)
        .map_err(|e| fail("project", e))?;
    let logins = crate::agent_tools::visible_logins(shared, &project)
        .await
        .map_err(|e| fail("vault", e))?;
    let login = pick(&logins, wanted, target).inspect_err(|text| record(text))?;
    let policy = project.policy(keys, &login.id).await.map_err(|_| {
        fail(
            "permission",
            "the entry permission could not be checked".to_owned(),
        )
    })?;
    if policy.permission == vw_keys::EntryPermission::Never {
        return Err(missing_login(wanted));
    }
    if target.role == LoginRole::Username && login.username.is_empty() {
        return Err(fail("login", "this login has no user name".to_owned()));
    }
    if target.role != LoginRole::Username && !login.has_password {
        return Err(fail("login", "this login has no password".to_owned()));
    }
    // (3) + (4) the grant, or the user's answer.
    let decided_ms = fill_grants::now_ms();
    let decision = if target.role == LoginRole::Username {
        "username"
    } else {
        decide(
            shared,
            owner,
            target,
            login,
            requester,
            policy.permission == vw_keys::EntryPermission::Allowed,
        )
        .await
        .map_err(|(decision, reason)| {
            log(shared, owner, target, login, decision);
            fail("grant", reason)
        })?
    };
    Ok(Authorized {
        owner: owner.to_owned(),
        project,
        policy,
        login: login.clone(),
        decision,
        decided_ms,
    })
}

impl Authorized {
    /// Steps (5) and (6): the policy again, the password only now, then the route's write.
    async fn write<W: LoginWriter>(
        self,
        shared: &Arc<Shared>,
        target: &FillTarget,
        writer: &W,
        record: &Record<'_>,
    ) -> Result<FilledLogin, String> {
        let fail = |check: &'static str, text: String| {
            record(&text);
            refused(check, &text)
        };
        let keys = shared.config.keys.as_ref().ok_or("Vault closed.")?;
        let login = &self.login;
        let effect = FillEffect::new(
            shared,
            &login.id,
            &target.origin,
            self.decision,
            self.decided_ms,
        );
        if target.role == LoginRole::Username {
            if self.project.policy(keys, &login.id).await.ok().as_ref() != Some(&self.policy) {
                return Err(fail(
                    "permission",
                    "the entry permission changed meanwhile".to_owned(),
                ));
            }
            let receipt = writer
                .write(target, login, &login.username, &effect)
                .await?;
            return Ok(FilledLogin {
                receipt,
                summary: answer(target, login),
            });
        }
        crate::agent_access::check(shared)?;
        // A batch prepares its fills before its first step runs, so the person may change the entry permission or
        // revoke the site permission before this one runs: both are read again before the password. A saved grant
        // must still hold; an answer must not have been revoked since it was given.
        if self.project.policy(keys, &login.id).await.ok().as_ref() != Some(&self.policy) {
            return Err(fail(
                "permission",
                "the entry permission changed meanwhile".to_owned(),
            ));
        }
        if effect.withdrawn().await {
            log(shared, &self.owner, target, login, "refused");
            return Err(fail(
                "grant",
                "the user revoked this permission meanwhile: the next fill asks them".to_owned(),
            ));
        }
        // (5) the password, only now.
        let password = keys
            .login_password(login.id.clone())
            .await
            .map_err(|e| fail("vault", format!("the password could not be read ({e})")))?;
        if effect.withdrawn().await {
            log(shared, &self.owner, target, login, "refused");
            return Err(fail("grant", WITHDRAWN.to_owned()));
        }
        crate::agent_access::check(shared)?;
        if self.project.policy(keys, &login.id).await.ok().as_ref() != Some(&self.policy) {
            return Err(fail(
                "permission",
                "the entry permission changed meanwhile".to_owned(),
            ));
        }
        if effect.withdrawn().await {
            log(shared, &self.owner, target, login, "refused");
            return Err(fail("grant", WITHDRAWN.to_owned()));
        }
        // (6) the write (the page repeats every check).
        let written = writer
            .write(target, login, password.expose(), &effect)
            .await;
        drop(password);
        if let Err(error) = &written
            && error.contains(WITHDRAWN)
        {
            record(error);
        }
        log(
            shared,
            &self.owner,
            target,
            login,
            if written.is_ok() {
                self.decision
            } else {
                "refused"
            },
        );
        let receipt = written?;
        tracing::info!(
            decision = self.decision,
            "a vault login was filled into a page"
        );
        Ok(FilledLogin {
            receipt,
            summary: answer(target, login),
        })
    }
}

/// The Chrome hook settles consent before the running tool reads or writes a password.
pub(crate) async fn prepare_checked<W: LoginWriter + Send + 'static>(
    shared: &Arc<Shared>,
    owner: &str,
    wanted: &str,
    target: FillTarget,
    requester: Requester,
    writer: W,
) -> Result<crate::ask::tool_calls::receipts::Execution, String> {
    crate::agent_access::check_for(shared, METHOD, owner)?;
    let authorized = authorize(shared, owner, wanted, &target, requester, &|_| {}).await?;
    let shared = Arc::downgrade(shared);
    Ok(Box::pin(async move {
        let shared = shared.upgrade().ok_or("Vibe Work closed.")?;
        authorized
            .write(&shared, &target, &writer, &|_| {})
            .await
            .map(|filled| filled.receipt)
    }))
}

/// The user's decision for a password fill: an active "always" grant (read again right before the password, so a revoke
/// in between wins), else the native dialog. `Err((log decision, reason))` when it may not happen.
async fn decide(
    shared: &Arc<Shared>,
    session_id: &str,
    target: &FillTarget,
    login: &Login,
    requester: Requester,
    allowed: bool,
) -> Result<&'static str, (&'static str, String)> {
    // A local listener can change hands while Vibe Work stays open; always asks for that port.
    if allowed && !vw_vault::login::is_loopback_host(&target.host) {
        return Ok("entryAllowed");
    }
    // A page on this computer never uses (or gets) an "always" grant: the dialog asks every time and names the port's
    // holder.
    let local = if vw_vault::login::is_loopback_host(&target.host) {
        Some(local_holder(shared, session_id, &target.origin).await)
    } else {
        None
    };
    if local.is_none()
        && let Some(id) = fill_grants::find(shared, &login.id, &target.origin).await
    {
        if !fill_grants::holds(shared, &login.id, &target.origin).await {
            return Err((
                "refused",
                "the user revoked this permission meanwhile: the next fill asks them".to_owned(),
            ));
        }
        shared.secret_uses.fill_uses.used(&id);
        return Ok("grant");
    }
    let title = shared.names.confirmation_title(&shared.store, session_id);
    let mut asked = fill_grants::now_ms();
    let mut request = consent(&title, target, login, requester, local.as_deref());
    request.params["sessionId"] = Value::String(session_id.into());
    let answer = if requester == Requester::Agent {
        let (answer, opened) = crate::ask::guards::answer(shared, request, "this saved login")
            .await
            .map_err(|reason| ("refused", reason))?;
        asked = i64::try_from(opened).unwrap_or(i64::MAX);
        answer
    } else {
        shared.confirmer.confirm(&request).await
    };
    match answer {
        answer @ Confirmation::Declined => Err(("declined", answer.agent_text("this saved login"))),
        Confirmation::ApprovedAlways if local.is_none() && requester != Requester::DebugApi => {
            let id =
                fill_grants::grant_always(shared, &login.id, &login.name, &target.origin, asked)
                    .await
                    .map_err(|reason| ("refused", reason))?;
            shared.secret_uses.fill_uses.used(&id);
            Ok("allowedAlways")
        }
        Confirmation::Approved | Confirmation::ApprovedAlways => {
            if fill_grants::revoked_during(shared, &login.id, &target.origin, asked).await {
                return Err((
                    "refused",
                    "the permission was revoked while the dialog was open; ask again".to_owned(),
                ));
            }
            Ok("allowedOnce")
        }
    }
}

/// Who listens on the port of a page on this computer, from the process monitor's facts (the same owners the
/// preview's refusals name).
async fn local_holder(shared: &Arc<Shared>, session_id: &str, origin: &str) -> String {
    let Some(port) = url::Url::parse(origin)
        .ok()
        .and_then(|u| u.port_or_known_default())
    else {
        return "an unknown program".to_owned();
    };
    let (owned, id) = (shared.clone(), session_id.to_owned());
    let found = tokio::task::spawn_blocking(move || {
        let ports = session_ports(&owned, &id).ok()?;
        let holder = port_owner(&owned, &ports, &id, port, true);
        let process = ports
            .targets
            .iter()
            .find(|t| t.port == port)
            .and_then(|t| t.process_name.clone().map(|n| (n, t.pid)));
        Some((holder, process))
    })
    .await
    .ok()
    .flatten();
    match found {
        Some((PortOwner::ThisSession, Some((name, pid)))) => format!(
            "{name}{} started in this chat (port {port})",
            pid.map_or_else(String::new, |p| format!(" (pid {p})"))
        ),
        Some((PortOwner::ThisSession, None)) => format!("this chat (port {port})"),
        Some((PortOwner::OtherSession(name) | PortOwner::OtherApp(name), _)) => {
            format!("{name} (port {port})")
        }
        Some((PortOwner::NotProven, _)) => {
            format!("a program in this chat's folder that Vibe Work did not start (port {port})")
        }
        Some((PortOwner::Nobody, _)) => format!("no program right now (port {port})"),
        None => format!("an unknown program (port {port})"),
    }
}

fn answer(target: &FillTarget, login: &Login) -> Value {
    json!({
        "ok": true,
        "Outcome": format!(
            "filled the {} field with the login '{}' from the user's vault (you never see the password); submit \
             the form with a normal click",
            target.role.as_str(),
            login.name
        ),
        "field": target.role.as_str(),
        "login": login.name,
        "site": target.origin,
    })
}

fn note(driver: &Browser, session_id: &str, by: Actor, reference: &str, e: &FillRefusal) -> String {
    driver.fill_refused(session_id, by, reference, &e.text);
    refused(e.check, &e.text)
}

/// One line in the use log Settings shows (no value).
fn log(shared: &Shared, session_id: &str, target: &FillTarget, login: &Login, decision: &str) {
    let session = shared.names.display_title(&shared.store, session_id);
    shared.secret_uses.log(SecretUseView {
        at_ms: fill_grants::now_ms(),
        session,
        project: String::new(),
        program: format!("browser fill on {}", target.origin),
        bindings: vec![format!("password <- {}", login.name)],
        decision: decision.to_owned(),
    });
}

#[cfg(test)]
#[path = "browser_fill_tests.rs"]
pub(crate) mod tests;
