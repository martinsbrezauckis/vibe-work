//! Mutable server copies for install tests, paired with the pinned runtime's read-only interpreter.
//! Used by fake uv and installer fixtures; no packages or shared runtime files are changed.

use std::path::Path;

/// Copies the server while retaining a proven interpreter association. On Unix a sibling shim delegates
/// to the original environment: copying or linking only its Python binary would lose its virtualenv.
/// Windows console launchers already embed their interpreter's path.
pub fn copy_server(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination.parent().expect("server directory")).unwrap();
    std::fs::copy(source, destination).expect("server copy");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let python = vw_supervisor::server_python(source).expect("source server's interpreter");
        let quoted = python.to_str().expect("Python path").replace('\'', "'\\''");
        let shim = destination.parent().unwrap().join("python");
        std::fs::write(&shim, format!("#!/bin/sh\nexec '{quoted}' \"$@\"\n")).unwrap();
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}
