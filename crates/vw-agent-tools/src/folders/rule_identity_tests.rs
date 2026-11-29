//! Windows rule identity distinguishes impossible names from real metadata failures.
//! Uses local Windows files and portable error kinds; run by the rule-source unit tests.

use super::*;

#[cfg(windows)]
#[test]
fn invalid_windows_names_have_no_rule_identity() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    for name in ["<x>", "x>y", "x\"y", "x|y"] {
        let path = temp.path().join(name);
        let error = vw_platform::final_path::open_metadata(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidFilename, "{name}");
        assert!(identity(&path)?.is_none(), "{name}");
    }
    Ok(())
}

#[test]
fn only_missing_or_invalid_windows_names_are_absent() {
    for kind in [io::ErrorKind::NotFound, io::ErrorKind::InvalidFilename] {
        assert!(missing_windows_identity(&io::Error::from(kind)), "{kind:?}");
    }
    for kind in [
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::ResourceBusy,
        io::ErrorKind::InvalidInput,
        io::ErrorKind::Other,
    ] {
        assert!(
            !missing_windows_identity(&io::Error::from(kind)),
            "{kind:?}"
        );
    }
    #[cfg(windows)]
    for code in [5, 32, 1117] {
        assert!(!missing_windows_identity(&io::Error::from_raw_os_error(
            code
        )));
    }
}
