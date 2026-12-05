//! Native signed fixture controls through the same HTTP response, stage, signature and role gate as Download.

use super::*;
use crate::cut_installer::response;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;

fn serve(file: PathBuf) -> io::Result<Url> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url =
        Url::parse(&format!("http://{}/", listener.local_addr()?)).map_err(io::Error::other)?;
    std::thread::spawn(move || -> io::Result<()> {
        let (mut wire, _) = listener.accept()?;
        wire.set_read_timeout(Some(Duration::from_secs(3)))?;
        wire.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new(&wire);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                break;
            }
        }
        let mut setup = std::fs::File::open(file)?;
        write!(
            wire,
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            setup.metadata()?.len()
        )?;
        io::copy(&mut setup, &mut wire)?;
        Ok(())
    });
    Ok(url)
}

#[tokio::test]
#[ignore = "requires retained, published Windows fixtures in VW_CUT_SIGNED_FIXTURES"]
async fn refuses_old_and_wrong_role_signed_files_through_the_download_stage()
-> Result<(), Box<dyn std::error::Error>> {
    let fixtures = PathBuf::from(
        std::env::var_os("VW_CUT_SIGNED_FIXTURES").ok_or("signed fixtures are required")?,
    );
    let app = fixtures.join("app-data-product-controls");
    let client = vw_mistral::tls_builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    for (name, reason) in [
        ("older.exe", "installer version is unsupported"),
        ("same-publisher.exe", "not the expected ShellX Cut program"),
    ] {
        let origin = serve(fixtures.join(name))?;
        let (answer, advertised) = response(&client, origin, super::redirect_target).await?;
        assert_eq!(advertised, None);
        let result = stage_response(&app, answer, advertised).await;
        let Err(error) = result else {
            return Err(format!("signed fixture was accepted: {name}").into());
        };
        assert!(error.contains(reason), "{error}");
        assert_eq!(std::fs::read_dir(app.join("cut-installers"))?.count(), 1);
        println!("DIRECT_200 {name} refused: {error}");
    }
    let origin = serve(fixtures.join("published.exe"))?;
    let (answer, advertised) = response(&client, origin, super::redirect_target).await?;
    let accepted = stage_response(&app, answer, advertised).await?;
    assert_eq!(accepted.version(), "0.6.202");
    drop(accepted);
    assert_eq!(std::fs::read_dir(app.join("cut-installers"))?.count(), 1);
    println!("DIRECT_200 published.exe accepted and released");
    Ok(())
}
