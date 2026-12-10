//! Owned shell fixture with a file report and a pipe for its action.

use super::*;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::{ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_REPORT: AtomicU64 = AtomicU64::new(0);

struct ReportFile(PathBuf);

impl ReportFile {
    fn create() -> io::Result<(Self, fs::File)> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let path = std::env::temp_dir().join(format!(
            "vw-procmon-fixture-{}-{}-{}",
            std::process::id(),
            now.as_nanos(),
            NEXT_REPORT.fetch_add(1, Ordering::Relaxed)
        ));
        let writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok((Self(path), writer))
    }

    fn line(&self, index: usize, context: &str) -> io::Result<String> {
        let deadline = Instant::now() + FIXTURE_TIMEOUT;
        loop {
            let output = fs::read_to_string(&self.0)?;
            if let Some(line) = output.split_inclusive('\n').nth(index)
                && let Some(line) = line.strip_suffix('\n')
            {
                return Ok(line.to_owned());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{context} within {FIXTURE_TIMEOUT:?}"),
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ReportFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) struct ShellFixture {
    pub(super) shell: Child,
    control: Option<ChildStdin>,
    report: ReportFile,
    descendant: Option<ProcessRef>,
}

impl ShellFixture {
    pub(super) fn spawn(setup: &str, action: &str) -> io::Result<(Self, ProcessRef, ProcessRef)> {
        let _one_at_a_time = crate::test_spawn::serial();
        // Bash's job control (set -m) groups the background sleep separately while keeping it
        // a direct child. Until Rust has its identity, EOF tells Bash to kill and reap its job.
        //
        // The action is read in a retry loop and acknowledged. On macOS under load Bash's `read` returned at once
        // with status 1 and nothing read (log of 4 failures in 6000 runs: `read rc=1 action= secs=0`), and the
        // fallback below then killed the escaped child itself with SIGKILL, so the test saw a child that "Stop had
        // signalled" although Stop had not touched it. A status above 128 is the timeout and ends the loop;
        // anything else is tried again, keeping a part of a line that was read before the failure. The test waits
        // for the acknowledgement, so a stop can never reach the shell while it is still reading.
        let script = format!(
            r#"{setup}
sleep 60 </dev/null >/dev/null 2>&1 &
printf '%s\n' "$!"
action=""
for _ in $(seq 20); do
    IFS= read -r -t 10 part
    status=$?
    action="$action$part"
    if [ "$status" = 0 ] || [ "$status" -gt 128 ]; then break; fi
    sleep 0.05
done
printf 'ack:%s\n' "$action"
case "$action" in
    wait) wait ;;
    exit) ;;
    *) kill -KILL "$!" 2>/dev/null; wait "$!" 2>/dev/null ;;
esac"#
        );
        let (report, writer) = ReportFile::create()?;
        let mut shell = Command::new("/bin/bash")
            .args(["-c", &script])
            .env_remove("BASH_ENV")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(writer))
            .spawn()?;
        let control = shell.stdin.take();
        let mut fixture = Self {
            shell,
            control,
            report,
            descendant: None,
        };
        let target = crate::identity(fixture.shell.id())
            .ok_or_else(|| io::Error::other("fixture shell is no longer alive"))?;
        let output = fixture.report.line(0, "read the fixture child PID")?;
        let pid = output
            .trim()
            .parse()
            .map_err(|_| io::Error::other("fixture shell did not report a child PID"))?;
        let descendant = crate::identity(pid)
            .ok_or_else(|| io::Error::other("fixture child is no longer alive"))?;
        fixture.descendant = Some(descendant);
        fixture
            .control
            .as_mut()
            .ok_or_else(|| io::Error::other("fixture stdin was not piped"))?
            .write_all(action.as_bytes())?;
        let acknowledged = fixture
            .report
            .line(1, "read the fixture shell's acknowledgement")?;
        if acknowledged.strip_prefix("ack:") != Some(action.trim()) {
            return Err(io::Error::other(format!(
                "the fixture shell acknowledged {acknowledged:?} instead of {action:?}"
            )));
        }
        Ok((fixture, target, descendant))
    }

    pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
        wait_for_exit(&mut self.shell)
    }
}

impl Drop for ShellFixture {
    fn drop(&mut self) {
        self.control.take();
        if let Some(descendant) = self.descendant
            && let Ok(pid) = i32::try_from(descendant.pid)
            && crate::os::is_alive(descendant)
        {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        if wait_for_exit(&mut self.shell).is_err() && self.descendant.is_some() {
            let _ = self.shell.kill();
            let _ = wait_for_exit(&mut self.shell);
        }
    }
}
