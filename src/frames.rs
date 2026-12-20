//! Development frame cases: the Criterion cases of the editor frame suites
//! (`editor_frames`, `frame_budget`), as their own bench executables list
//! them. `splens measure frames` measures them once and `splens ab` compares
//! two builds on them. They are development measurements: never part of
//! `measure promises`, never a promise gate, never a baseline.
pub(crate) mod launch;
pub(crate) mod listing;
pub(crate) mod measure;
pub(crate) mod results;
pub(crate) mod select;
pub(crate) mod store;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

/// The suites whose cases are development frame cases, in Cargo's order.
pub(crate) const SUITES: [&str; 2] = ["editor_frames", "frame_budget"];

/// What a frames or A/B run declares about itself, in its output and the
/// store: these numbers compare builds; they are not promise evidence.
pub(crate) const NOT_EVIDENCE: &str =
    "development measurement: not promise evidence, never a gate or a baseline";

/// One listed case: its suite and its Criterion id (`group/parameter`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct DevCase {
    pub(crate) suite: String,
    pub(crate) id: String,
}

impl DevCase {
    pub(crate) fn new(suite: &str, id: &str) -> Self {
        Self {
            suite: suite.to_owned(),
            id: id.to_owned(),
        }
    }

    /// The case's id in the store: `development/SUITE/GROUP/PARAMETER`.
    pub(crate) fn case_id(&self) -> String {
        format!("development/{}/{}", self.suite, self.id)
    }
}

/// One suite's executable as a run uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Executable {
    pub(crate) suite: String,
    pub(crate) path: PathBuf,
    pub(crate) sha256: String,
    pub(crate) length: u64,
}

impl Executable {
    /// Hashes the file at `path` as the executable of `suite`.
    pub(crate) fn identify(suite: &str, path: PathBuf) -> anyhow::Result<Self> {
        use anyhow::Context;
        use sha2::{Digest, Sha256};
        let mut file = std::fs::File::open(&path)
            .with_context(|| format!("reading executable {}", path.display()))?;
        let mut hasher = Sha256::new();
        let length = std::io::copy(&mut file, &mut hasher)?;
        Ok(Self {
            suite: suite.to_owned(),
            path,
            sha256: format!("{:x}", hasher.finalize()),
            length,
        })
    }
}

/// Measurement windows per case and launch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Windows {
    /// The suite's own (no window arguments).
    Suite,
    /// Warm-up and measurement seconds given on the command line.
    Given { warm_up: f64, measurement: f64 },
}

impl Windows {
    /// The arguments that ask for these windows.
    pub(crate) fn arguments(&self) -> Vec<String> {
        match self {
            Self::Suite => Vec::new(),
            Self::Given {
                warm_up,
                measurement,
            } => vec![
                "--warm-up-time".into(),
                warm_up.to_string(),
                "--measurement-time".into(),
                measurement.to_string(),
            ],
        }
    }

    /// As the store and the output record them.
    pub(crate) fn describe(&self) -> serde_json::Value {
        match self {
            Self::Suite => serde_json::json!({"mode": "suite"}),
            Self::Given {
                warm_up,
                measurement,
            } => serde_json::json!({"mode": "given", "warm_up_seconds": warm_up,
                "measurement_seconds": measurement}),
        }
    }

    /// Seconds a case is expected to take in one launch when the store has
    /// no history: the windows plus about 1.5 s of fixture set-up and
    /// analysis. `editor_frames` sets its windows per group (1 s + 4 s),
    /// which Criterion prefers to the command line, so it is expected at
    /// its own; `frame_budget` sets none (Criterion's 3 s + 5 s).
    pub(crate) fn expected_case_seconds(&self, suite: &str) -> f64 {
        const OVERHEAD: f64 = 1.5;
        match (self, suite) {
            (_, "editor_frames") => 1.0 + 4.0 + OVERHEAD,
            (
                Self::Given {
                    warm_up,
                    measurement,
                },
                _,
            ) => warm_up + measurement + OVERHEAD,
            (Self::Suite, _) => 3.0 + 5.0 + OVERHEAD,
        }
    }
}

/// Listed cases by suite, in each executable's order.
pub(crate) type Listings = BTreeMap<String, Vec<String>>;

/// The hash control's verdict on readings `before` and `after` a launch or
/// block (`environment::quality`); a test may set its status.
pub(crate) fn control_quality(
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> serde_json::Value {
    #[allow(unused_mut)]
    let mut control = crate::environment::quality(before, after);
    #[cfg(test)]
    if let Some(status) = testing::next("SPLENS_TEST_CONTROL") {
        // A forced reading is the whole verdict: no real drift with it.
        control["control_median_ratio"] = serde_json::json!(1.0);
        control["status"] = status;
    }
    control
}
