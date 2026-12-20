//! `splens plan` as text: what runs, what does not and why, and how long.
use crate::artifacts::selection_plan::{CaseDisposition, RunKind, SelectionPlan};
use std::fmt::Write;

pub(crate) fn text(plan: &SelectionPlan) -> String {
    let mut out = String::new();
    let kind = match plan.kind {
        RunKind::Full => "full run",
        RunKind::Partial => "partial run",
    };
    let _ = writeln!(
        out,
        "measure {}: {kind}; {} of {} gates run; {} of {} cases selected, {} controls",
        plan.tool,
        plan.gates_run,
        plan.gates_total,
        plan.cases_selected,
        plan.cases_required,
        plan.cases_control
    );
    promises(&mut out, plan);
    let _ = writeln!(out, "Producers: {}", list(&plan.producers));
    let _ = writeln!(
        out,
        "Builds: probes {}; benches {}",
        list(&plan.builds.probes),
        list(&plan.builds.benches)
    );
    let _ = writeln!(
        out,
        "Launches (near-budget repeats and declared minimums add more):"
    );
    for launch in &plan.launches {
        let _ = writeln!(
            out,
            "  {} [{}]: {}",
            launch.executable,
            launch.producer,
            launch.cases.join(", ")
        );
    }
    let _ = writeln!(out, "Controls: {}", plan.controls.note);
    expected(&mut out, plan);
    cases(&mut out, plan);
    let _ = writeln!(out, "Plan digest: {}", plan.digest);
    out
}

fn list(values: &[String]) -> String {
    if values.is_empty() {
        "none".to_owned()
    } else {
        values.join(", ")
    }
}

fn promises(out: &mut String, plan: &SelectionPlan) {
    let _ = writeln!(out, "Promises:");
    for promise in &plan.promises {
        let state = if promise.evaluated {
            "evaluated"
        } else {
            "not evaluated"
        };
        let _ = writeln!(
            out,
            "  {:<16} {state} ({} of {} closure cases run)",
            promise.id, promise.selected_cases, promise.closure_cases
        );
    }
}

fn expected(out: &mut String, plan: &SelectionPlan) {
    let expected = &plan.expected;
    match expected.seconds {
        Some(seconds) => {
            let _ = writeln!(
                out,
                "Expected: {:.1} min of launches, builds not included ({})",
                seconds / 60.0,
                expected.basis
            );
        }
        None => {
            let _ = writeln!(out, "Expected: {}", expected.basis);
        }
    }
    for producer in &expected.producers {
        let seconds = producer
            .seconds
            .map_or_else(|| "no history".to_owned(), |s| format!("{s:.1} s"));
        let missing = if producer.without_history.is_empty() {
            String::new()
        } else {
            format!("; no history for {}", producer.without_history.join(", "))
        };
        let note = producer
            .note
            .as_deref()
            .map_or_else(String::new, |note| format!(" ({note})"));
        let _ = writeln!(out, "  {:<20} {seconds}{note}{missing}", producer.tool);
    }
}

fn cases(out: &mut String, plan: &SelectionPlan) {
    let _ = writeln!(out, "Cases:");
    let order = [
        CaseDisposition::Selected,
        CaseDisposition::Control,
        CaseDisposition::NotSelected,
    ];
    for wanted in order {
        for case in plan.cases.iter().filter(|case| case.disposition == wanted) {
            let name = match case.disposition {
                CaseDisposition::Selected => "selected",
                CaseDisposition::Control => "control",
                CaseDisposition::NotSelected => "not selected",
            };
            let producer = case
                .producer
                .as_deref()
                .map_or_else(String::new, |p| format!(" [{p}]"));
            let _ = writeln!(
                out,
                "  {name:<12} {:<58} {}{producer}",
                case.case_id, case.reason
            );
        }
    }
}
