//! File-backed probe execution shares one deadline and child-reaping policy.
use anyhow::Result;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub(crate) struct ProcessExit {
    pub status: ExitStatus,
    pub timed_out: bool,
    /// `stop` asked for the process to end before it did.
    pub stopped: bool,
}

pub(crate) fn run(command: &mut Command, timeout: Duration) -> Result<ProcessExit> {
    run_watched(command, timeout, &mut || false)
}

/// [`run`], asking `stop` about every 100 ms whether to end the process
/// (and its process group) now.
pub(crate) fn run_watched(
    command: &mut Command,
    timeout: Duration,
    stop: &mut dyn FnMut() -> bool,
) -> Result<ProcessExit> {
    command.stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let result = wait(&mut child, timeout, stop);
    let stopped = matches!(result, Ok(Ended::Stopped));
    if let Ok(Ended::Exited(status)) = result {
        return Ok(ProcessExit {
            status,
            timed_out: false,
            stopped: false,
        });
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .status();
    }
    let _ = child.kill();
    let status = child.wait();
    result?;
    Ok(ProcessExit {
        status: status?,
        timed_out: !stopped,
        stopped,
    })
}

/// How waiting for a child ended.
enum Ended {
    Exited(ExitStatus),
    TimedOut,
    Stopped,
}

fn wait(child: &mut Child, timeout: Duration, stop: &mut dyn FnMut() -> bool) -> Result<Ended> {
    let start = Instant::now();
    let mut tick = 0u64;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Ended::Exited(status));
        }
        if start.elapsed() >= timeout {
            return Ok(Ended::TimedOut);
        }
        tick += 1;
        if tick.is_multiple_of(10) && stop() {
            return Ok(Ended::Stopped);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn text(command: &mut Command) -> Option<String> {
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The stdout of a command that succeeded.
pub(crate) fn bytes(command: &mut Command) -> Option<Vec<u8>> {
    let output = command.output().ok()?;
    output.status.success().then_some(output.stdout)
}
