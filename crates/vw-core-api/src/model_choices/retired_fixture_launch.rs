//! Launch the retired-choice Python stand-in on Unix and Windows.
//! The parent test module creates the disposable script and passes its paths here.
use std::path::PathBuf;

pub(super) fn supervisor(
    program: PathBuf,
    home: PathBuf,
    cwd: PathBuf,
) -> vw_supervisor::SupervisorConfig {
    let config = vw_supervisor::SupervisorConfig::new(program, home, cwd);
    #[cfg(windows)]
    {
        let mut config = config;
        let script = config.program.clone().into_os_string();
        config.program = std::env::var_os("VIBE_PYTHON")
            .unwrap_or_else(|| panic!("VIBE_PYTHON must name the pinned Windows python.exe"))
            .into();
        config.launcher = vec![config.program.clone().into_os_string(), script];
        config
    }
    #[cfg(not(windows))]
    config
}
