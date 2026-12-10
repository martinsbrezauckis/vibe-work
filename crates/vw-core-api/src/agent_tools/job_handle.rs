//! The Job Object of a `process_start` shell (Windows), as the process monitor asks about it.
//!
//! The shell is started inside a job (`vw_agent_tools::spawn`), so what it starts in the background stays the chat's
//! after the shell exits. The core keeps the handle (in `Started` and in the shell's registration); the monitor only
//! asks who is in the job and ends it as a whole on a Stop.
//!
//! Depends on: vw-agent-tools (`AgentJob`), vw-procmon (`JobHandle`). Called by: `start` (registration).

use std::io;
use std::sync::Arc;

use vw_agent_tools::spawn::AgentJob;

/// The monitor's view of one started shell's job.
#[derive(Debug)]
pub(super) struct StartedJob(pub(super) Arc<AgentJob>);

impl vw_procmon::JobHandle for StartedJob {
    fn members(&self) -> Option<Vec<u32>> {
        self.0.members()
    }

    fn terminate(&self) -> io::Result<()> {
        self.0.terminate()
    }
}
