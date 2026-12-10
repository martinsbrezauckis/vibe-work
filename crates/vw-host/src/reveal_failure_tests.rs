use super::*;

/// "Show in folder" and the vault's Open folder answer a failed reveal with the same plain sentence and the folder's
/// path, never the system's own error text; a network path stays a refusal.
#[test]
fn a_folder_that_could_not_be_shown_is_named_with_its_path_and_no_system_text() {
    let folder = Path::new("/data/project");
    let failed = reveal_failure(
        folder,
        &vw_platform::RevealError::Spawn("No such file or directory (os error 2)".into()),
    );
    assert_eq!(failed.code, ErrorCode::Internal);
    assert_eq!(
        failed.message,
        "The folder could not be opened because no file manager could be started. It is at /data/project."
    );
    assert!(!failed.message.contains("os error"));

    let network = reveal_failure(
        folder,
        &vw_platform::RevealError::NotLocal(r"\\server\share".into()),
    );
    assert_eq!(network.code, ErrorCode::Denied);
    assert_eq!(
        network.message,
        "The folder could not be opened. It is at /data/project."
    );
}
