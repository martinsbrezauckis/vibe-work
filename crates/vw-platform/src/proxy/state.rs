//! Fail-closed global route classification shared by native proxy adapters.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Discovery {
    Off,
    #[cfg(any(windows, test))]
    AbsentFresh,
    #[cfg(any(target_os = "macos", test))]
    Configured,
    Unknown,
}

impl Discovery {
    #[cfg(any(windows, test))]
    fn allows_pool(self) -> bool {
        matches!(self, Self::Off | Self::AbsentFresh)
    }

    #[cfg(not(any(windows, test)))]
    fn allows_pool(self) -> bool {
        matches!(self, Self::Off)
    }
}

/// `SystemConfiguration` may select proxy routes from one of these nested maps even
/// when every top-level manual and PAC flag is disabled.
#[cfg(any(target_os = "macos", test))]
pub(crate) const NON_GLOBAL_SETTINGS: [&str; 3] =
    ["__SCOPED__", "__SERVICES__", "__SUPPLEMENTAL__"];

#[cfg(any(target_os = "macos", test))]
pub(crate) fn has_non_global_settings(contains: impl FnMut(&str) -> bool) -> bool {
    NON_GLOBAL_SETTINGS.into_iter().any(contains)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Signals {
    pub manual: bool,
    pub pac: bool,
    pub unknown: bool,
    pub discovery: Discovery,
}

impl Signals {
    pub fn global_direct(self) -> bool {
        !self.manual && !self.pac && !self.unknown && self.discovery.allows_pool()
    }
}

#[cfg(test)]
mod tests {
    use super::{Discovery, Signals, has_non_global_settings};

    #[test]
    fn macos_non_global_proxy_maps_are_conservative() {
        let empty = Signals {
            manual: false,
            pac: false,
            unknown: false,
            discovery: Discovery::Off,
        };
        assert!(empty.global_direct());
        for name in ["__SCOPED__", "__SERVICES__", "__SUPPLEMENTAL__"] {
            let non_global = has_non_global_settings(|candidate| candidate == name);
            assert!(non_global, "{name} must prevent global-direct admission");
            assert!(
                !Signals {
                    unknown: non_global,
                    ..empty
                }
                .global_direct()
            );
        }
        assert!(!has_non_global_settings(|_| false));
    }

    #[test]
    fn only_unconfigured_or_freshly_absent_discovery_can_admit_a_pool() {
        let empty = Signals {
            manual: false,
            pac: false,
            unknown: false,
            discovery: Discovery::Off,
        };
        assert!(empty.global_direct());
        assert!(
            Signals {
                discovery: Discovery::AbsentFresh,
                ..empty
            }
            .global_direct()
        );
        for blocked in [
            Signals {
                manual: true,
                ..empty
            },
            Signals { pac: true, ..empty },
            Signals {
                unknown: true,
                ..empty
            },
            Signals {
                discovery: Discovery::Configured,
                ..empty
            },
            Signals {
                discovery: Discovery::Unknown,
                ..empty
            },
            Signals {
                manual: true,
                discovery: Discovery::AbsentFresh,
                ..empty
            },
            Signals {
                pac: true,
                discovery: Discovery::AbsentFresh,
                ..empty
            },
        ] {
            assert!(!blocked.global_direct());
        }
    }
}
