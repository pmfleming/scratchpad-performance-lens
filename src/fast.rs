//! Fast screens: every selected case once, compared with a frozen
//! reference, and only what comes out unexpected measured again (two
//! agreeing observations decide; a third breaks a tie). What is still
//! changed or unresolved goes to a focused normal-protocol check. A fast
//! run is never promise evidence: no gate or promise outcome, no baseline,
//! no history a promise run or a reference reads.
//!
//! The pieces: [`band`] (the band around a reference), [`vote`] (two of
//! three), [`observe`] (one observation per coordinate from an artifact),
//! [`reference`] (frozen references) and [`history`] (which earlier runs
//! may give one), [`judge`] (what a first observation says), [`screen`]
//! (coordinates across passes), [`store`] (the run's rows), [`report`]
//! (its outputs) and [`rates`] (how often it is wrong on this machine).
pub(crate) mod band;
pub(crate) mod develop;
pub(crate) mod frames;

pub(crate) mod history;
pub(crate) mod judge;
pub(crate) mod observe;
pub(crate) mod outcome;
pub(crate) mod pin;
pub(crate) mod rates;
pub(crate) mod reference;
pub(crate) mod report;
pub(crate) mod resolve;
pub(crate) mod screen;
pub(crate) mod store;
pub(crate) mod vote;

use std::cell::RefCell;

/// What a fast run declares about itself, first and last.
pub(crate) const NOT_EVIDENCE: &str = "no promise evidence";

thread_local! {
    static PROTOCOL: RefCell<Option<()>> = const { RefCell::new(None) };
}

/// Runs `work` with the producers under the fast protocol: one process per
/// independent scenario or fixture group (no near-budget relaunch, no
/// manifest minimum of launches), Criterion asked for 1 s warm-up and 2 s
/// measurement with no near-budget repeat, one workflow trial per endpoint.
/// Every workload and correctness check is kept.
pub(crate) fn with_protocol<T>(work: impl FnOnce() -> T) -> T {
    crate::scoped::with_value(&PROTOCOL, (), work)
}

/// Whether the producers run under the fast protocol now.
pub(crate) fn protocol() -> bool {
    PROTOCOL.with(|slot| slot.borrow().is_some())
}

/// The Criterion arguments the fast protocol asks for.
pub(crate) const CRITERION_WINDOWS: [&str; 4] = ["--warm-up-time", "1", "--measurement-time", "2"];

/// The window arguments a Criterion launch gets: the fast protocol's, else
/// none (each suite's own).
pub(crate) fn criterion_arguments() -> Vec<String> {
    if protocol() {
        CRITERION_WINDOWS.iter().map(|a| (*a).to_owned()).collect()
    } else {
        Vec::new()
    }
}

/// How often a wait for a quiet machine reads it again.
const POLL: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(50)
} else {
    std::time::Duration::from_secs(10)
};

/// Waits for a quiet machine with the lock released; exit 3 after `wait`.
pub(crate) fn quiet(
    lock: &mut crate::machine_lock::MeasureLock,
    wait: std::time::Duration,
) -> anyhow::Result<()> {
    let reading = crate::ab::quiet::wait(wait, POLL, None, &mut || lock.release());
    if reading.quiet() {
        return Ok(());
    }
    Err(anyhow::Error::new(crate::cli::scope::ExitStatus {
        code: 3,
        message: format!(
            "the machine did not become quiet within {} s ({})",
            wait.as_secs(),
            reading.reasons.join(", ")
        ),
    }))
}

/// Ends a screen with `code` (0 is success).
pub(crate) fn exit(code: i32) -> anyhow::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(anyhow::Error::new(crate::cli::scope::ExitStatus {
            code,
            message: String::new(),
        })),
    }
}

/// The fast-screen flags of `measure frames` and `ab`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Flags {
    pub(crate) screen_only: bool,
    pub(crate) band_floors: Vec<String>,
    /// Seconds to wait for a quiet machine before a timed launch.
    pub(crate) quiet_wait: u64,
}

/// The exit status an error of a child run stands for.
pub(crate) fn exit_code(error: &anyhow::Error) -> i32 {
    error
        .downcast_ref::<crate::cli::scope::ExitStatus>()
        .map_or(1, |status| status.code)
}

/// `--require-full` on a fast screen: exit 4, before anything is built.
pub(crate) fn refuse_full() -> anyhow::Error {
    anyhow::Error::new(crate::cli::scope::ExitStatus {
        code: 4,
        message: "--require-full: a fast screen is never a full run; nothing was measured".into(),
    })
}
