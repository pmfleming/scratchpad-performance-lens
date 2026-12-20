//! The screen of development frame cases (`measure frames --fast`) and of
//! A/B pairs (`ab --fast`): blocks of one suite's cases, each measured once
//! (one launch, or one AB or BA pair), a block whose hash control moved or
//! whose cases crowd one side repeated once, then only the unexpected cases
//! again (the block's other cases do not run), never more than three times.
use super::observe::{Failure, Kind, Observation, STATUS};
use super::outcome::Outcome;
use super::reference::Reference;
use super::screen::Screen;
use crate::ab::schedule::Block;
use crate::artifacts::fast_screen::{FastPass, Quarantine};
use crate::frames::launch::Launched;
use crate::frames::results::CaseResult;
use crate::frames::DevCase;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};

/// The metric of a development case: the median over a launch's samples of
/// the time per iteration.
pub(crate) const MEDIAN: &str = "median_ns";
/// The metric of an A/B pair: candidate over base.
pub(crate) const RATIO: &str = "pair_ratio";

/// What one block's measurement gave: observations and the hash control
/// around it (status, median ratio).
pub(crate) struct Measured {
    pub(crate) observations: Vec<(String, Observation)>,
    pub(crate) control: (String, Option<f64>),
    pub(crate) seconds: f64,
}

impl Measured {
    /// A block's observations with the hash control verdict around it
    /// (`frames::control_quality`).
    pub(crate) fn new(
        observations: Vec<(String, Observation)>,
        control: &serde_json::Value,
        seconds: f64,
    ) -> Self {
        Self {
            observations,
            control: (
                control["status"].as_str().unwrap_or("unknown").to_owned(),
                control["control_median_ratio"].as_f64(),
            ),
            seconds,
        }
    }
}

/// Measures a block once.
pub(crate) trait Measure {
    /// Measures `block` (only its cases) in `pass` (1 to 3), `attempt` 1 for
    /// a quarantined block's replacement.
    fn measure(&mut self, block: &Block, pass: u32, attempt: u32) -> Result<Measured>;
}

/// A block's unit label.
pub(crate) fn unit(block: &Block) -> String {
    format!("{} block {}", block.suite, block.index)
}

/// A development case's observations in one launch: its median per
/// iteration (with the bench's frame budget as the category) and its
/// status (a missing result, a failed launch, or Markdown work on a
/// Markdown-off case).
pub(crate) fn development(
    case: &DevCase,
    result: Option<&CaseResult>,
    launched: &Launched,
    protocol: &str,
) -> Vec<Observation> {
    let case_id = case.case_id();
    let frames = result.and_then(|r| r.frames.as_ref());
    let value = Observation {
        case_id: case_id.clone(),
        workload: None,
        metric: MEDIAN.into(),
        value: result.map(CaseResult::statistic).filter(|v| v.is_finite()),
        limit: None,
        category: frames
            .and_then(|f| f.over_budget)
            .map(|over| if over { "over" } else { "within" }.into()),
        failure: None,
        protocol: protocol.to_owned(),
        kind: Kind::Development,
    };
    let mut status = value.clone();
    status.metric = STATUS.into();
    status.value = None;
    status.category = None;
    status.failure = failure(result, launched);
    vec![value, status]
}

fn failure(result: Option<&CaseResult>, launched: &Launched) -> Option<Failure> {
    let Some(result) = result else {
        let kind = if launched.timed_out {
            "timeout"
        } else {
            "error"
        };
        return Some(Failure::of(kind, launched.problem().unwrap_or_default()));
    };
    let frames = result.frames.as_ref()?;
    (frames.markdown == Some(false) && !frames.markdown_work_zero).then(|| {
        Failure::of(
            "invariant",
            "Markdown work counted on a Markdown-off case".into(),
        )
    })
}

/// The protocol of a launch's cases: the windows it used and the statistic.
pub(crate) fn protocol(prefix: &str, launched: &Launched) -> String {
    let windows = if launched.windows_honoured == Some(true) {
        "1s+2s"
    } else {
        "suite-windows"
    };
    format!("{prefix}:{windows}:median")
}

/// Runs the screen of `blocks` and leaves what it found in `outcome`.
pub(crate) fn screen(
    measurer: &mut dyn Measure,
    blocks: &[Block],
    references: &BTreeMap<String, Reference>,
    definitions: &BTreeMap<String, String>,
    outcome: &mut Outcome,
) -> Result<()> {
    let all: BTreeSet<String> = definitions.keys().cloned().collect();
    let mut first = Vec::new();
    let mut controls = BTreeMap::new();
    for block in blocks {
        let measured = run(measurer, block, (1, 0), outcome)?;
        controls.insert(unit(block), measured.control.clone());
        first.extend(measured.observations);
    }
    outcome.screen = Screen::judge(references, definitions, &first, &all);
    for block in blocks {
        quarantine(
            measurer,
            block,
            &controls,
            (references, definitions),
            outcome,
        )?;
    }
    for pass in 2..=3 {
        let pending = outcome.screen.pending_cases();
        if pending.is_empty() {
            break;
        }
        for block in only(blocks, &pending) {
            let measured = run(measurer, &block, (pass, 0), outcome)?;
            outcome.screen.record(&measured.observations, &pending);
        }
    }
    Ok(())
}

/// Each block cut to the cases in `cases` (blocks left empty dropped).
pub(crate) fn only(blocks: &[Block], cases: &BTreeSet<String>) -> Vec<Block> {
    blocks
        .iter()
        .map(|block| Block {
            cases: block
                .cases
                .iter()
                .filter(|case| cases.contains(&case.case_id()))
                .cloned()
                .collect(),
            ..block.clone()
        })
        .filter(|block| !block.cases.is_empty())
        .collect()
}

/// Measures one block and records it.
fn run(
    measurer: &mut dyn Measure,
    block: &Block,
    (pass, attempt): (u32, u32),
    outcome: &mut Outcome,
) -> Result<Measured> {
    let measured = measurer.measure(block, pass, attempt)?;
    let cases: BTreeSet<String> = block.cases.iter().map(DevCase::case_id).collect();
    outcome.take((pass, attempt), &cases, &measured.observations);
    outcome.attempted.extend(cases.iter().cloned());
    outcome.passes.push(FastPass {
        pass,
        attempt,
        units: vec![unit(block)],
        scored_cases: cases.into_iter().collect(),
        incidental_cases: Vec::new(),
        seconds: measured.seconds,
        directory: String::new(),
    });
    Ok(measured)
}

/// Repeats a block once when its first pass is not believed; the
/// replacement is scored.
fn quarantine(
    measurer: &mut dyn Measure,
    block: &Block,
    controls: &BTreeMap<String, (String, Option<f64>)>,
    (references, definitions): (&BTreeMap<String, Reference>, &BTreeMap<String, String>),
    outcome: &mut Outcome,
) -> Result<()> {
    let name = unit(block);
    let Some(reason) = controls
        .get(&name)
        .and_then(|control| outcome.screen.crowded_reason(&name, control))
    else {
        return Ok(());
    };
    eprintln!("fast: {name} is quarantined ({reason}); repeating it once");
    let cases: BTreeSet<String> = block.cases.iter().map(DevCase::case_id).collect();
    let replacement = run(measurer, block, (1, 1), outcome)?;
    let redo = Screen::judge(references, definitions, &replacement.observations, &cases);
    let agreed = redo.crowded_reason(&name, &replacement.control).is_some();
    outcome
        .screen
        .adopt(&redo, &replacement.observations, agreed);
    if !agreed {
        outcome.unscore_first(&cases);
    }
    outcome.quarantined.push(Quarantine {
        unit: name,
        reason,
        replacement_agreed: agreed,
    });
    Ok(())
}

/// The Criterion ids (`GROUP/PARAMETER`) of `cases` in `flagged`.
pub(crate) fn flagged_ids(cases: &[DevCase], flagged: &BTreeSet<String>) -> Vec<String> {
    cases
        .iter()
        .filter(|case| flagged.contains(&case.case_id()))
        .map(|case| case.id.clone())
        .collect()
}
