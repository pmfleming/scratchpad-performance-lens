//! Running Criterion bench executables directly, as `cargo bench` would.
use super::criterion_dir;
use crate::artifacts::measure_run::{PhaseKind, PhaseOutcome};
use crate::shared;
use anyhow::{ensure, Context, Result};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Runs each suite's bench executable with `--bench`, `--noplot` and `args`,
/// in the order Cargo runs bench targets (by name), stopping at the first
/// failure as `cargo bench` does. `--noplot` only drops Criterion's HTML
/// and SVG report; the JSON the lens reads and the baseline comparison stay.
/// The executable comes from the run's single `cargo bench --no-run`, or
/// from Cargo now when no run built it.
pub(super) fn run_suites(
    root: &Path,
    suites: &[&str],
    args: &dyn Fn(&str) -> Vec<String>,
    label: &str,
) -> Result<()> {
    eprintln!("{label}");
    let mut ordered = suites.to_vec();
    ordered.sort_unstable();
    for suite in ordered {
        let args = args(suite);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_suite(root, suite, &args)?;
    }
    Ok(())
}

pub(super) fn run_suite(root: &Path, suite: &str, args: &[&str]) -> Result<()> {
    let executable = crate::builds::bench(root, suite)?;
    let span = crate::phases::start(PhaseKind::BenchExecutable, suite);
    let started = (std::time::Instant::now(), crate::provenance::timestamp());
    // Criterion finds its output directory through Cargo when Cargo runs it;
    // name the directory the lens reads instead.
    let status = Command::new(&executable)
        .args(["--bench", "--noplot"])
        .args(args)
        .current_dir(root)
        .env("CRITERION_HOME", criterion_dir(root))
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("failed to run {}", executable.display()))?;
    let mut arguments = vec!["--bench", "--noplot"];
    arguments.extend_from_slice(args);
    crate::launch_log::push(crate::launch_log::LaunchRecord {
        exit_code: status.code(),
        ..crate::launch_log::launched("bench", &executable, &arguments, started)
    });
    span.outcome(if status.success() {
        PhaseOutcome::Ok
    } else {
        PhaseOutcome::Failed
    });
    ensure!(
        status.success(),
        "{} --bench --noplot {} exited with {status}",
        executable.display(),
        args.join(" ")
    );
    Ok(())
}

/// Estimate files Criterion wrote at or after `started`.
pub(super) fn fresh_estimate_paths(directory: &Path, started: f64) -> Result<Vec<PathBuf>> {
    let mut fresh = Vec::new();
    for path in shared::criterion_estimate_paths(directory) {
        let modified = path
            .metadata()?
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs_f64();
        if modified >= started {
            fresh.push(path);
        }
    }
    Ok(fresh)
}
