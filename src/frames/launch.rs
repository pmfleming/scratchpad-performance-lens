//! One launch of a bench executable for a set of development cases, into a
//! directory of its own: its own Criterion directory (so no earlier result
//! is compared or read), its own frame report, its archived output.
use super::results::{self, CaseResult};
use super::{Executable, Windows};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// What to launch.
pub(crate) struct Spec<'a> {
    pub(crate) executable: &'a Executable,
    /// Exact Criterion ids, all of the executable's suite.
    pub(crate) ids: &'a [String],
    /// All ids the executable lists: no filter when every one is asked for.
    pub(crate) listed: usize,
    pub(crate) windows: Windows,
    pub(crate) directory: PathBuf,
    /// Where the bench runs (the project root).
    pub(crate) root: &'a Path,
    pub(crate) timeout: Duration,
}

/// What a launch did.
#[derive(Clone, Debug)]
pub(crate) struct Launched {
    pub(crate) arguments: Vec<String>,
    pub(crate) started_at: f64,
    pub(crate) seconds: f64,
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) results: BTreeMap<String, CaseResult>,
    /// Requested ids it produced no result for, and ids it produced unasked.
    pub(crate) missing: Vec<String>,
    pub(crate) unexpected: Vec<String>,
    /// With given windows: whether the samples' measured time shows them
    /// used (`None` for the suite's own windows or no result).
    pub(crate) windows_honoured: Option<bool>,
}

impl Launched {
    /// Ended normally and produced exactly what was asked.
    pub(crate) fn complete(&self) -> bool {
        self.exit_code == Some(0)
            && !self.timed_out
            && self.missing.is_empty()
            && self.unexpected.is_empty()
    }

    /// Why it is not complete.
    pub(crate) fn problem(&self) -> Option<String> {
        if self.timed_out {
            return Some(format!("timed out after {:.0} s", self.seconds));
        }
        if self.exit_code != Some(0) {
            return Some(format!("exited with {:?}", self.exit_code));
        }
        if !self.missing.is_empty() || !self.unexpected.is_empty() {
            return Some(format!(
                "produced cases differ from the request: missing {:?}, unexpected {:?}",
                self.missing, self.unexpected
            ));
        }
        None
    }
}

/// `ids` as one Criterion filter that matches exactly them.
pub(crate) fn filter(ids: &[String]) -> String {
    let alternatives: Vec<String> = ids
        .iter()
        .map(|id| crate::selection::active::escape(id))
        .collect();
    format!("^(?:{})$", alternatives.join("|"))
}

/// Runs the launch and reads what it produced.
pub(crate) fn run(spec: &Spec<'_>) -> Result<Launched> {
    std::fs::create_dir_all(&spec.directory)
        .with_context(|| format!("creating {}", spec.directory.display()))?;
    let mut arguments: Vec<String> = vec!["--bench".into(), "--noplot".into()];
    arguments.extend(spec.windows.arguments());
    if spec.ids.len() < spec.listed {
        arguments.push(filter(spec.ids));
    }
    let home = spec.directory.join("criterion");
    let report = spec.directory.join("frames-report.json");
    let mut command = Command::new(&spec.executable.path);
    command
        .args(&arguments)
        .current_dir(spec.root)
        .env("CRITERION_HOME", &home)
        // Always named: by default the bench writes its report into the
        // target directory of the checkout that built it.
        .env("SCRATCHPAD_EDITOR_FRAMES_REPORT", &report)
        .stdout(std::fs::File::create(spec.directory.join("stdout.txt"))?)
        .stderr(std::fs::File::create(spec.directory.join("stderr.txt"))?);
    let started_at = crate::provenance::timestamp();
    let clock = Instant::now();
    let exit = crate::process::run(&mut command, spec.timeout)
        .with_context(|| format!("launching {}", spec.executable.path.display()))?;
    let seconds = clock.elapsed().as_secs_f64();
    let results = results::read(&home, &report)?;
    let missing = spec
        .ids
        .iter()
        .filter(|id| !results.contains_key(*id))
        .cloned()
        .collect();
    let unexpected = results
        .keys()
        .filter(|id| !spec.ids.contains(id))
        .cloned()
        .collect();
    Ok(Launched {
        windows_honoured: honoured(spec.windows, &results),
        arguments,
        started_at,
        seconds,
        exit_code: exit.status.code(),
        timed_out: exit.timed_out,
        results,
        missing,
        unexpected,
    })
}

/// Whether the measured time of each case is near the requested
/// measurement window (within half again of it); a suite that sets its
/// own windows per group measures longer, which Criterion prefers.
fn honoured(windows: Windows, results: &BTreeMap<String, CaseResult>) -> Option<bool> {
    let Windows::Given { measurement, .. } = windows else {
        return None;
    };
    if results.is_empty() {
        return None;
    }
    Some(
        results
            .values()
            .all(|case| case.measured_seconds() <= measurement * 1.5),
    )
}

#[cfg(test)]
mod tests {
    use super::filter;

    #[test]
    fn the_filter_matches_exactly_the_ids() {
        assert_eq!(filter(&["a/1".into(), "b.x/2".into()]), r"^(?:a/1|b\.x/2)$");
    }
}
