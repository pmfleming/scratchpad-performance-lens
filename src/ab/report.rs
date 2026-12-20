//! The end of an A/B run: each case's comparison and verdict, the table for
//! people (or JSON), the artifact, the store's verdict rows, the exit
//! status. Also the plan's and the start's text.
use super::history::Threshold;
use super::resume::Carry;
use super::run::Setup;
use super::samples::rounds_by_case;
use super::stats::{self, Round};
use crate::artifacts::ab_comparison::{
    AbCase, AbComparisonArtifact, AbSide, AbStatus, CarriedBlock, MissingCase, SCHEMA_VERSION,
};
use crate::artifacts::frame_cases::{ExecutableRecord, FrameRequest, GlobMatch, WindowsRecord};
use crate::cli::scope::ExitStatus;
use crate::frames::{DevCase, Windows, NOT_EVIDENCE};
use crate::store::rows::{insert, Conflict};
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;
use turso::Value as Sql;

/// How the run ended, for its report.
pub(super) struct Ending<'a> {
    pub(super) run_id: &'a str,
    pub(super) thresholds: &'a BTreeMap<String, Threshold>,
    pub(super) wall_seconds: f64,
    /// The error that stopped the rounds early, if one did.
    pub(super) stopped: Option<anyhow::Error>,
    pub(super) problems: Vec<String>,
    pub(super) carry: Option<&'a Carry>,
    pub(super) rounds_cap: usize,
    pub(super) block_seconds: f64,
    pub(super) allow_missing: bool,
    pub(super) json: bool,
}

/// `splens plan ab`'s text.
pub(super) fn plan_text(setup: &Setup, rounds_cap: u64) -> String {
    let mut text = format!("ab: {NOT_EVIDENCE}\n");
    text.push_str(&sides_text(setup));
    for (pattern, matched) in &setup.selection.globs {
        text.push_str(&format!("--case-glob {pattern}: {} cases\n", matched.len()));
    }
    text.push_str(&format!(
        "{} cases compared in {} blocks; {} selected cases listed by one side only\n",
        setup.compared.len(),
        setup.blocks.len(),
        setup.missing.len()
    ));
    for block in &setup.blocks {
        let ids: Vec<String> = block.cases.iter().map(|case| case.id.clone()).collect();
        text.push_str(&format!(
            "  block {} ({}): {}\n",
            block.index,
            block.suite,
            ids.join(" ")
        ));
    }
    for (case, side) in &setup.missing {
        text.push_str(&format!(
            "  missing: {} (listed by the {side} only)\n",
            case.case_id()
        ));
    }
    let round = setup.round_seconds();
    text.push_str(&format!(
        "expected: {:.1} min for one ABBA round; up to {:.1} min if every case needed all {rounds_cap} rounds; seed {}\n",
        round / 60.0,
        round * rounds_cap as f64 / 60.0,
        setup.seed
    ));
    text
}

fn sides_text(setup: &Setup) -> String {
    let mut text = String::new();
    for side in [&setup.base, &setup.candidate] {
        for executable in &side.executables {
            text.push_str(&format!(
                "{:<9} {:<13} {} ({})\n",
                side.label,
                executable.suite,
                &executable.sha256[..12],
                executable.path.display()
            ));
        }
    }
    text.push_str(&format!("windows: {}\n", windows_text(setup.windows)));
    text
}

fn windows_text(windows: Windows) -> String {
    match windows {
        Windows::Suite => "each suite's own".into(),
        Windows::Given { warm_up, measurement } => format!(
            "{warm_up} s warm-up + {measurement} s measurement asked (a suite that sets its windows per group keeps its own)"
        ),
    }
}

/// What the run says as it starts.
pub(super) fn announce(setup: &Setup, run_id: &str, carry: Option<&Carry>, rounds_cap: u64) {
    eprint!("{}", sides_text(setup));
    eprintln!(
        "ab {run_id}: {} cases in {} blocks, seed {}, up to {rounds_cap} rounds, about {:.1} min a round ({NOT_EVIDENCE})",
        setup.compared.len(),
        setup.blocks.len(),
        setup.seed,
        setup.round_seconds() / 60.0
    );
    if let Some(carry) = carry {
        match &carry.refused {
            Some(why) => eprintln!("ab: --resume {}: nothing is carried: {why}", carry.from),
            None => eprintln!(
                "ab: --resume {}: its complete blocks are carried",
                carry.from
            ),
        }
    }
}

/// One case's comparison and verdict.
fn case_result(
    case: &DevCase,
    rounds: Option<&Vec<Round>>,
    threshold: &Threshold,
    seed: u64,
) -> AbCase {
    let comparison =
        rounds.and_then(|rounds| stats::compare(rounds, stats::case_seed(seed, &case.case_id())));
    let mut result = AbCase {
        case_id: case.case_id(),
        suite: case.suite.clone(),
        criterion_id: case.id.clone(),
        rounds: rounds.map_or(0, Vec::len),
        threshold: threshold.value,
        threshold_source: threshold.source.clone(),
        verdict: "failed".into(),
        note: Some("no complete round: see the run's problems".into()),
        ..AbCase::default()
    };
    if let Some(comparison) = comparison {
        result.ratio = Some(comparison.ratio);
        result.lower = Some(comparison.lower);
        result.upper = Some(comparison.upper);
        result.base_first_ratio = Some(comparison.base_first_ratio);
        result.candidate_first_ratio = Some(comparison.candidate_first_ratio);
        result.verdict = stats::verdict(comparison.lower, comparison.upper, threshold.value)
            .name()
            .into();
        result.note = None;
    }
    result
}

/// The two orders differ by more than twice the threshold.
fn orders_disagree(case: &AbCase) -> bool {
    match (case.base_first_ratio, case.candidate_first_ratio) {
        (Some(base_first), Some(candidate_first)) => {
            (base_first.ln() - candidate_first.ln()).abs() > 2.0 * (1.0 + case.threshold).ln()
        }
        _ => false,
    }
}

/// Ends the run: compares, reports, stores, and returns its exit status.
pub(super) fn end(
    store: &Store,
    setup: &Setup,
    directory: &Path,
    ending: &Ending<'_>,
) -> Result<()> {
    let rounds = rounds_by_case(store, ending.run_id)?;
    let fallback = Threshold {
        value: super::history::DEFAULT,
        source: "default".into(),
    };
    let mut cases: Vec<AbCase> = setup
        .compared
        .iter()
        .map(|case| {
            let threshold = ending.thresholds.get(&case.case_id()).unwrap_or(&fallback);
            case_result(case, rounds.get(&case.case_id()), threshold, setup.seed)
        })
        .collect();
    cases.sort_by(|a, b| {
        let key = |case: &AbCase| case.ratio.unwrap_or(f64::NEG_INFINITY);
        key(b).total_cmp(&key(a))
    });
    let artifact = artifact(store, setup, ending, cases)?;
    std::fs::create_dir_all(directory)?;
    let bytes = serde_json::to_vec_pretty(&artifact)?;
    std::fs::write(directory.join("ab_comparison.json"), &bytes)?;
    store.transaction(|store| {
        verdicts(store, ending.run_id, &artifact.cases)?;
        crate::store::record::file(
            store,
            ending.run_id,
            "ab_comparison.json",
            "artifact",
            &bytes,
        )
    })?;
    let status = if ending.stopped.is_some() {
        "failed"
    } else {
        "completed"
    };
    let error = ending.stopped.as_ref().map(|error| format!("{error:#}"));
    crate::frames::store::finish(store, ending.run_id, status, error);
    if ending.json {
        println!("{}", String::from_utf8_lossy(&bytes));
    } else {
        print!("{}", text(&artifact));
        println!("Run directory: {}", directory.display());
    }
    exit(&artifact.status)
}

fn artifact(
    store: &Store,
    setup: &Setup,
    ending: &Ending<'_>,
    cases: Vec<AbCase>,
) -> Result<AbComparisonArtifact> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for case in &cases {
        *counts.entry(case.verdict.clone()).or_default() += 1;
    }
    let orders: Vec<String> = cases
        .iter()
        .filter(|case| orders_disagree(case))
        .map(|case| case.case_id.clone())
        .collect();
    let (launches, honoured) = launch_summary(store, ending.run_id)?;
    let carried = carried(store, ending.run_id)?;
    let mut artifact = AbComparisonArtifact {
        schema_version: SCHEMA_VERSION,
        purpose: "ab".into(),
        note: NOT_EVIDENCE.into(),
        run_id: ending.run_id.to_owned(),
        base: side(&setup.base),
        candidate: side(&setup.candidate),
        request: request(setup),
        statistic: crate::frames::results::STATISTIC.into(),
        interval_method: stats::INTERVAL_METHOD.into(),
        windows: windows_record(setup.windows),
        windows_honoured: honoured,
        seed: setup.seed,
        rounds_cap: ending.rounds_cap,
        block_seconds: ending.block_seconds,
        blocks: setup.blocks.len(),
        launches,
        wall_seconds: ending.wall_seconds,
        resumed_from: ending.carry.map(|carry| carry.from.clone()),
        spans_boot: carried.iter().any(|block| block.other_boot),
        carried,
        counts,
        orders_disagree: orders,
        missing: setup
            .missing
            .iter()
            .map(|(case, side)| MissingCase {
                case_id: case.case_id(),
                listed_by: side.clone(),
            })
            .collect(),
        cases,
        status: AbStatus::default(),
    };
    artifact.status = status(&artifact, ending);
    Ok(artifact)
}

fn side(side: &super::sides::Side) -> AbSide {
    AbSide {
        label: side.label.clone(),
        origin: side.origin.clone(),
        executables: side
            .executables
            .iter()
            .map(|e| ExecutableRecord {
                suite: e.suite.clone(),
                path: e.path.display().to_string(),
                sha256: e.sha256.clone(),
                length_bytes: e.length,
            })
            .collect(),
    }
}

fn request(setup: &Setup) -> FrameRequest {
    let globs = setup
        .selection
        .globs
        .iter()
        .map(|(pattern, matched)| GlobMatch {
            pattern: pattern.clone(),
            matched: matched.clone(),
        })
        .collect();
    FrameRequest {
        benches: setup.request.benches.clone(),
        cases: setup.request.cases.clone(),
        case_globs: globs,
    }
}

pub(super) fn windows_record(windows: Windows) -> WindowsRecord {
    match windows {
        Windows::Suite => WindowsRecord {
            mode: "suite".into(),
            ..WindowsRecord::default()
        },
        Windows::Given {
            warm_up,
            measurement,
        } => WindowsRecord {
            mode: "given".into(),
            warm_up_seconds: Some(warm_up),
            measurement_seconds: Some(measurement),
        },
    }
}

/// How many launches the run holds, and whether the given windows were
/// used (`false` when any launch measured longer than asked).
fn launch_summary(store: &Store, run_id: &str) -> Result<(usize, Option<bool>)> {
    let rows = store.rows(
        "SELECT COUNT(*), MIN(windows_honoured), MAX(windows_honoured) FROM frame_launch WHERE run_id = ?1",
        vec![Sql::Text(run_id.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Ok((0, None));
    };
    let count = as_number(&row[0]).unwrap_or(0.0) as usize;
    let honoured = as_number(&row[1]).map(|lowest| lowest > 0.0);
    Ok((count, honoured))
}

fn carried(store: &Store, run_id: &str) -> Result<Vec<CarriedBlock>> {
    let boot = crate::store::host::Host::current().boot_id;
    let rows = store.rows(
        "SELECT block, round, attempt, carried_from, boot_id FROM ab_block \
         WHERE run_id = ?1 AND carried_from IS NOT NULL ORDER BY block, round, attempt",
        vec![Sql::Text(run_id.to_owned())],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let number = |index: usize| as_number(&row[index]).unwrap_or(-1.0) as i64;
            CarriedBlock {
                block: number(0),
                round: number(1),
                attempt: number(2),
                from_run: as_text(&row[3]).unwrap_or_default(),
                other_boot: as_text(&row[4]) != boot,
            }
        })
        .collect())
}

/// The exit status and its reasons: 1 when a case is slower; else 3 when
/// the comparison is not usable; else 0.
fn status(artifact: &AbComparisonArtifact, ending: &Ending<'_>) -> AbStatus {
    let mut reasons: Vec<String> = ending
        .stopped
        .iter()
        .map(|error| format!("the run stopped early: {error:#}"))
        .collect();
    reasons.extend(ending.problems.iter().cloned());
    if !artifact.missing.is_empty() && !ending.allow_missing {
        reasons.push(format!(
            "{} selected cases are listed by one side only (--allow-missing compares the rest)",
            artifact.missing.len()
        ));
    }
    let failed = artifact.counts.get("failed").copied().unwrap_or(0);
    if failed > 0 {
        reasons.push(format!("{failed} cases have no complete round"));
    }
    let slower = artifact.counts.get("slower").copied().unwrap_or(0);
    let exit_code = if slower > 0 {
        reasons.insert(0, format!("{slower} cases are slower"));
        1
    } else if reasons.is_empty() {
        0
    } else {
        3
    };
    AbStatus { exit_code, reasons }
}

#[derive(serde::Serialize)]
struct VerdictRow<'a> {
    run_id: &'a str,
    case_id: &'a str,
    suite: &'a str,
    criterion_id: &'a str,
    rounds: usize,
    ratio: Option<f64>,
    lower: Option<f64>,
    upper: Option<f64>,
    base_first_ratio: Option<f64>,
    candidate_first_ratio: Option<f64>,
    threshold: f64,
    threshold_source: &'a str,
    verdict: &'a str,
    note: Option<&'a str>,
}

fn verdicts(store: &Store, run_id: &str, cases: &[AbCase]) -> Result<()> {
    for case in cases {
        let row = VerdictRow {
            run_id,
            case_id: &case.case_id,
            suite: &case.suite,
            criterion_id: &case.criterion_id,
            rounds: case.rounds,
            ratio: case.ratio,
            lower: case.lower,
            upper: case.upper,
            base_first_ratio: case.base_first_ratio,
            candidate_first_ratio: case.candidate_first_ratio,
            threshold: case.threshold,
            threshold_source: &case.threshold_source,
            verdict: &case.verdict,
            note: case.note.as_deref(),
        };
        insert(store, "ab_verdict", &row, Conflict::Fail)?;
    }
    Ok(())
}

fn percent(ratio: Option<f64>) -> String {
    ratio.map_or_else(|| "-".into(), |r| format!("{:+.2}%", (r - 1.0) * 100.0))
}

/// The table for people: cases by effect, then counts, then the cases whose
/// orders disagree, what is missing and carried, and the status.
pub(super) fn text(artifact: &AbComparisonArtifact) -> String {
    let mut text = format!(
        "ab {}: candidate/base on {} cases, {} launches, {:.1} min ({})\n",
        artifact.run_id,
        artifact.cases.len(),
        artifact.launches,
        artifact.wall_seconds / 60.0,
        artifact.note
    );
    if artifact.windows_honoured == Some(false) {
        text.push_str("windows: a suite measured at its own windows (it sets them per group); the same on both sides\n");
    }
    text.push_str(&format!(
        "{:<62} {:>8} {:>20} {:>8} {:>8} {:>2} {:>6}  verdict\n",
        "case", "ratio", "interval", "A first", "B first", "r", "T"
    ));
    for case in &artifact.cases {
        let interval = format!("[{}, {}]", percent(case.lower), percent(case.upper));
        text.push_str(&format!(
            "{:<62} {:>8} {:>20} {:>8} {:>8} {:>2} {:>5.1}%  {}\n",
            case.case_id.trim_start_matches("development/"),
            percent(case.ratio),
            interval,
            percent(case.base_first_ratio),
            percent(case.candidate_first_ratio),
            case.rounds,
            case.threshold * 100.0,
            case.verdict
        ));
    }
    let counts: Vec<String> = artifact
        .counts
        .iter()
        .map(|(verdict, n)| format!("{verdict} {n}"))
        .collect();
    text.push_str(&format!("verdicts: {}\n", counts.join(", ")));
    text.push_str(&list(
        "orders disagree (more than twice T apart)",
        &artifact.orders_disagree,
    ));
    let missing: Vec<String> = artifact
        .missing
        .iter()
        .map(|m| format!("{} (listed by the {} only)", m.case_id, m.listed_by))
        .collect();
    text.push_str(&list("missing on one side", &missing));
    if let Some(from) = &artifact.resumed_from {
        text.push_str(&format!(
            "resumed from {from}: {} block attempts carried{}\n",
            artifact.carried.len(),
            if artifact.spans_boot {
                "; the comparison spans a restart of the machine"
            } else {
                ""
            }
        ));
    }
    for reason in &artifact.status.reasons {
        text.push_str(&format!("status: {reason}\n"));
    }
    text
}

fn list(title: &str, items: &[String]) -> String {
    if items.is_empty() {
        return format!("{title}: none\n");
    }
    format!("{title}:\n  {}\n", items.join("\n  "))
}

fn exit(status: &AbStatus) -> Result<()> {
    if status.exit_code == 0 {
        return Ok(());
    }
    Err(anyhow::Error::new(ExitStatus {
        code: status.exit_code,
        message: String::new(),
    }))
}
