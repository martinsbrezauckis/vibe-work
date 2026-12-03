//! The guard's own failures to serve a request, reported to the owner of the page that asked.
//! Depends on: `guard` (the refusal log and the page context), `upstream` (the typed route failure). Called by: `serve`.

use super::{Inner, Who};
use crate::decide::{Declined, DeclinedKind};

/// Why the guard answered a request with its own error page instead of the site's. Typed by where the guard failed,
/// never by words; the page's owner learns it before the page arrives. The kinds do not depend on the proxy feature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardFailure {
    /// The selected proxy could not be reached.
    ProxyUnreachable,
    /// The connection to the proxy, the proxy lookup or the name lookup timed out.
    TimedOut,
    /// Any other failure of the selected route: its settings, sign-in, certificate, refusal or answer.
    RouteFailed,
    /// The host name has no address.
    NameNotFound,
    /// The policy refused the address. Holds the refusal sentence the guard's page shows.
    Refused(String),
}

#[cfg(feature = "proxy-transports")]
impl From<crate::upstream::Error> for GuardFailure {
    fn from(error: crate::upstream::Error) -> Self {
        use crate::upstream::Error;
        match error {
            Error::ProxyUnreachable => Self::ProxyUnreachable,
            Error::Timeout => Self::TimedOut,
            // A route failure that is not a closed proxy or a timeout (also a kind added later) reads as a failed connection.
            _ => Self::RouteFailed,
        }
    }
}

impl Inner {
    /// Clear failure only after a response, with the same sole-owner check as connection evidence.
    pub(crate) fn response_received(&self, who: &Who, key: Option<&str>, host: &str, port: u16) {
        if let Some(key) = key
            && self.refusal_key(who).as_deref() == Some(key)
            && let Some(context) = self.context.get()
        {
            context.response_received(key, host, port);
        }
    }

    /// Tells the context which failure it was, for the mounts whose page could have sent the request.
    pub(crate) fn load_failed(&self, who: &Who, host: &str, port: u16, failure: &GuardFailure) {
        let keys = match (self.refusal_key(who), who) {
            (Some(key), _) => vec![key],
            (None, Who::Store(store, generation)) => self.store_members(store, *generation),
            (None, Who::Nobody) => Vec::new(),
        };
        if !keys.is_empty()
            && let Some(context) = self.context.get()
        {
            context.load_failed(&keys, host, port, failure);
        }
    }

    /// Reports a declined request with its kind: a name that cannot be resolved is not a policy refusal. `sentence`
    /// is the refusal text the guard's page shows.
    pub(crate) fn declined(
        &self,
        who: &Who,
        host: &str,
        port: u16,
        declined: &Declined,
        sentence: &str,
    ) {
        let failure = match declined.kind {
            DeclinedKind::Policy => GuardFailure::Refused(sentence.to_owned()),
            DeclinedKind::NameNotFound => GuardFailure::NameNotFound,
            DeclinedKind::NameTimedOut => GuardFailure::TimedOut,
        };
        self.load_failed(who, host, port, &failure);
    }

    /// Records the guard's own failure to open a connection (the refusal log and the context's `refused`, as before)
    /// and reports it ([`Self::load_failed`]).
    #[cfg(feature = "proxy-transports")]
    pub(crate) fn upstream_failed(
        &self,
        who: &Who,
        host: &str,
        port: u16,
        failure: crate::upstream::Error,
    ) {
        self.record(
            self.refusal_key(who).as_deref(),
            host,
            port,
            failure.outcome(),
        );
        self.load_failed(who, host, port, &failure.into());
    }
}

#[cfg(all(test, feature = "proxy-transports"))]
mod tests {
    use super::GuardFailure;
    use crate::upstream::Error;

    #[test]
    fn every_route_failure_is_placed() {
        for (error, wanted) in [
            (Error::Unreachable, GuardFailure::RouteFailed),
            (Error::ProxyUnreachable, GuardFailure::ProxyUnreachable),
            (Error::Timeout, GuardFailure::TimedOut),
            (Error::Configuration, GuardFailure::RouteFailed),
            (Error::Discovery, GuardFailure::RouteFailed),
            (Error::Certificate, GuardFailure::RouteFailed),
            (Error::Authentication, GuardFailure::RouteFailed),
            (Error::Refused, GuardFailure::RouteFailed),
            (Error::Protocol, GuardFailure::RouteFailed),
        ] {
            assert_eq!(GuardFailure::from(error), wanted, "{error:?}");
        }
    }
}
