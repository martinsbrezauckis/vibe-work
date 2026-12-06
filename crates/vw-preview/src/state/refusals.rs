//! Refusal bookkeeping of one preview entry: the refused URLs the window shows and the host-policy request
//! refusals that network reads and action receipts report.
//!
//! Split out of `state.rs` for the size limit; the items, their paths and their bodies are unchanged. These are
//! methods of [`Entry`], whose fields stay in `state`.

use serde::Serialize;
use url::Url;

use super::{Entry, MAX_REFUSED};
use crate::console::{ConsoleEntry, ConsoleLevel};

/// Host policy evidence for one refused browser request. Page URL paths, query values and bodies are excluded.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RequestRefusal {
    pub(crate) at_ms: u64,
    pub(crate) origin: Option<String>,
    pub(crate) target: String,
    pub(crate) target_class: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) message: String,
    /// `false` when the request did not say which open page sent it: the refusal is listed on every page that could
    /// have (absent when the page is known).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sender_known: Option<bool>,
}

impl Entry {
    pub(crate) fn note_refused(&mut self, url: &str, reason: &str) {
        if Url::parse(url).is_ok_and(|url| crate::policy::embedded_document(&url)) {
            return;
        }
        let url: String = url.chars().take(200).collect();
        self.refused.push_back(url.clone());
        self.refusals_seen = self.refusals_seen.saturating_add(1);
        self.announce_load_event();
        while self.refused.len() > MAX_REFUSED {
            self.refused.pop_front();
        }
        self.refused_why
            .push_back((url, reason.chars().take(300).collect()));
        while self.refused_why.len() > MAX_REFUSED {
            self.refused_why.pop_front();
        }
    }

    /// A host-policy refusal of a page request. Its reason contains no URL path or body; keep it with the
    /// current page's console so both console.read and an action's console delta report even an opaque fetch.
    pub(crate) fn note_request_refused(&mut self, host: &str, port: u16, reason: &str) {
        self.note_request_refused_by(host, port, reason, true);
    }

    /// [`Self::note_request_refused`]; `sender_known` false: one of several pages could have sent it.
    pub(crate) fn note_request_refused_by(
        &mut self,
        host: &str,
        port: u16,
        reason: &str,
        sender_known: bool,
    ) {
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            });
        let text = format!(
            "Browser request refused by Vibe Work: {}",
            reason.chars().take(300).collect::<String>()
        );
        let decision = if reason.contains("is blocked from reaching")
            || reason.contains("blocked by the user")
        {
            "blocked by the user"
        } else if reason.contains("the question was not answered") {
            "question not answered"
        } else if reason.starts_with(crate::local_access::UNANSWERED_TEXT) {
            "sender unknown"
        } else {
            "policy"
        };
        // Local Network Access names the asking site's origin in its own fixed reason. The top-level
        // page URL is not reliable when a cross-site frame made the request, so never infer from it.
        let origin = [
            " is blocked from reaching",
            " may not reach this computer or the local network: the question was not answered",
        ]
        .iter()
        .find_map(|suffix| reason.split_once(suffix).map(|(site, _)| site))
        .and_then(|site| url::Url::parse(site).ok())
        .map(|url| url.origin().ascii_serialization());
        let target_class = if reason.contains("own network address on macOS") {
            "own-address"
        } else if reason.contains("local network") {
            "local-network"
        } else {
            "policy"
        };
        let target = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        self.request_refusals_seen = self.request_refusals_seen.saturating_add(1);
        self.request_refusals.push_back(RequestRefusal {
            at_ms,
            origin,
            target,
            target_class,
            reason: decision,
            message: text.clone(),
            sender_known: (!sender_known).then_some(false),
        });
        while self.request_refusals.len() > MAX_REFUSED {
            self.request_refusals.pop_front();
        }
        self.push_console(vec![ConsoleEntry {
            level: ConsoleLevel::Error,
            text,
            url: String::new(),
            at_ms,
        }]);
    }

    /// Current document's host refusals for network.list, with older documents excluded.
    pub(crate) fn request_refusals_on_page(&self) -> Vec<RequestRefusal> {
        let count = usize::try_from(
            self.request_refusals_seen
                .saturating_sub(self.request_refusals_page_mark),
        )
        .unwrap_or(usize::MAX)
        .min(self.request_refusals.len());
        self.request_refusals
            .iter()
            .skip(self.request_refusals.len() - count)
            .cloned()
            .collect()
    }
}
