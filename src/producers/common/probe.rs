mod decided;
mod groups;
use crate::artifacts::measure_run::{PhaseKind, PhaseOutcome};
use crate::shared;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(in crate::producers) fn probe_path(bin: &str) -> PathBuf {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    PathBuf::from("target")
        .join("release")
        .join(format!("{bin}{suffix}"))
}

pub(in crate::producers) fn run_probe_object(project_root: &Path, bin: &str) -> Result<Value> {
    let executable = build_probe(project_root, bin)?;
    let span = crate::phases::start(PhaseKind::ProbeLaunch, bin);
    let (output, timed_out, _) = bounded_output(project_root, &executable, &[], &span, None, None)?;
    drop(span);
    anyhow::ensure!(!timed_out, "probe timed out");
    if !output.status.success() {
        bail!("{}", output_text(&output));
    }
    let mut payload: Value = serde_json::from_slice(&output.stdout)?;
    if payload.is_object() {
        if payload["meta"].is_null() {
            payload["meta"] = serde_json::json!({});
        }
        anyhow::ensure!(payload["meta"].is_object(), "probe meta must be an object");
        payload["meta"]["probe_executable"] = serde_json::json!(executable);
        Ok(payload)
    } else {
        bail!("probe returned a non-object payload")
    }
}

pub(in crate::producers) struct ProbeEvents {
    pub events: Vec<Value>,
    pub failure: Option<String>,
}

pub(in crate::producers) fn run_sweeps(
    root: &Path,
    bin: &str,
    scenarios: &[&str],
) -> Result<ProbeEvents> {
    let manifest = std::fs::read(root.join("benches/measurement_manifest.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_default();
    let groups = groups::select(&manifest, bin, scenarios)?;
    let executable = build_probe(root, bin)?;
    Ok(merge_runs(groups.iter().map(|group| {
        let label = group.scenarios.join(", ");
        scenario_runs(root, &executable, bin, group, &manifest)
            .map(|mut result| {
                result.failure = result.failure.map(|error| format!("{label}: {error}"));
                result
            })
            .map_err(|error| anyhow::anyhow!("{label}: {error}"))
    })))
}

fn scenario_runs(
    root: &Path,
    executable: &Path,
    bin: &str,
    group: &groups::Group<'_>,
    manifest: &Value,
) -> Result<ProbeEvents> {
    let requested = requested_launches(
        std::env::var("SPLENS_MIN_INDEPENDENT_LAUNCHES")
            .ok()
            .as_deref(),
    )?;
    let minimum = group
        .scenarios
        .iter()
        .map(|scenario| minimum_launches(manifest, bin, scenario))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .max()
        .unwrap_or(1)
        .max(requested);
    let args: Vec<_> = group
        .scenarios
        .iter()
        .flat_map(|scenario| ["--scenario", *scenario])
        .collect();
    let label = group.scenarios.join(", ");
    let watch = decided::Watch::of(manifest, bin, &group.scenarios)?;
    let run = || {
        let before = crate::environment::control();
        let mut result = run_events(root, executable, &args, &label, group.id, watch.as_ref())?;
        let after = crate::environment::control();
        let mut quality = crate::environment::quality(&before, &after);
        quality["scope"] = serde_json::json!("independent_probe_launch_including_setup");
        for event in &mut result.events {
            event["launch_measurement_quality"] = quality.clone();
            event["shared_fixture_group"] = serde_json::json!(group.id);
            event["launch_scenarios"] = serde_json::json!(group.scenarios);
        }
        validate_group_output(&mut result, group);
        Ok(result)
    };
    let first = run()?;
    let launches = launches_wanted(manifest, bin, group, &first.events, minimum);
    let runs = std::iter::once(Ok(first)).chain((1..launches).map(|_| run()));
    Ok(merge_runs(runs.enumerate().map(|(launch, result)| {
        result.map(|mut result| {
            annotate_launch(
                &mut result.events,
                launch,
                launches,
                bin == "capacity_probe",
            );
            result
        })
    })))
}

/// How many launches a group gets: one under the fast protocol (which
/// explicitly does not meet the manifest's minimum, and says so per case);
/// else three near a budget, and never fewer than the minimum.
fn launches_wanted(
    manifest: &Value,
    bin: &str,
    group: &groups::Group<'_>,
    events: &[Value],
    minimum: usize,
) -> usize {
    if crate::fast::protocol() {
        return 1;
    }
    let near = group
        .scenarios
        .iter()
        .any(|scenario| near_budget(manifest, bin, scenario, events));
    if near { 3 } else { 1 }.max(minimum)
}

fn validate_group_output(result: &mut ProbeEvents, group: &groups::Group<'_>) {
    let missing: Vec<_> = group
        .scenarios
        .iter()
        .filter(|id| {
            !result
                .events
                .iter()
                .any(|event| event["scenario"].as_str() == Some(**id))
        })
        .collect();
    let unexpected = result.events.iter().any(|event| {
        !event["scenario"]
            .as_str()
            .is_some_and(|id| group.scenarios.contains(&id))
    });
    if !missing.is_empty() || unexpected {
        let message =
            format!("probe selection mismatch: missing {missing:?}, unexpected rows: {unexpected}");
        result.failure = Some(
            result
                .failure
                .take()
                .map_or_else(|| message.clone(), |error| format!("{error}; {message}")),
        );
    }
    // Raw stdout remains archived; unsolicited rows cannot become selected evidence.
    result.events.retain(|event| {
        event["scenario"]
            .as_str()
            .is_some_and(|id| group.scenarios.contains(&id))
    });
}

// A reproducibility option, never a retry-until-fast policy. Keep every launch,
// including noisy/failed ones, and never lower the manifest's minimum.
fn requested_launches(value: Option<&str>) -> Result<usize> {
    match value {
        None => Ok(1),
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=16).contains(n))
            .context("SPLENS_MIN_INDEPENDENT_LAUNCHES must be an integer from 1 through 16"),
    }
}

fn minimum_launches(manifest: &Value, bin: &str, scenario: &str) -> Result<usize> {
    let budgets = if bin == "capacity_probe" {
        "capacity_budgets"
    } else {
        "resource_budgets"
    };
    let Some(value) = manifest[budgets][scenario].get("min_independent_launches") else {
        return Ok(1);
    };
    let count = value
        .as_u64()
        .filter(|count| (1..=16).contains(count))
        .context("min_independent_launches must be an integer from 1 through 16")?;
    Ok(count as usize)
}

fn merge_runs(runs: impl IntoIterator<Item = Result<ProbeEvents>>) -> ProbeEvents {
    let mut events = Vec::new();
    let mut failures = Vec::new();
    for run in runs {
        match run {
            Ok(result) => {
                events.extend(result.events);
                failures.extend(result.failure);
            }
            Err(error) => failures.push(error.to_string()),
        }
    }
    ProbeEvents {
        events,
        failure: (!failures.is_empty()).then(|| failures.join("; ")),
    }
}

fn annotate_launch(events: &mut [Value], launch: usize, launches: usize, capacity: bool) {
    for event in events {
        event["launch_index"] = serde_json::json!(launch);
        event["independent_launch_count"] = serde_json::json!(launches);
        if capacity {
            let count = event["expected_repetition_count"].as_u64().unwrap_or(3);
            if let Some(index) = event["repeat_index"].as_u64() {
                event["repeat_index"] = serde_json::json!(index + count * launch as u64);
            }
            event["expected_repetition_count"] = serde_json::json!(count * launches as u64);
        }
    }
}

fn near_budget(manifest: &Value, bin: &str, scenario: &str, events: &[Value]) -> bool {
    let (limit, metric) = if bin == "capacity_probe" {
        (
            manifest["capacity_budgets"][scenario]["threshold_ms"]
                .as_f64()
                .map(|v| v * 1e6),
            "/elapsed_ns",
        )
    } else {
        (
            manifest["resource_budgets"][scenario]["max"].as_f64(),
            manifest["resource_budgets"][scenario]["metric"]
                .as_str()
                .unwrap_or("/elapsed_ns"),
        )
    };
    limit.filter(|v| *v > 0.0).is_some_and(|limit| {
        events
            .iter()
            .filter(|event| event["scenario"] == scenario)
            .any(|event| {
                event
                    .pointer(metric)
                    .and_then(Value::as_f64)
                    .is_some_and(|v| (0.9..=1.1).contains(&(v / limit)))
            })
    })
}

fn bounded_output(
    root: &Path,
    executable: &Path,
    args: &[&str],
    span: &crate::phases::Span,
    group: Option<&str>,
    watch: Option<&decided::Watch>,
) -> Result<(std::process::Output, bool, Option<decided::Decision>)> {
    // File-backed capture avoids pipe deadlocks and retains output after a kill.
    let archive = shared::cargo_target_directory(root).join("splens-probes");
    std::fs::create_dir_all(&archive)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let name = format!(
        "{}-{}-{stamp}",
        executable.file_stem().unwrap_or_default().to_string_lossy(),
        std::process::id()
    );
    let stdout_path = archive.join(format!("{name}.ndjson"));
    let stderr_path = archive.join(format!("{name}.stderr"));
    span.log(stdout_path.to_string_lossy());
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(root)
        .stdout(Stdio::from(std::fs::File::create(&stdout_path)?))
        .stderr(Stdio::from(std::fs::File::create(&stderr_path)?));
    fast_workflow(&mut command, executable);
    let started = (Instant::now(), stamp as f64 / 1e9);
    let (exit, decision) = watched(&mut command, &stdout_path, watch)?;
    crate::launch_log::push(crate::launch_log::LaunchRecord {
        group: group.map(str::to_owned),
        exit_code: exit.status.code(),
        timed_out: exit.timed_out,
        stopped: exit.stopped.then_some("decided_failure"),
        output: Some(stdout_path.clone()),
        stderr: Some(stderr_path.clone()),
        ..crate::launch_log::launched("probe", executable, args, started)
    });
    span.outcome(outcome(&exit));
    Ok((
        std::process::Output {
            status: exit.status,
            stdout: std::fs::read(stdout_path)?,
            stderr: std::fs::read(stderr_path)?,
        },
        exit.timed_out,
        decision.filter(|_| exit.stopped),
    ))
}

/// Under the fast protocol the search workflow probe takes one trial per
/// endpoint (set on that child only), at the full fixture sizes: any
/// inherited workload cap is cleared.
fn fast_workflow(command: &mut Command, executable: &Path) {
    let workflow = executable.file_stem().is_some_and(|stem| {
        stem.to_string_lossy()
            .starts_with("search_workflow_metrics")
    });
    if crate::fast::protocol() && workflow {
        command
            .env("SCRATCHPAD_WORKFLOW_REPETITIONS", "1")
            .env_remove("SCRATCHPAD_WORKFLOW_MAX_TARGETS");
    }
}

/// Runs `command` to its end, its time limit (`SPLENS_PROBE_TIMEOUT_SECS`,
/// default 180 s), or a decided failure `watch` reads in its output.
fn watched(
    command: &mut Command,
    stdout: &Path,
    watch: Option<&decided::Watch>,
) -> Result<(crate::process::ProcessExit, Option<decided::Decision>)> {
    let timeout = Duration::from_secs(
        std::env::var("SPLENS_PROBE_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|s| *s > 0)
            .unwrap_or(180),
    );
    let mut decision = None;
    let mut tail = decided::Tail::new(stdout);
    let mut stop = || {
        let Some(watch) = watch else {
            return false;
        };
        decision = tail
            .lines()
            .iter()
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .find_map(|event| watch.decide(&event));
        decision.is_some()
    };
    let exit = crate::process::run_watched(command, timeout, &mut stop)?;
    Ok((exit, decision))
}

fn outcome(exit: &crate::process::ProcessExit) -> PhaseOutcome {
    match (exit.stopped, exit.timed_out, exit.status.success()) {
        (true, _, _) => PhaseOutcome::StoppedDecidedFailure,
        (_, true, _) => PhaseOutcome::TimedOut,
        (_, _, true) => PhaseOutcome::Ok,
        _ => PhaseOutcome::Failed,
    }
}

/// One probe launch of fixture group `group`, timed as its own span, and
/// the rows it reported.
fn run_events(
    root: &Path,
    executable: &Path,
    args: &[&str],
    label: &str,
    group: Option<&str>,
    watch: Option<&decided::Watch>,
) -> Result<ProbeEvents> {
    let start = Instant::now();
    let span = crate::phases::start(PhaseKind::ProbeLaunch, label);
    if let Some(group) = group {
        span.group(group);
    }
    let (output, timed_out, decision) = bounded_output(root, executable, args, &span, group, watch)
        .with_context(|| label.to_owned())?;
    drop(span);
    let mut result = parse_partial(&output.stdout);
    if let Some(decision) = &decision {
        stopped(&mut result, decision);
    } else if timed_out || !output.status.success() {
        failed(&mut result, &output, timed_out, start);
    } else if result.1.is_some() {
        result.2.push("unfinished step".into());
    }
    if result.0.is_empty() {
        result.2.push("probe returned no measurements".into());
    }
    for event in &mut result.0 {
        event["probe_executable"] = serde_json::json!(executable);
    }
    Ok(ProbeEvents {
        events: result.0,
        failure: (!result.2.is_empty()).then(|| result.2.join("; ")),
    })
}

/// A launch its time limit or its own failure ended: the step it was in is
/// attached as an error with the process's elapsed time, never a success.
fn failed(result: &mut Parsed, output: &std::process::Output, timed_out: bool, start: Instant) {
    let reason = if timed_out {
        "timeout".to_owned()
    } else {
        format!(
            "exit {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
    };
    if let Some(mut event) = result.1.take() {
        event["status"] = serde_json::json!("error");
        event["elapsed_ns"] =
            serde_json::json!(start.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        event["measurement_scope"] = serde_json::json!("failed_process_including_setup");
        event["note"] = serde_json::json!(reason);
        result.0.push(event);
    }
    result.2.push(reason);
}

/// A launch the lens stopped on a decided failure: the repetition that
/// decided it is a real sample; the step it interrupted is not one (larger
/// workloads were not attempted); every row says the launch was stopped.
fn stopped(result: &mut Parsed, decision: &decided::Decision) {
    result.1 = None;
    result.2.push(decision.message());
    for event in &mut result.0 {
        event["launch_stopped"] = decision.record();
    }
}

/// A launch's finished rows, the step it was in when it ended, and what was
/// wrong with its output.
type Parsed = (Vec<Value>, Option<Value>, Vec<String>);

fn parse_partial(bytes: &[u8]) -> Parsed {
    let mut events = Vec::new();
    let mut active = None;
    let mut errors = Vec::new();
    for (index, line) in bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .enumerate()
    {
        match serde_json::from_slice::<Value>(line) {
            Ok(event) if event["event"] == "step_started" => active = Some(event),
            Ok(event) if valid_event(&event) => {
                active = None;
                events.push(event);
            }
            Ok(_) => errors.push(format!(
                "invalid required measurement fields on probe line {}",
                index + 1
            )),
            Err(error) => errors.push(format!("line {}: {error}", index + 1)),
        }
    }
    (events, active, errors)
}

/// The probe executable, from the run's single `cargo build --release` or,
/// outside a run, from Cargo now.
/// The record of the decided failure a launch of these rows was stopped for.
pub(in crate::producers) fn decided_failure(events: &[Value]) -> Option<Value> {
    events
        .iter()
        .find_map(|event| event.get("launch_stopped").cloned())
}

pub(in crate::producers) fn build_probe(root: &Path, bin: &str) -> Result<PathBuf> {
    crate::builds::probe(root, bin)
}

fn valid_event(event: &Value) -> bool {
    event.is_object()
        && event["scenario"].is_string()
        && event["workload_value"].as_u64().is_some()
        && event["step_index"].as_u64().is_some()
        && event["elapsed_ns"].as_u64().is_some_and(|ns| ns > 0)
        && matches!(event["status"].as_str(), Some("ok" | "panic" | "error"))
}

pub(in crate::producers) fn write_probe_artifact(
    output_path: &Path,
    payload: &Value,
    label: &str,
    cli_text: String,
    failure: Option<String>,
) -> Result<()> {
    shared::write_visibility(output_path, payload, label, cli_text)?;
    if let Some(error) = failure {
        bail!("{error}");
    }
    Ok(())
}

pub(in crate::producers) fn output_text(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[cfg(all(test, unix))]
mod stop_tests {
    use super::decided::Watch;
    use serde_json::json;

    /// A stand-in probe: prints one finished repetition taking `ratio`
    /// times the 100 ms budget, starts the next, waits as long as its first
    /// argument says, then finishes it.
    fn probe(directory: &std::path::Path, ratio: u64) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let first = json!({"scenario": "many", "workload_value": 2048, "step_index": 0, "repeat_index": 0,
            "elapsed_ns": ratio * 100_000_000, "status": "ok"});
        let next = json!({"event": "step_started", "scenario": "many", "workload_value": 2048, "step_index": 0});
        let last = json!({"scenario": "many", "workload_value": 2048, "step_index": 0, "repeat_index": 1,
            "elapsed_ns": 100_000, "status": "ok"});
        let path = directory.join(format!("probe-{ratio}"));
        let script =
            format!("#!/bin/sh\necho '{first}'\necho '{next}'\nsleep \"$1\"\necho '{last}'\n");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn a_launch_stops_once_its_failure_is_decided_and_says_so() {
        let root = tempfile::tempdir().unwrap();
        let manifest = json!({"decided_failure_factor": 10,
            "capacity_budgets": {"many": {"threshold_ms": 100}}});
        let watch = Watch::of(&manifest, "capacity_probe", &["many"]).unwrap();
        let started = std::time::Instant::now();
        let (result, launches) = crate::launch_log::with_log(|| {
            let probe = probe(root.path(), 11);
            let result =
                super::run_events(root.path(), &probe, &["30"], "many", None, watch.as_ref());
            (result.unwrap(), crate::launch_log::take())
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(result.events.len(), 1, "the interrupted step is no sample");
        assert_eq!(
            result.events[0]["launch_stopped"]["reason"],
            "decided_failure"
        );
        assert_eq!(result.events[0]["launch_stopped"]["factor"], 10.0);
        assert!(result.failure.unwrap().contains("decided failure"));
        assert_eq!(launches[0].stopped, Some("decided_failure"));
        assert!(!launches[0].timed_out);
        // Nine times over is not decided: the launch runs to its end.
        let probe = probe(root.path(), 9);
        let result =
            super::run_events(root.path(), &probe, &["1"], "many", None, watch.as_ref()).unwrap();
        assert_eq!(result.events.len(), 2);
        assert!(result
            .events
            .iter()
            .all(|event| event.get("launch_stopped").is_none()));
        assert_eq!(result.failure, None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn requested_launch_count_is_bounded_and_explicit() {
        assert_eq!(super::requested_launches(None).unwrap(), 1);
        assert_eq!(super::requested_launches(Some("3")).unwrap(), 3);
        for value in ["", "0", "17", "1.5", "invalid"] {
            assert!(super::requested_launches(Some(value)).is_err());
        }
    }

    #[test]
    fn declared_minimum_runs_are_enforced_even_away_from_a_budget() {
        use serde_json::json;
        assert_eq!(
            super::minimum_launches(&json!({}), "resource_probe", "cold").unwrap(),
            1
        );
        let mut manifest = json!({"resource_budgets":{"cold":{"min_independent_launches":3}}});
        assert_eq!(
            super::minimum_launches(&manifest, "resource_probe", "cold").unwrap(),
            3
        );
        for invalid in [json!(0), json!(17), json!(1.5), json!(null)] {
            manifest["resource_budgets"]["cold"]["min_independent_launches"] = invalid;
            assert!(super::minimum_launches(&manifest, "resource_probe", "cold").is_err());
        }
    }
    #[test]
    fn shared_launch_budgets_and_partial_output_stay_scenario_specific() {
        use serde_json::json;
        let manifest = json!({"resource_budgets":{"a":{"max":100,"metric":"/elapsed_ns"},"b":{"max":1000,"metric":"/elapsed_ns"}}});
        let rows = vec![
            json!({"scenario":"a","elapsed_ns":95}),
            json!({"scenario":"b","elapsed_ns":100}),
        ];
        assert!(super::near_budget(&manifest, "resource_probe", "a", &rows));
        assert!(!super::near_budget(&manifest, "resource_probe", "b", &rows));
        let group = super::groups::Group {
            id: Some("fixture"),
            scenarios: vec!["a", "missing"],
        };
        let mut result = super::ProbeEvents {
            events: rows,
            failure: Some("original failure".into()),
        };
        super::validate_group_output(&mut result, &group);
        assert_eq!(result.events.len(), 1);
        let failure = result.failure.unwrap();
        assert!(failure.contains("original failure"));
        assert!(failure.contains("missing"));
        assert!(failure.contains("unexpected rows: true"));
    }
}

#[cfg(test)]
mod fast_tests {
    use serde_json::json;

    #[test]
    fn the_fast_protocol_launches_once_and_the_normal_one_is_unchanged() {
        let manifest = json!({"resource_budgets": {"a": {"max": 100, "metric": "/elapsed_ns"}}});
        let group = super::groups::Group {
            id: None,
            scenarios: vec!["a"],
        };
        let near = vec![json!({"scenario": "a", "elapsed_ns": 95})];
        let far = vec![json!({"scenario": "a", "elapsed_ns": 10})];
        // Normal: three near a budget, the manifest's minimum otherwise.
        assert_eq!(
            super::launches_wanted(&manifest, "resource_probe", &group, &near, 1),
            3
        );
        assert_eq!(
            super::launches_wanted(&manifest, "resource_probe", &group, &far, 1),
            1
        );
        assert_eq!(
            super::launches_wanted(&manifest, "resource_probe", &group, &far, 4),
            4
        );
        // Fast: one process, whatever the budget or minimum says.
        crate::fast::with_protocol(|| {
            assert_eq!(
                super::launches_wanted(&manifest, "resource_probe", &group, &near, 4),
                1
            );
        });
    }
}
