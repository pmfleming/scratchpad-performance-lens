//! The launches of one `measure` invocation, as the run store records them:
//! executable, arguments, exit, timeout and where the output was archived.
//!
//! Recording is scoped to the thread that runs `measure`; outside it a
//! launch records nothing.
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// One launch of a probe or bench executable.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LaunchRecord {
    pub(crate) kind: &'static str,
    pub(crate) executable: PathBuf,
    pub(crate) arguments: Vec<String>,
    pub(crate) group: Option<String>,
    /// Unix seconds.
    pub(crate) started_at: f64,
    pub(crate) elapsed_seconds: f64,
    /// `None` when the process was ended by a signal.
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    /// Why the lens stopped the launch (`decided_failure`), if it did.
    pub(crate) stopped: Option<&'static str>,
    pub(crate) output: Option<PathBuf>,
    pub(crate) stderr: Option<PathBuf>,
}

thread_local! {
    static LOG: RefCell<Option<Vec<LaunchRecord>>> = const { RefCell::new(None) };
}

/// Runs `work` with launches recorded.
pub(crate) fn with_log<T>(work: impl FnOnce() -> T) -> T {
    crate::scoped::with_value(&LOG, Vec::new(), work)
}

/// Records `launch` when a run is recording.
pub(crate) fn push(launch: LaunchRecord) {
    LOG.with(|slot| {
        if let Some(log) = slot.borrow_mut().as_mut() {
            log.push(launch);
        }
    });
}

/// The launches recorded since the last call.
pub(crate) fn take() -> Vec<LaunchRecord> {
    LOG.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    })
}

/// A launch record for `executable` with `arguments`, started `started`
/// (an instant and the Unix time it was).
pub(crate) fn launched(
    kind: &'static str,
    executable: &Path,
    arguments: &[&str],
    started: (std::time::Instant, f64),
) -> LaunchRecord {
    LaunchRecord {
        kind,
        executable: executable.to_path_buf(),
        arguments: arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect(),
        group: None,
        started_at: started.1,
        elapsed_seconds: started.0.elapsed().as_secs_f64(),
        exit_code: None,
        timed_out: false,
        stopped: None,
        output: None,
        stderr: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{launched, push, take, with_log};
    use std::path::Path;

    #[test]
    fn launches_are_recorded_only_inside_a_run() {
        let start = (std::time::Instant::now(), 1.0);
        push(launched("probe", Path::new("p"), &[], start));
        assert!(take().is_empty());
        let recorded = with_log(|| {
            push(launched("bench", Path::new("b"), &["--bench"], start));
            take()
        });
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].arguments, ["--bench"]);
        assert!(take().is_empty());
    }
}
