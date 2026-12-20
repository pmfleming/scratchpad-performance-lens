//! `splens ab`: two builds compared on development frame cases, interleaved.
//!
//! The selected cases are split into blocks of about a minute of
//! measurement; each block runs as one process per side per half round, in
//! an order drawn from a recorded seed and then its mirror (ABBA or BAAB),
//! serially, under the exclusive machine lock, between two readings of the
//! hash control, after a quiet-machine check. Each block's launches are
//! committed to the run store when it ends, so an interrupted run can be
//! resumed. Cases whose interval is neither inside nor outside the
//! threshold get another round, up to a cap. A development comparison:
//! never promise evidence.
mod fast;
pub(crate) mod history;
pub(crate) mod quiet;
mod report;
mod resume;
mod run;
mod samples;
pub(crate) mod schedule;
pub(crate) mod sides;
pub(crate) mod stats;
#[cfg(test)]
mod tests;

use crate::frames::select::Request;
use std::path::PathBuf;

/// `splens ab` and `splens plan ab`.
#[derive(Clone, Debug, clap::Args)]
pub(crate) struct AbArgs {
    /// The base build: a checkout directory (built there) or a revision of
    /// the project (built in a checkout the lens makes under --checkouts).
    #[arg(
        long,
        value_name = "DIR-OR-REV",
        required_unless_present = "base_exe",
        conflicts_with = "base_exe"
    )]
    pub(crate) base: Option<String>,
    /// The candidate build, as --base.
    #[arg(
        long,
        value_name = "DIR-OR-REV",
        required_unless_present = "candidate_exe",
        conflicts_with = "candidate_exe"
    )]
    pub(crate) candidate: Option<String>,
    /// A prebuilt base bench executable, `[SUITE=]PATH` (repeatable).
    #[arg(long = "base-exe", value_name = "[SUITE=]PATH")]
    pub(crate) base_exe: Vec<String>,
    /// A prebuilt candidate bench executable, `[SUITE=]PATH` (repeatable).
    #[arg(long = "candidate-exe", value_name = "[SUITE=]PATH")]
    pub(crate) candidate_exe: Vec<String>,
    /// The cases of one suite (repeatable).
    #[arg(long = "bench", value_name = "SUITE")]
    pub(crate) benches: Vec<String>,
    /// One exact case, `GROUP/PARAMETER` (repeatable).
    #[arg(long = "case", value_name = "ID")]
    pub(crate) cases: Vec<String>,
    /// Listed cases whose id matches a pattern (`*`, `?`; repeatable).
    #[arg(long = "case-glob", value_name = "PATTERN")]
    pub(crate) case_globs: Vec<String>,
    /// The seed of the block orders [default: the resumed run's, else new].
    #[arg(long)]
    pub(crate) seed: Option<u64>,
    /// Most ABBA rounds a case gets (one, then more only while undecided).
    #[arg(long = "rounds", default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=10))]
    pub(crate) rounds_cap: u64,
    /// Seconds of measurement per launch a block aims at.
    #[arg(long, default_value_t = 60.0)]
    pub(crate) block_seconds: f64,
    /// Use each suite's own windows instead of 1 s warm-up + 2 s measurement.
    #[arg(long)]
    pub(crate) full_windows: bool,
    /// Compare what both sides list when a selected case is listed by one
    /// side only (it is reported either way); without it such a run exits 3.
    #[arg(long)]
    pub(crate) allow_missing: bool,
    /// Start a new run that carries the complete blocks of this interrupted one.
    #[arg(long, value_name = "RUN")]
    pub(crate) resume: Option<String>,
    /// Seconds to wait for a quiet machine before giving up (exit 3).
    #[arg(long, default_value_t = 900)]
    pub(crate) quiet_wait: u64,
    /// Also wait while I/O pressure (`some avg10`, %) is above this; I/O
    /// pressure is otherwise recorded with each block but not judged.
    #[arg(long, value_name = "PERCENT")]
    pub(crate) io_pressure_limit: Option<f64>,
    /// Where checkouts of revisions are made [default: `checkouts` beside the store].
    #[arg(long)]
    pub(crate) checkouts: Option<PathBuf>,
    #[arg(long)]
    pub(crate) config: Option<PathBuf>,
    /// The run store [default: as measure].
    #[arg(long)]
    pub(crate) database: Option<PathBuf>,
    /// Print the comparison as JSON (schema `ab_comparison`).
    #[arg(long)]
    pub(crate) json: bool,
    /// A fast screen: per block one seeded AB or BA pair; only cases
    /// outside a band of 1.15 around a ratio of 1 get another pair (order
    /// mirrored), a third breaks a tie; what stays gets a full-window ABBA
    /// round. Never promise evidence.
    #[arg(long, conflicts_with = "resume")]
    pub(crate) fast: bool,
    /// With --fast: print the full check's command instead of running it.
    #[arg(long, requires = "fast")]
    pub(crate) screen_only: bool,
    /// With --fast: the band floor, `criterion=1.15` (repeatable).
    #[arg(long = "band-floor", value_name = "KIND=FACTOR", requires = "fast")]
    pub(crate) band_floors: Vec<String>,
    /// The fast run whose full check this run is (set by the lens).
    #[arg(skip)]
    pub(crate) parent_run_id: Option<String>,
}

impl AbArgs {
    pub(crate) fn request(&self) -> Request {
        Request {
            benches: self.benches.clone(),
            cases: self.cases.clone(),
            globs: self.case_globs.clone(),
        }
    }

    fn side(&self, base: bool) -> sides::Given {
        let (source, executables) = if base {
            (&self.base, &self.base_exe)
        } else {
            (&self.candidate, &self.candidate_exe)
        };
        match source {
            Some(source) => sides::Given::Source(source.clone()),
            None => sides::Given::Executables(executables.clone()),
        }
    }
}

/// `splens ab`.
pub(crate) fn ab(args: &AbArgs) -> anyhow::Result<()> {
    if args.fast {
        return fast::run(args, std::env::args().skip(1).collect());
    }
    run::run(args, std::env::args().skip(1).collect())
}

/// `splens plan ab`: resolves both sides (building them when given as
/// sources), lists and selects, and prints the blocks and expected minutes;
/// nothing is timed.
pub(crate) fn plan(args: &AbArgs) -> anyhow::Result<()> {
    run::plan(args)
}
