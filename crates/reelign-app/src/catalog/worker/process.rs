//! Lifecycle of the desktop's private worker process group.

use std::{
    io::{self, Read},
    num::NonZeroU16,
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};

use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, getpgrp, getpid, kill_process_group, waitid,
};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const DESKTOP_COUNT: &str = "REELIGN_DESKTOP_CHECKS";

pub(super) fn worker_command(exe: &Path, count: NonZeroU16) -> Command {
    // Laravel owns argv. Mirror the same count for the desktop-only
    // queue snapshot check without parsing Laravel's arguments ourselves.
    let count = count.to_string();
    let mut command = Command::new(exe);
    command
        .args(["queue:work", "--stop-when-empty", "--concurrency", &count])
        // Titles the user asks for go before the rest of the batch.
        .args(["--queue", "asked,media"])
        .env(DESKTOP_COUNT, count)
        .stdout(Stdio::null());
    command
}

pub(crate) fn managed_worker_count() -> io::Result<Option<NonZeroU16>> {
    let Ok(value) = std::env::var(DESKTOP_COUNT) else {
        return Ok(None);
    };
    let count = value.parse().map_err(io::Error::other)?;
    end_with_desktop()?;
    Ok(Some(count))
}

// Only managed launches have a lifetime pipe. Its writer closes even when
// a terminal signal or crash stops the desktop without running destructors.
pub(crate) fn end_with_desktop() -> io::Result<()> {
    let group = getpid();
    if getpgrp() != group {
        return Err(io::Error::other("Expected a private desktop worker group"));
    }
    std::thread::Builder::new().spawn(move || {
        let _ = io::stdin().read_exact(&mut [0]);
        let _ = kill_process_group(group, Signal::KILL);
    })?;
    Ok(())
}

pub(crate) struct WorkerGroup {
    child: Child,
    group: Pid,
    // Child::wait closes stdin. Keep the lifetime writer with the supervisor.
    _lifetime: ChildStdin,
}

impl WorkerGroup {
    pub(crate) fn spawn(mut command: Command) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
            .ok_or_else(|| io::Error::other("Missing worker PID"))?;
        let lifetime = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Missing worker lifetime pipe"))?;
        Ok(Self {
            child,
            group,
            _lifetime: lifetime,
        })
    }

    pub(super) fn pid(&self) -> i64 {
        i64::from(self.group.as_raw_pid())
    }

    pub(crate) fn stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        // Observe exit *before* reaping. Until then the group ID cannot be
        // reused, even if an external kill left media tools running.
        observe_exit(self.group).await?;
        self.stop();
        self.child.wait().await
    }

    fn stop(&self) {
        if self.child.id().is_some() {
            let _ = kill_process_group(self.group, Signal::KILL);
        }
    }
}

impl Drop for WorkerGroup {
    fn drop(&mut self) {
        self.stop();
    }
}

// A worker stuck in filesystem I/O can outlive SIGKILL. Never hold the
// desktop runtime open with a blocking wait while it shuts down.
async fn observe_exit(group: Pid) -> io::Result<()> {
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
    while rustix::io::retry_on_intr(|| waitid(WaitId::Pid(group), options))?.is_none() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_exit_observation_does_not_wait_for_the_child() -> io::Result<()> {
        // Keep a live child outside the runtime to model a pending exit.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        let mut child = std::process::Command::new("sleep").arg("3").spawn()?;
        let pid = Pid::from_child(&child);
        let pending = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(20), observe_exit(pid)).await
        });
        drop(runtime);
        let still_running = child.try_wait()?.is_none();
        let _ = child.kill();
        child.wait()?;
        assert!(pending.is_err());
        assert!(
            still_running,
            "runtime shutdown waited for the child to exit"
        );
        Ok(())
    }
}
