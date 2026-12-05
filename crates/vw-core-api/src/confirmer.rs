//! Native confirmation adapter for the gate and core features.
//! Depends on the shared ask service, native presenter, session names and exact-call dialog text registry.
//! Core construction installs it once; every native feature and gated confirmation uses the same adapter.
//!
//! Every request opens a value-free ask before presentation. The service records the first answer or cancellation; dropping the presentation ends its permission wait and makes late answers ineffective.
//! The Debug API acts as the user outside the vault, and Core may complete an earlier user choice without
//! another dialog. Person-only policies (vault and browser pairing) always require the native answer.
//! Dialogs retain their complete feature explanations and existing offered scopes. Records use policy labels,
//! never request parameters or dialog bodies. An unoffered lasting answer is reduced to Allow once.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use vw_platform::sync::LockRecover;

use vw_gate::{Confirmation, ConfirmationRequest, Confirmer, Requester};
use vw_session::SessionStore;

use crate::dialog_texts::DialogTexts;
use crate::names::Names;

type Asking = Pin<Box<dyn Future<Output = Confirmation> + Send>>;

/// Holds any `Confirmer` behind one function pointer, and the sentences the core registered for exact calls.
#[derive(Clone)]
pub(crate) struct DynConfirmer(
    Arc<dyn Fn(ConfirmationRequest) -> Asking + Send + Sync>,
    Arc<DialogTexts>,
    Arc<Mutex<BTreeSet<String>>>,
);

impl DynConfirmer {
    /// `names` and `store` let the dialog text name a session by its title instead of its id. Sentences the
    /// core writes for one exact call (a worktree removal naming its files) go through
    /// [`DynConfirmer::texts`].
    pub(crate) fn new<C: Confirmer + 'static>(
        confirmer: C,
        names: Arc<Names>,
        store: SessionStore,
        asks: Arc<crate::ask::Service>,
    ) -> Self {
        let confirmer = Arc::new(confirmer);
        let texts = Arc::new(DialogTexts::default());
        let registry = texts.clone();
        let deletes = Arc::new(Mutex::new(BTreeSet::new()));
        let approved_deletes = deletes.clone();
        let ask = Arc::new(move |mut request: ConfirmationRequest| {
            let deletes = approved_deletes.clone();
            let by = match request.requester {
                Requester::DebugApi => vw_ask::AnsweredBy::DebugApi,
                Requester::Core => vw_ask::AnsweredBy::Core,
                Requester::Window | Requester::Agent => vw_ask::AnsweredBy::Person,
            };
            let session = request
                .params
                .get("sessionId")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            // `askId` names the guard's or secret run's own id; `open_own` never joins another ask with it.
            let mut handle = asks.open_own(
                &request.method,
                session,
                match request.requester {
                    Requester::Agent => vw_ask::Requester::Agent,
                    Requester::Window => vw_ask::Requester::Window,
                    Requester::DebugApi => vw_ask::Requester::DebugApi,
                    Requester::Core => vw_ask::Requester::Core,
                },
                vec![vw_ask::Choice::Once, vw_ask::Choice::No],
                request
                    .params
                    .get("askId")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            );
            handle.cancel_on_drop = true;
            let automatic = matches!(request.requester, Requester::Core | Requester::DebugApi)
                && !handle.ask.person_only;
            if automatic {
                handle.finish(crate::ask::allowed(by, vw_ask::Scope::Once));
                if request.requester == Requester::DebugApi {
                    record_delete(&deletes, &request);
                }
                return Box::pin(std::future::ready(Confirmation::Approved)) as Asking;
            }
            let confirmer = confirmer.clone();
            decorate(&mut request, &texts, &names, &store);
            if request.method == "config/proxy/write" {
                crate::network_raw::mask_values(&mut request.params["changes"]);
            }
            // The presenter lists a window of its own under the ask's id, so the window can bring it to the front
            // (after `decorate`: the registered sentences are found by the request's own params).
            if let Some(fields) = request.params.as_object_mut() {
                fields.insert("askId".to_owned(), handle.ask.id.clone().into());
            }
            // Capture before the presentation is polled on another task by the guard adapter.
            let notice = (request.requester == Requester::Agent)
                .then(crate::approval_notice::capture)
                .flatten();
            Box::pin(async move {
                let offered = request.always.is_some();
                let confirmation = tokio::select! {
                    biased;
                    outcome = handle.closed() => as_confirmation(&outcome),
                    answer = confirmer.confirm(&request) => answer,
                };
                let confirmation = match confirmation {
                    Confirmation::ApprovedAlways if !offered => Confirmation::Approved,
                    answer => answer,
                };
                let outcome = match confirmation {
                    Confirmation::Approved => {
                        crate::ask::allowed(vw_ask::AnsweredBy::Person, vw_ask::Scope::Once)
                    }
                    Confirmation::ApprovedAlways => {
                        crate::ask::allowed(vw_ask::AnsweredBy::Person, vw_ask::Scope::Level)
                    }
                    Confirmation::Declined => crate::ask::refused(vw_ask::AnsweredBy::Person, None),
                };
                handle.finish(outcome);
                let outcome = handle.closed().await;
                if let Some(notice) = notice {
                    notice.record(&outcome);
                }
                let answer = as_confirmation(&outcome);
                if matches!(
                    answer,
                    Confirmation::Approved | Confirmation::ApprovedAlways
                ) {
                    record_delete(&deletes, &request);
                }
                answer
            }) as Asking
        });
        Self(ask, registry, deletes)
    }

    /// A person (or the Debug API acting as the person) approved Delete of this exact id.
    pub(crate) fn deletion_confirmed(&self, id: &str) -> bool {
        self.2.lock_or_recover().contains(id)
    }

    pub(crate) fn deletion_finished(&self, id: &str) {
        self.2.lock_or_recover().remove(id);
    }

    /// Registers the native ask before its owned presentation is scheduled.
    pub(crate) fn begin(&self, request: ConfirmationRequest) -> Asking {
        (self.0)(request)
    }

    /// Names the freshly read chat and adds the copy warning when applicable.
    pub(crate) fn prepare_delete(
        &self,
        params: &serde_json::Value,
        names: &Names,
        store: &SessionStore,
        session: &serde_json::Value,
    ) {
        let title = (session["id"] == params["sessionId"])
            .then(|| Names::confirmation_title_from(session))
            .flatten();
        let mut summary = delete_summary(params, names, store, title);
        if session
            .pointer("/worktree/path")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|path| !path.is_empty())
        {
            summary.push_str("\n\n");
            summary.push_str(vw_vocabulary::texts::DELETE_WORKING_COPY_WARNING);
        }
        self.1.set("session/delete", params, summary);
    }

    /// The registry of sentences for exact calls (shared with the core).
    pub(crate) fn texts(&self) -> Arc<DialogTexts> {
        self.1.clone()
    }
}

fn record_delete(deletes: &Mutex<BTreeSet<String>>, request: &ConfirmationRequest) {
    if request.method == "session/delete"
        && let Some(id) = request.params["sessionId"].as_str()
    {
        deletes.lock_or_recover().insert(id.to_owned());
    }
}

impl Confirmer for DynConfirmer {
    fn confirm(&self, request: &ConfirmationRequest) -> impl Future<Output = Confirmation> + Send {
        (self.0)(request.clone())
    }
}

fn decorate(
    request: &mut ConfirmationRequest,
    texts: &DialogTexts,
    names: &Names,
    store: &SessionStore,
) {
    if let Some(text) = texts.take(&request.method, &request.params) {
        text.apply(&mut request.summary);
    } else if request.method == "session/approvalPolicy/update"
        && vw_gate::full_access_escalation(&request.method, &request.params)
    {
        let title = request
            .params
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .map_or_else(
                || {
                    vw_vocabulary::text("untitledSession")
                        .unwrap_or_default()
                        .to_owned()
                },
                |id| names.confirmation_title(store, id),
            );
        request.summary = format!(
            "Let the agent in {} run tools without asking, including outside the folder, except tools you set to Ask or Never ({})?",
            vw_gate::dialog_chat_quote(&title),
            vw_vocabulary::label("accessModes", "auto-approve")
        );
    } else if request.method == "workspace/git/worktrees/remove" {
        // A removal the core did not prepare (a raw `call`): still a specific sentence.
        request.summary = crate::worktrees_remove::describe_raw(&request.params);
    } else if request.method == "session/delete" {
        request.summary = delete_summary(&request.params, names, store, None);
    } else if let Some(text) = crate::connector_consent::describe(&request.method, &request.params)
    {
        // The gate's generic sentence becomes one that names the server or connector.
        // Who asked is the request's `requester` field (the dialog shows it first), not this text.
        request.summary = text;
    }
}

fn delete_summary(
    params: &serde_json::Value,
    names: &Names,
    store: &SessionStore,
    title: Option<String>,
) -> String {
    let title = title.unwrap_or_else(|| {
        params
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .map_or_else(
                || {
                    vw_vocabulary::text("untitledSession")
                        .unwrap_or_default()
                        .to_owned()
                },
                |id| names.confirmation_title(store, id),
            )
    });
    format!(
        "Delete chat {} and its history permanently (the Vibe CLI loses it too)?",
        vw_gate::dialog_chat_quote(&title),
    )
}

fn as_confirmation(outcome: &vw_ask::Outcome) -> Confirmation {
    match outcome {
        vw_ask::Outcome::Allowed {
            scope: vw_ask::Scope::Level,
            ..
        } => Confirmation::ApprovedAlways,
        vw_ask::Outcome::Allowed { .. } => Confirmation::Approved,
        _ => Confirmation::Declined,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{Value, json};

    use super::*;
    use crate::ProtectedFileDialog::{Overwrite, OverwriteAndRemove, Remove};

    /// A native dialog that records the methods it is shown and declines every one.
    #[derive(Clone, Default)]
    struct Dialog(Arc<Mutex<Vec<String>>>);

    impl Dialog {
        fn shown(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Confirmer for Dialog {
        fn confirm(
            &self,
            request: &ConfirmationRequest,
        ) -> impl Future<Output = Confirmation> + Send {
            self.0.lock().unwrap().push(request.method.clone());
            std::future::ready(Confirmation::Declined)
        }
    }

    fn request(requester: Requester, method: &str, params: Value) -> ConfirmationRequest {
        ConfirmationRequest {
            method: method.to_owned(),
            summary: "Allow this?".to_owned(),
            params,
            requester,
            always: None,
        }
    }

    #[tokio::test]
    async fn only_a_presented_and_approved_dialog_marks_its_invocation() {
        struct Yes;
        impl Confirmer for Yes {
            fn confirm(
                &self,
                _: &ConfirmationRequest,
            ) -> impl std::future::Future<Output = Confirmation> {
                std::future::ready(Confirmation::Approved)
            }
        }
        let confirmer = DynConfirmer::new(
            Yes,
            Arc::new(Names::default()),
            SessionStore::new(),
            crate::ask::Service::new(
                Arc::new(crate::SystemAskClock::default()),
                tokio::sync::broadcast::channel(100).0,
            ),
        );
        for (requester, shown) in [(Requester::Agent, true), (Requester::DebugApi, false)] {
            let (_, observed) = crate::approval_notice::observe(async {
                let presented =
                    confirmer.begin(request(requester, "vibe-work/gitGuard", json!({})));
                tokio::spawn(presented).await.unwrap()
            })
            .await;
            assert_eq!(observed.approved, shown);
        }
        assert!(crate::approval_notice::capture().is_none());
    }

    #[test]
    fn delete_and_full_access_questions_keep_windows_titles_readable() {
        let title = r"C:\Users\Example\Documents\Tests VibeWork";
        let full_access = vw_vocabulary::label("accessModes", "auto-approve");
        let names = Names::default();
        names.note_listing(&[json!({"id": "s1", "title": title})]);
        for (method, params, expected) in [
            (
                "session/delete",
                json!({"sessionId": "s1"}),
                format!(
                    "Delete chat \"{title}\" and its history permanently (the Vibe CLI loses it too)?"
                ),
            ),
            (
                "session/approvalPolicy/update",
                json!({"sessionId": "s1", "approvalPolicy": "auto-approve"}),
                format!(
                    "Let the agent in \"{title}\" run tools without asking, including outside the folder, except tools you set to Ask or Never ({full_access})?"
                ),
            ),
        ] {
            let mut consent = request(Requester::Window, method, params.clone());
            decorate(
                &mut consent,
                &DialogTexts::default(),
                &names,
                &SessionStore::new(),
            );
            assert_eq!(consent.summary, expected);
            assert_eq!(consent.params, params);
        }
    }

    /// Person-only requests still reach the native dialog under Debug API attribution.
    /// Ordinary requests use the established automatic answer, including Full access.
    #[tokio::test]
    async fn the_debug_api_is_answered_for_itself_except_for_person_only_dialogs() {
        let dialog = Dialog::default();
        let confirmer = DynConfirmer::new(
            dialog.clone(),
            Arc::new(Names::default()),
            vw_session::SessionStore::new(),
            crate::ask::Service::new(
                Arc::new(crate::SystemAskClock::default()),
                tokio::sync::broadcast::channel(100).0,
            ),
        );
        let protected_methods =
            [Overwrite, Remove, OverwriteAndRemove].map(crate::ProtectedFileDialog::method);
        for method in protected_methods {
            assert!(vw_gate::classify(method).is_none());
        }
        for method in crate::vault_scope::DIALOG_METHODS
            .iter()
            .copied()
            .chain(protected_methods)
        {
            let answer = confirmer
                .confirm(&request(Requester::DebugApi, method, json!({})))
                .await;
            assert_eq!(
                answer,
                Confirmation::Declined,
                "{method} must reach the dialog"
            );
        }
        assert_eq!(
            dialog.shown().len(),
            crate::vault_scope::DIALOG_METHODS.len() + protected_methods.len()
        );

        let full_access = json!({"sessionId": "s1", "approvalPolicy": "auto-approve"});
        let default_profile = json!({"sessionId": "s1", "ops": [
            {"op": "set", "path": "/default_approval_policy", "value": "auto-approve"}]});
        let before = dialog.shown().len();
        for (method, params) in [
            ("session/approvalPolicy/update", full_access.clone()),
            ("config/write", default_profile),
            ("config/proxy/write", json!({})),
            (crate::browser_consent::METHOD, json!({})),
            ("vibe-work/projectInstructions/delete", json!({})),
            ("session/delete", json!({"sessionId": "s1"})),
        ] {
            let answer = confirmer
                .confirm(&request(Requester::DebugApi, method, params))
                .await;
            assert_eq!(answer, Confirmation::Approved, "{method} must not wait");
        }
        assert_eq!(dialog.shown().len(), before, "no dialog for the Debug API");

        let window = confirmer
            .confirm(&request(
                Requester::Window,
                "session/approvalPolicy/update",
                full_access,
            ))
            .await;
        assert_eq!(window, Confirmation::Declined);
        assert_eq!(
            dialog.shown().last().map(String::as_str),
            Some("session/approvalPolicy/update")
        );
    }
}
