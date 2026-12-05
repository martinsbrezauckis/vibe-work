//! A disconnected native proof for an installer that main supplies from a verified Cut release.
//! Usage: `cut_installer_probe <app-data-directory> <installer.exe> <release-sha256>`

#[cfg(windows)]
fn run() -> Result<(), String> {
    use std::{ffi::OsStr, path::Path};
    use vw_market::cut_installer::prepare_published_fixture;

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [data, installer, hash] = args.as_slice() else {
        return Err(
            "Use cut_installer_probe <app-data-directory> <installer.exe> <release-sha256>"
                .to_owned(),
        );
    };
    let mut digest = [0; 32];
    let hash = OsStr::to_str(hash).ok_or_else(|| "Invalid release digest.".to_owned())?;
    hex::decode_to_slice(hash, &mut digest).map_err(|error| error.to_string())?;
    let prepared = prepare_published_fixture(Path::new(data), Path::new(installer), digest)?;
    println!("VERIFIED publisher=U1C version={}", prepared.version());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let running = runtime.block_on(prepared.confirm_and_start(0))?;
    if let Some(running) = running {
        println!("STARTED");
        let status = running.wait().map_err(|error| error.to_string())?;
        println!("EXITED {status}");
        if !status.success() {
            return Err("The installer did not finish successfully.".to_owned());
        }
    } else {
        println!("CANCELLED");
    }
    Ok(())
}

#[cfg(not(windows))]
fn run() -> Result<(), String> {
    Err("This probe needs Windows.".to_owned())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}
