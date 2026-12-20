//! Frames and A/B runs in the run store (schema step 4): a `run` row like
//! any other (so an interrupted run is found abandoned and every finished
//! run is sealed), a `frame_run` row saying what it is, every listed case
//! with its disposition, and launches and case results keyed by the
//! executable's SHA-256. Rows are written between launches, never while one
//! runs.
use super::launch::Launched;
use super::select::Item;
use super::{DevCase, Executable};
use crate::store::host::Host;
use crate::store::record::{self, Ending, NewRun};
use crate::store::rows::{insert, Conflict};
use crate::store::Store;
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

/// What a run is, as it starts.
pub(crate) struct Opening<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) project_root: &'a Path,
    pub(crate) project_name: &'a str,
    pub(crate) arguments: Vec<String>,
    pub(crate) selection: &'a str,
    /// `full` or `partial`; an A/B run is always `partial`.
    pub(crate) kind: &'static str,
    pub(crate) started_at: f64,
    pub(crate) frame_run: FrameRunRow,
    pub(crate) items: &'a [Item],
    /// The run that started this one (a fast screen's full check).
    pub(crate) parent_run_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct FrameRunRow {
    pub(crate) run_id: String,
    pub(crate) purpose: &'static str,
    pub(crate) listing_digest: String,
    pub(crate) windows: Value,
    pub(crate) statistic: &'static str,
    pub(crate) machine_identity: String,
    pub(crate) seed: Option<i64>,
    pub(crate) rounds_cap: Option<i64>,
    pub(crate) block_seconds: Option<f64>,
    pub(crate) threshold_floor: Option<f64>,
    pub(crate) sides: Option<Value>,
    /// The A/B plan: each block's suite and case ids, in order.
    pub(crate) blocks: Option<Value>,
    pub(crate) resumed_from: Option<String>,
}

#[derive(Serialize)]
struct ItemRow<'a> {
    run_id: &'a str,
    case_id: String,
    suite: &'a str,
    criterion_id: &'a str,
    disposition: &'a str,
    reason: &'a str,
}

/// Where a launch stands in its run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Position {
    pub(crate) block: i64,
    pub(crate) round: i64,
    pub(crate) attempt: i64,
    pub(crate) half: i64,
    pub(crate) position: i64,
    /// `measured`, `base` or `candidate`.
    pub(crate) side: &'static str,
}

#[derive(Serialize)]
pub(crate) struct LaunchRow<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) ordinal: i64,
    #[serde(flatten)]
    pub(crate) position: Position,
    pub(crate) suite: &'a str,
    pub(crate) executable_sha256: &'a str,
    pub(crate) arguments: Value,
    pub(crate) started_at: f64,
    pub(crate) seconds: f64,
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) windows_honoured: Option<bool>,
    pub(crate) carried_from: Option<&'a str>,
}

impl<'a> LaunchRow<'a> {
    /// The row of `launched`, a launch of `executable` at `position`.
    pub(crate) fn of(
        run_id: &'a str,
        ordinal: i64,
        position: Position,
        executable: &'a Executable,
        launched: &Launched,
    ) -> Self {
        Self {
            run_id,
            ordinal,
            position,
            suite: &executable.suite,
            executable_sha256: &executable.sha256,
            arguments: serde_json::json!(launched.arguments),
            started_at: launched.started_at,
            seconds: launched.seconds,
            exit_code: launched.exit_code,
            timed_out: launched.timed_out,
            windows_honoured: launched.windows_honoured,
            carried_from: None,
        }
    }
}

#[derive(Serialize)]
struct ResultRow<'a> {
    run_id: &'a str,
    launch: i64,
    case_id: String,
    executable_sha256: &'a str,
    suite: &'a str,
    criterion_id: &'a str,
    sample_count: usize,
    iterations: &'a [f64],
    times_ns: &'a [f64],
    median_ns: f64,
    mean_ns: Option<f64>,
    mean_lower_ns: Option<f64>,
    mean_upper_ns: Option<f64>,
    std_dev_ns: Option<f64>,
    frame_count: Option<i64>,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
    max_ms: Option<f64>,
    over_budget: Option<bool>,
    markdown: Option<bool>,
    markdown_work: Option<&'a Value>,
    markdown_work_zero: Option<bool>,
}

/// Opens `path` and inserts the run (see [`begin`]).
pub(crate) fn open(path: &Path, opening: &Opening<'_>) -> Result<Store> {
    let store = Store::open(path)?;
    begin(&store, opening)?;
    Ok(store)
}

/// Inserts the run, its `frame_run` row and every listed case's
/// disposition, in one transaction.
pub(crate) fn begin(store: &Store, opening: &Opening<'_>) -> Result<()> {
    store.transaction(|store| {
        let identity = crate::store::project::identify(opening.project_root);
        record::project(store, &identity, opening.project_name)?;
        record::run(
            store,
            &NewRun {
                run_id: opening.run_id.to_owned(),
                project_id: identity.project_id,
                source_id: None,
                env_id: None,
                inventory_id: None,
                command: opening.selection.to_owned(),
                arguments: opening.arguments.clone(),
                selection: opening.selection.to_owned(),
                purpose: "measure",
                provenance: "recorded",
                import_id: None,
                host: Host::current(),
                started_at: opening.started_at,
                kind: Some(opening.kind),
                plan_digest: None,
                parent_run_id: opening.parent_run_id.clone(),
            },
        )?;
        insert(store, "frame_run", &opening.frame_run, Conflict::Fail)?;
        items(store, opening.run_id, opening.items)
    })
}

fn items(store: &Store, run_id: &str, items: &[Item]) -> Result<()> {
    for item in items {
        let disposition = if item.selected {
            "selected"
        } else {
            "not_selected"
        };
        insert(
            store,
            "frame_item",
            &ItemRow {
                run_id,
                case_id: item.case.case_id(),
                suite: &item.case.suite,
                criterion_id: &item.case.id,
                disposition,
                reason: &item.reason,
            },
            Conflict::Fail,
        )?;
    }
    Ok(())
}

/// Marks `cases` missing (listed by one side only); inside the caller's
/// transaction.
pub(crate) fn missing(store: &Store, run_id: &str, cases: &[(DevCase, String)]) -> Result<()> {
    for (case, reason) in cases {
        insert(
            store,
            "frame_item",
            &ItemRow {
                run_id,
                case_id: case.case_id(),
                suite: &case.suite,
                criterion_id: &case.id,
                disposition: "missing",
                reason,
            },
            Conflict::Fail,
        )?;
    }
    Ok(())
}

/// One launch and every case it produced; inside the caller's transaction.
pub(crate) fn launch(
    store: &Store,
    row: &LaunchRow<'_>,
    executable: &Executable,
    launched: &Launched,
) -> Result<()> {
    insert(store, "frame_launch", row, Conflict::Fail)?;
    for case in launched.results.values() {
        let frames = case.frames.as_ref();
        let interval = case.mean_interval_ns;
        let result = ResultRow {
            run_id: row.run_id,
            launch: row.ordinal,
            case_id: DevCase::new(&executable.suite, &case.id).case_id(),
            executable_sha256: &executable.sha256,
            suite: &executable.suite,
            criterion_id: &case.id,
            sample_count: case.times_ns.len(),
            iterations: &case.iterations,
            times_ns: &case.times_ns,
            median_ns: case.statistic(),
            mean_ns: case.mean_ns,
            mean_lower_ns: interval.map(|(low, _)| low),
            mean_upper_ns: interval.map(|(_, high)| high),
            std_dev_ns: case.std_dev_ns,
            frame_count: frames.map(|f| f.frame_count),
            p50_ms: frames.and_then(|f| f.p50_ms),
            p95_ms: frames.and_then(|f| f.p95_ms),
            p99_ms: frames.and_then(|f| f.p99_ms),
            max_ms: frames.and_then(|f| f.max_ms),
            over_budget: frames.and_then(|f| f.over_budget),
            markdown: frames.and_then(|f| f.markdown),
            markdown_work: frames.map(|f| &f.markdown_work),
            markdown_work_zero: frames.map(|f| f.markdown_work_zero),
        };
        insert(store, "frame_result", &result, Conflict::Fail)?;
    }
    Ok(())
}

/// Ends the run and seals its rows.
pub(crate) fn finish(store: &Store, run_id: &str, status: &'static str, error: Option<String>) {
    let ending = Ending {
        status,
        ended_at: Some(crate::provenance::timestamp()),
        error,
        ..Ending::default()
    };
    if let Err(error) = store.transaction(|store| record::finish(store, run_id, &ending)) {
        eprintln!("splens: could not finish run {run_id} in the run store: {error:#}");
    }
}

/// The SHA-256 of the machine's stable identity: what must be equal for an
/// interrupted run's blocks to be carried, and for A-against-A history to
/// set a threshold.
pub(crate) fn machine_identity(root: &Path) -> String {
    #[cfg(test)]
    if let Ok(forced) = std::env::var("SPLENS_TEST_MACHINE_IDENTITY") {
        return forced;
    }
    let identity = serde_json::json!({
        "environment": crate::environment::identity(root),
        "host": Host::current().name,
        "cpu": cpu_model(),
        "logical_cpus": std::thread::available_parallelism().map(usize::from).ok(),
    });
    crate::store::sha256_hex(identity.to_string().as_bytes())
}

fn cpu_model() -> Option<String> {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()?
        .lines()
        .find(|line| line.starts_with("model name"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, model)| model.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::{begin, FrameRunRow, Opening};
    use crate::frames::select::Item;
    use crate::frames::DevCase;
    use crate::store::Store;

    fn opening<'a>(
        run_id: &'a str,
        root: &'a std::path::Path,
        kind: &'static str,
        items: &'a [Item],
    ) -> Opening<'a> {
        Opening {
            run_id,
            project_root: root,
            project_name: "fixture",
            arguments: Vec::new(),
            selection: "ab",
            kind,
            started_at: 1.0,
            frame_run: FrameRunRow {
                run_id: run_id.to_owned(),
                purpose: "ab",
                listing_digest: "d".into(),
                windows: serde_json::json!({"mode": "suite"}),
                statistic: crate::frames::results::STATISTIC,
                machine_identity: "m".into(),
                seed: Some(1),
                rounds_cap: Some(3),
                block_seconds: Some(60.0),
                threshold_floor: Some(0.01),
                sides: None,
                blocks: None,
                resumed_from: None,
            },
            items,
            parent_run_id: None,
        }
    }

    #[test]
    fn development_runs_never_carry_promise_outcomes_or_a_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("perf.db")).unwrap();
        let items = [Item {
            case: DevCase::new("editor_frames", "g/a"),
            selected: true,
            reason: "selected".into(),
        }];
        begin(&store, &opening("ab-1", dir.path(), "partial", &items)).unwrap();
        crate::frames::testing::refuses(
            &store,
            &[
            ("INSERT INTO gate_outcome(run_id, kind, gate_id) VALUES('ab-1', 'criterion', 'x')", "no gate outcomes"),
            ("INSERT INTO promise_outcome(run_id, promise_id) VALUES('ab-1', 'many_tabs')", "no promise outcomes"),
            (
                "INSERT INTO baseline(baseline_id, project_id, name, run_id, accepted_at) SELECT 'b', project_id, 'n', run_id, 0 FROM run WHERE run_id = 'ab-1'",
                "never a baseline",
            ),
        ],
        );
        let full = begin(&store, &opening("ab-2", dir.path(), "full", &items)).unwrap_err();
        assert!(format!("{full:#}").contains("never a full run"), "{full:#}");
        let item = store
            .rows(
                "SELECT disposition, case_id FROM frame_item WHERE run_id = 'ab-1'",
                Vec::new(),
            )
            .unwrap();
        assert_eq!(item.len(), 1);
    }
}
