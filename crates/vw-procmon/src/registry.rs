//! Processes Vibe Work starts itself, registered by the code that starts them, so the monitor knows them as a
//! fact instead of inferring them.
//!
//! Depends on: `types`, serde. Called by: the core (it registers each terminal shell with its process
//! group / Windows Job Object from the terminal lifecycle events), the core (`vibe-app-server` itself),
//! `attribution`, `ledger`, tests.
//! Invariants:
//! - Unix Stop authority also needs the original live pidfd or exit watch; a start token alone can repeat.
//! - The lock is never held across an await (plain methods).

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use vw_platform::sync::LockRecover;

use serde::{Deserialize, Serialize};

use crate::jobs::{JobRef, ShellJob};
use crate::types::ProcessRef;

/// Who started a process, which decides what happens to it when its session ends or the app quits
/// and how it is managed when its session ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProcessClass {
    /// Vibe Work started it (`vibe-app-server`, our MCP server instances, helpers, our terminals' shells):
    /// stopped on session end and quit; after a crash the next start's sweep only stops it when
    /// live original-process proof is available.
    Owned,
    /// The agent started it (a Vibe background process, a dev server, anything it spawned): runs until
    /// someone explicitly asks to stop it, also across quit; re-attached to its session after a restart.
    Agent,
}

/// How a registered process can be stopped as a whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ProcessGroup {
    /// Unix process group (the process was started with its own group, so the group is exactly its tree).
    Unix {
        /// Group id.
        pgid: u32,
    },
    /// Windows Job Object (named by the code that owns the handle; the handle itself stays there).
    WindowsJob {
        /// A label for the job (diagnostics only).
        name: String,
    },
    /// No group: only the process (and its start-consistent descendants) is stopped.
    None,
}

/// One registered process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnProcess {
    /// The session it belongs to; `None` for app-wide processes (`vibe-app-server`).
    pub session_id: Option<String>,
    /// Its identity.
    pub process: ProcessRef,
    /// How to stop it as a whole.
    pub group: ProcessGroup,
    /// Who started it.
    pub class: ProcessClass,
    /// What it is ("terminal", "vibe-app-server",...), shown to the user. Never environment values.
    pub label: String,
    /// "Keep running after Vibe Work closes": only an explicit user choice sets it (UI later). Default off.
    pub keep_running: bool,
}

/// Handle returned by [`OwnProcessRegistry::register`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegistrationId(u64);

/// Thread-safe registry of the processes Vibe Work started. Clone it freely (shared inside).
#[derive(Clone, Default)]
pub struct OwnProcessRegistry {
    entries: Arc<Mutex<BTreeMap<RegistrationId, Entry>>>,
    next: Arc<AtomicU64>,
    /// The Job Object each registered agent shell was started in (Windows), by registration.
    jobs: Arc<Mutex<BTreeMap<RegistrationId, ShellJob>>>,
}

#[derive(Clone)]
struct Entry {
    process: OwnProcess,
    verified: bool,
    #[cfg(unix)]
    original: Option<Arc<Original>>,
}

#[cfg(target_os = "linux")]
type Original = OwnedFd;

#[cfg(target_os = "macos")]
struct Original {
    queue: Arc<nix::sys::event::Kqueue>,
    exited: Mutex<bool>,
}

#[cfg(target_os = "linux")]
fn original_live(fd: &OwnedFd) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds = [PollFd::new(fd, PollFlags::IN)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    matches!(poll(&mut fds, Some(&zero)), Ok(0))
}

#[cfg(target_os = "linux")]
fn open_original(process: ProcessRef) -> Option<Arc<OwnedFd>> {
    use rustix::process::{Pid, PidfdFlags, pidfd_open};
    let pid = i32::try_from(process.pid).ok().and_then(Pid::from_raw)?;
    let fd = Arc::new(pidfd_open(pid, PidfdFlags::empty()).ok()?);
    (original_live(&fd) && crate::os::is_alive(process)).then_some(fd)
}

#[cfg(target_os = "macos")]
fn original_live(original: &Original) -> bool {
    use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent};
    let mut exited = original.exited.lock_or_recover();
    if *exited {
        return false;
    }
    let empty = KEvent::new(
        0,
        EventFilter::EVFILT_USER,
        EvFlags::empty(),
        FilterFlag::empty(),
        0,
        0,
    );
    let mut events = [empty];
    let zero = nix::libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if let Ok(0) = original.queue.kevent(&[], &mut events, Some(zero)) {
        true
    } else {
        *exited = true;
        false
    }
}

#[cfg(target_os = "macos")]
fn open_original(process: ProcessRef) -> Option<Arc<Original>> {
    use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
    let queue = Kqueue::new().ok()?;
    let exit = KEvent::new(
        usize::try_from(process.pid).ok()?,
        EventFilter::EVFILT_PROC,
        EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
        FilterFlag::NOTE_EXIT,
        0,
        0,
    );
    queue.kevent(&[exit], &mut [], None).ok()?;
    let original = Arc::new(Original {
        queue: Arc::new(queue),
        exited: Mutex::new(false),
    });
    (crate::os::is_alive(process) && original_live(&original)).then_some(original)
}

impl OwnProcessRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<RegistrationId, Entry>> {
        self.entries.lock_or_recover()
    }

    /// Registers a process; returns the id to unregister it with.
    #[must_use]
    pub fn register(&self, process: OwnProcess) -> RegistrationId {
        #[cfg(unix)]
        {
            // RR4-1 residual: late registration can pin a same-PID, same-tick replacement.
            let original = open_original(process.process);
            self.insert(process, true, original)
        }
        #[cfg(not(unix))]
        {
            self.insert(process, true)
        }
    }

    /// Registers a launch with the pidfd captured before its child reaper could release the PID.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn register_with_pidfd(
        &self,
        process: OwnProcess,
        original: Option<Arc<OwnedFd>>,
    ) -> RegistrationId {
        let original =
            original.filter(|fd| original_live(fd) && crate::os::is_alive(process.process));
        self.insert(process, true, original)
    }

    /// Registers a launch with the exit notice installed before its child reaper could release the PID.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn register_with_exit_queue(
        &self,
        process: OwnProcess,
        queue: Option<Arc<nix::sys::event::Kqueue>>,
    ) -> RegistrationId {
        let original = queue
            .map(|queue| {
                Arc::new(Original {
                    queue,
                    exited: Mutex::new(false),
                })
            })
            .filter(|original| original_live(original) && crate::os::is_alive(process.process));
        self.insert(process, true, original)
    }

    /// Restores a saved registration without a launch-time handle; it cannot grant automatic Stop authority.
    #[must_use]
    pub fn register_restored(&self, process: OwnProcess) -> RegistrationId {
        #[cfg(unix)]
        {
            self.insert(process, false, None)
        }
        #[cfg(not(unix))]
        {
            self.insert(process, false)
        }
    }

    /// Restores a launch only when its saved identity still names a live process with the same OS-reported
    /// executable. A new Unix exit handle is retained for the Stop proof; an unreadable or changed process
    /// grants no registration.
    #[must_use]
    pub fn register_restored_launch(
        &self,
        process: OwnProcess,
        executable: &Path,
    ) -> Option<RegistrationId> {
        #[cfg(unix)]
        let original = open_original(process.process)?;
        let snapshot = crate::os::snapshot().ok()?;
        let matching = snapshot.alive(process.process.pid).is_some_and(|info| {
            info.start == Some(process.process.start)
                && info.same_user == Some(true)
                && info.exe.as_deref() == Some(executable)
        });
        if !matching {
            return None;
        }
        #[cfg(unix)]
        {
            if !original_live(&original) || !crate::os::is_alive(process.process) {
                return None;
            }
            Some(self.insert(process, true, Some(original)))
        }
        #[cfg(not(unix))]
        {
            crate::os::is_alive(process.process).then(|| self.insert(process, true))
        }
    }

    fn insert(
        &self,
        process: OwnProcess,
        verified: bool,
        #[cfg(unix)] original: Option<Arc<Original>>,
    ) -> RegistrationId {
        let id = RegistrationId(self.next.fetch_add(1, Ordering::Relaxed));
        self.lock().insert(
            id,
            Entry {
                process,
                verified,
                #[cfg(unix)]
                original,
            },
        );
        id
    }

    /// Registers an agent shell that was started in the Job Object `job` (Windows): the registration keeps the job, so
    /// the monitor can list what the shell left running after it exited and end exactly that job. Dropping the
    /// registration closes this handle, which ends nothing (the job has no kill-on-close).
    #[must_use]
    pub fn register_with_job(&self, process: OwnProcess, job: JobRef) -> RegistrationId {
        let shell = process.process;
        let id = self.register(process);
        self.jobs
            .lock_or_recover()
            .insert(id, ShellJob { shell, job });
        id
    }

    /// The jobs of the registered shells that have one.
    pub(crate) fn jobs(&self) -> Vec<ShellJob> {
        self.jobs.lock_or_recover().values().cloned().collect()
    }

    /// Registration facts that can still grant an automatic Stop. A restored record has no original handle.
    #[must_use]
    pub fn stop_facts(&self) -> Vec<OwnProcess> {
        self.lock()
            .values()
            .filter_map(|entry| {
                #[cfg(unix)]
                let trusted =
                    entry.verified && entry.original.as_ref().is_some_and(|fd| original_live(fd));
                #[cfg(not(unix))]
                let trusted = entry.verified;
                trusted.then(|| entry.process.clone())
            })
            .collect()
    }

    /// Removes one registration (the process exited or was stopped). Returns it when it existed.
    #[must_use]
    pub fn unregister(&self, id: RegistrationId) -> Option<OwnProcess> {
        self.jobs.lock_or_recover().remove(&id);
        self.lock().remove(&id).map(|entry| entry.process)
    }

    /// Removes every registration whose process is `process` (any registration id).
    pub fn unregister_process(&self, process: ProcessRef) {
        self.jobs
            .lock_or_recover()
            .retain(|_, j| j.shell != process);
        self.lock()
            .retain(|_, entry| entry.process.process != process);
    }

    /// Every registration.
    #[must_use]
    pub fn list(&self) -> Vec<OwnProcess> {
        self.lock()
            .values()
            .map(|entry| entry.process.clone())
            .collect()
    }

    /// Moves every registration of session `old` to `new` (a session id hand-off). Returns how many.
    #[must_use = "the moved items tell what followed the hand-off"]
    pub fn hand_off(&self, old: &str, new: &str) -> usize {
        self.hand_off_except(old, new, &std::collections::HashSet::new())
    }

    /// Moves registrations other than explicitly retained process identities.
    #[must_use = "the moved items tell what followed the hand-off"]
    pub fn hand_off_except(
        &self,
        old: &str,
        new: &str,
        retained: &std::collections::HashSet<crate::types::ProcessRef>,
    ) -> usize {
        let mut moved = 0;
        for entry in self.lock().values_mut() {
            let process = &mut entry.process;
            if process.session_id.as_deref() == Some(old) && !retained.contains(&process.process) {
                process.session_id = Some(new.to_owned());
                moved += 1;
            }
        }
        moved
    }

    /// The registrations of one session.
    #[must_use]
    pub fn for_session(&self, session_id: &str) -> Vec<OwnProcess> {
        self.lock()
            .values()
            .filter(|entry| entry.process.session_id.as_deref() == Some(session_id))
            .map(|entry| entry.process.clone())
            .collect()
    }
}

#[cfg(all(test, unix))]
mod restored_launch_tests {
    use super::{OwnProcess, OwnProcessRegistry, ProcessClass, ProcessGroup};
    use crate::{identity, snapshot};

    #[test]
    fn restored_launch_requires_the_saved_executable_and_a_live_exit_handle() {
        let mut child = std::process::Command::new("sleep")
            .arg("10")
            .spawn()
            .unwrap();
        let process = identity(child.id()).unwrap();
        let executable = snapshot()
            .unwrap()
            .alive(process.pid)
            .unwrap()
            .exe
            .clone()
            .unwrap();
        let own = OwnProcess {
            session_id: Some("s".into()),
            process,
            group: ProcessGroup::None,
            class: ProcessClass::Agent,
            label: "process_start".into(),
            keep_running: false,
        };
        let registry = OwnProcessRegistry::default();
        assert!(
            registry
                .register_restored_launch(own.clone(), &executable)
                .is_some()
        );
        assert_eq!(registry.stop_facts(), vec![own.clone()]);
        assert!(
            registry
                .register_restored_launch(own.clone(), std::path::Path::new("/wrong/executable"))
                .is_none()
        );
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(registry.stop_facts(), Vec::<OwnProcess>::new());
        assert!(
            registry
                .register_restored_launch(own, &executable)
                .is_none()
        );
    }
}
