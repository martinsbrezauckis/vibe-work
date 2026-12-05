//! Compiled Cut publisher identities and native image checks.

#[cfg(any(
    test,
    all(windows, target_arch = "x86_64"),
    all(feature = "cut-trust-probe", target_os = "macos")
))]
trait IdentityProvider<Image: ?Sized> {
    fn verify(&self, image: &Image) -> std::io::Result<()>;
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod pe_role;
#[cfg(all(windows, target_arch = "x86_64"))]
#[allow(unsafe_code)]
mod windows;
#[cfg(all(windows, target_arch = "x86_64"))]
pub use windows::{CutImage, CutStage, Purpose};

#[cfg(all(target_os = "macos", feature = "cut-trust-probe"))]
#[allow(unsafe_code)]
mod macos;
#[cfg(all(target_os = "macos", feature = "cut-trust-probe"))]
pub use macos::verify_cut_bundle;

#[cfg(any(windows, test))]
const WINDOWS_SUBJECT: &str = "CN=U1C, O=U1C, L=Lielvārde, S=Ogres novads, C=LV";
#[cfg(any(target_os = "macos", test))]
const MAC_TEAM: &str = "4M329JW6R4";

#[cfg(any(windows, test))]
fn windows_identity(trusted_chain: bool, subject: &str) -> bool {
    trusted_chain && subject == WINDOWS_SUBJECT
}

#[cfg(test)]
fn mac_identity(developer_id: bool, notarized: bool, team: &str) -> bool {
    developer_id && notarized && team == MAC_TEAM
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(bool);

    impl IdentityProvider<str> for Fixture {
        fn verify(&self, subject: &str) -> std::io::Result<()> {
            if windows_identity(self.0, subject) {
                Ok(())
            } else {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        }
    }

    #[test]
    fn accepts_the_verified_windows_publisher() {
        assert!(Fixture(true).verify(WINDOWS_SUBJECT).is_ok());
        assert!(Fixture(false).verify(WINDOWS_SUBJECT).is_err());
        assert!(Fixture(true).verify("CN=U1C").is_err());
        assert!(Fixture(true).verify("CN=Other Publisher").is_err());
        let transliterated = WINDOWS_SUBJECT.replace('ā', "a");
        assert!(Fixture(true).verify(&transliterated).is_err());
    }

    #[test]
    fn accepts_only_notarized_developer_id_from_the_mac_team() {
        assert!(mac_identity(true, true, MAC_TEAM));
        assert!(!mac_identity(false, true, MAC_TEAM));
        assert!(!mac_identity(true, false, MAC_TEAM));
        assert!(!mac_identity(true, true, "2OTHERSIGN"));
    }
}
