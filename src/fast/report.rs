//! A fast screen's outputs: the joined row per coordinate (reference and
//! band, every observation, the word, the full check's result), the exit
//! status, the first and last lines, `fast-screen.md` and the terminal
//! summary.
use super::judge::{self, Basis};
use super::observe::Observation;
use super::screen::{Entry, Screen, Word};
use super::vote::Mark;
use crate::artifacts::fast_screen::{ChildResult, FastRow, FastScreen, FastStatus, RowReference};
use std::collections::BTreeMap;

/// The first line of a fast run's output.
pub(crate) fn headline(tool: &str, selected: usize, screen_only: bool) -> String {
    let next = if screen_only {
        "full check printed, not run"
    } else {
        "automatic focused full check"
    };
    format!(
        "FAST SCREEN | {tool} | {selected} selected | {} | {next}",
        super::NOT_EVIDENCE
    )
}

/// The full check's observations of one run, by coordinate.
pub(crate) struct Child<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) observations: &'a BTreeMap<String, Observation>,
}

/// Every coordinate as a row, flagged first, then known, unreferenced,
/// transient and expected.
pub(crate) fn rows(screen: &Screen, now: f64, child: Option<&Child<'_>>) -> Vec<FastRow> {
    let mut rows: Vec<(u8, FastRow)> = screen
        .entries
        .values()
        .map(|entry| (rank(entry.word()), row(entry, now, child)))
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.coordinate.cmp(&b.1.coordinate)));
    rows.into_iter().map(|(_, row)| row).collect()
}

fn rank(word: Word) -> u8 {
    match word {
        Word::NewFailure | Word::Changed | Word::Unresolved => 0,
        Word::Known => 1,
        Word::Transient => 2,
        Word::Unreferenced => 3,
        Word::Expected => 4,
    }
}

fn row(entry: &Entry, now: f64, child: Option<&Child<'_>>) -> FastRow {
    let flagged = entry.word().flagged();
    FastRow {
        coordinate: entry.coordinate.clone(),
        case_id: entry.case_id.clone(),
        word: entry.word().name().into(),
        side: entry.side(),
        reason: entry.reason(),
        protocol: entry.protocol.clone(),
        reference: entry.reference.as_ref().map(|r| {
            let band = r.band();
            RowReference {
                reference_id: r.reference_id.clone(),
                value: r.value,
                lower: band.map(|b| b.lower()),
                upper: band.map(|b| b.upper()),
                factor: r.half_width.exp(),
                category: r.category.clone(),
                label: r.label(now),
                source_run_id: r.source_run_id.clone(),
                unstable: r.unstable,
            }
        }),
        observations: entry.values.clone(),
        marks: entry.marks.iter().map(Mark::name).collect(),
        budget: entry.limit,
        child: child.filter(|_| flagged).map(|child| {
            join(
                entry,
                child.observations.get(&entry.coordinate),
                child.run_id,
            )
        }),
    }
}

/// What the full check's observation says about a flagged coordinate:
/// outside on the same side (or the same budget category, or still failing)
/// confirms; inside clears; anything else, or another protocol, is
/// incomparable.
pub(crate) fn join(entry: &Entry, seen: Option<&Observation>, run_id: &str) -> ChildResult {
    let result = |verdict: &str, detail: String| ChildResult {
        run_id: run_id.to_owned(),
        value: seen.and_then(|o| o.value),
        category: seen.and_then(|o| o.category.clone()),
        verdict: verdict.into(),
        detail,
    };
    let Some(seen) = seen else {
        return result("incomparable", "not in the full check".into());
    };
    if entry.word() == Word::NewFailure {
        return match &seen.failure {
            Some(failure) => result("confirms", failure.describe()),
            None => result("clears", "no failure in the full check".into()),
        };
    }
    let Some((basis, trigger)) = entry.first.trigger() else {
        return result("incomparable", "nothing to confirm".into());
    };
    let protocol = entry.reference.as_ref().map(|r| r.protocol.as_str());
    if basis == Basis::Band && protocol != Some(seen.protocol.as_str()) {
        return result(
            "incomparable",
            format!("the full check measures under {}", seen.protocol),
        );
    }
    let mark = judge::mark(basis, entry.reference.as_ref(), Some(seen));
    match mark {
        _ if mark == *trigger => result("confirms", mark.name()),
        Mark::Inside => result("clears", "inside".into()),
        other => result("incomparable", other.name()),
    }
}

/// Whether a trigger's side is adverse: slower, over budget, missing.
pub(crate) fn adverse(side: Option<&str>) -> bool {
    matches!(
        side,
        Some("slower" | "missing" | "budget over" | "budget fail" | "budget uncertain")
    )
}

/// The exit status: 1 a confirmed worsening, a new failure or a
/// correctness fault; 3 not usable, unresolved, or a check that could not
/// run; 0 otherwise (known failures and unreferenced cases are listed, a
/// confirmed speedup is reported). `problems` make it unusable.
pub(crate) fn status(rows: &[FastRow], problems: &[String]) -> FastStatus {
    let mut status = FastStatus::default();
    for row in rows {
        let (code, reason) = row_status(row);
        if code == 0 {
            continue;
        }
        status.reasons.push(format!("{}: {reason}", row.coordinate));
        status.exit_code = worse(status.exit_code, code);
    }
    for problem in problems {
        status.reasons.push(problem.clone());
        status.exit_code = worse(status.exit_code, 3);
    }
    status
}

/// 1 outranks 3 outranks 0.
fn worse(a: i32, b: i32) -> i32 {
    let rank = |code: i32| match code {
        1 => 2,
        3 => 1,
        _ => 0,
    };
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

fn row_status(row: &FastRow) -> (i32, String) {
    let child = row.child.as_ref().map(|c| c.verdict.as_str());
    let adverse = adverse(row.side.as_deref());
    match (row.word.as_str(), child) {
        ("new_failure", Some("confirms")) => (1, format!("new failure confirmed: {}", row.reason)),
        ("new_failure", Some(_)) => (
            3,
            format!("failed once, not in the full check: {}", row.reason),
        ),
        ("new_failure", None) => (1, format!("new failure: {}", row.reason)),
        ("changed", Some("clears")) => (0, String::new()),
        ("changed", _) if adverse => (
            1,
            format!("confirmed {}", row.side.as_deref().unwrap_or("change")),
        ),
        ("unresolved", Some("confirms")) if adverse => (1, "confirmed by the full check".into()),
        ("unresolved", Some("clears")) => (0, String::new()),
        ("unresolved", _) => (3, format!("unresolved: {}", row.reason)),
        _ => (0, String::new()),
    }
}

/// The last line: `FAST SCREEN | 93/93 attempted | 31 unreferenced | …`.
pub(crate) fn last_line(screen: &FastScreen) -> String {
    let count = |word: &str| screen.counts.get(word).copied().unwrap_or(0);
    let cases = |word: &str| -> usize {
        let mut cases: Vec<&str> = screen
            .rows
            .iter()
            .filter(|row| row.word == word)
            .map(|row| row.case_id.as_str())
            .collect();
        cases.dedup();
        cases.len()
    };
    let slower = screen
        .rows
        .iter()
        .filter(|row| row.word == "changed" && adverse(row.side.as_deref()))
        .count();
    let flagged = count("changed") + count("unresolved") + count("new_failure");
    format!(
        "FAST SCREEN | {}/{} attempted | {} unreferenced | {} known | {flagged} flagged | {slower} confirmed slower | exit {} | run {}",
        screen.attempted,
        screen.selected,
        cases("unreferenced"),
        cases("known"),
        screen.status.exit_code,
        screen.run_id
    )
}

fn number(value: Option<f64>) -> String {
    value.map_or_else(|| "-".into(), |v| format!("{v:.4}"))
}

fn observations(row: &FastRow) -> String {
    row.observations
        .iter()
        .map(|v| number(*v))
        .collect::<Vec<_>>()
        .join(", ")
}

fn reference_text(row: &FastRow) -> String {
    row.reference.as_ref().map_or_else(
        || "none".into(),
        |r| {
            format!(
                "{} [{} – {}] ({})",
                number(r.value),
                number(r.lower),
                number(r.upper),
                r.label
            )
        },
    )
}

fn child_text(row: &FastRow) -> String {
    row.child.as_ref().map_or_else(String::new, |c| {
        format!("{} ({}, {})", c.verdict, number(c.value), c.detail)
    })
}

/// `fast-screen.md`.
pub(crate) fn markdown(screen: &FastScreen) -> String {
    let mut text = format!("# {}\n\n", screen.headline);
    text.push_str("A fast screen is not promise evidence: it measured each case once and repeated only what it did not expect.\n\n");
    if let Some(highlight) = &screen.factor_failures {
        text.push_str(&crate::highlight::markdown(highlight));
    }
    if let Some(rates) = &screen.error_rates {
        text.push_str(&format!(
            "How wrong it can be: {}.\n\n",
            super::rates::line(rates)
        ));
    }
    text.push_str("| Coordinate | Word | Side | Reference [band] | Observations | Full check | Why |\n|---|---|---|---|---|---|---|\n");
    for row in screen.rows.iter().filter(|row| row.word != "expected") {
        text.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {} | {} |\n",
            row.coordinate,
            row.word,
            row.side.as_deref().unwrap_or(""),
            reference_text(row),
            observations(row),
            child_text(row),
            row.reason.replace('|', "/")
        ));
    }
    let expected = screen
        .rows
        .iter()
        .filter(|row| row.word == "expected")
        .count();
    text.push_str(&format!(
        "\n{expected} coordinates expected (in `fast-screen.json`).\n"
    ));
    for quarantine in &screen.quarantined {
        text.push_str(&format!(
            "\nQuarantined: {} ({}); the replacement {}.\n",
            quarantine.unit,
            quarantine.reason,
            if quarantine.replacement_agreed {
                "showed the same, so those cases were seen twice"
            } else {
                "was scored instead"
            }
        ));
    }
    if let Some(check) = &screen.full_check {
        text.push_str(&format!("\nFull check: `{}`", check.command));
        if let Some(run) = &check.run_id {
            text.push_str(&format!(" (run {run}, exit {:?})", check.exit_code));
        }
        text.push('\n');
    }
    for reason in &screen.status.reasons {
        text.push_str(&format!("\n- {reason}"));
    }
    text.push_str(&format!("\n\n{}\n", screen.last_line));
    text
}

/// The terminal summary: every coordinate that is not expected.
pub(crate) fn text(screen: &FastScreen) -> String {
    let mut text = String::new();
    for row in screen.rows.iter().filter(|row| row.word != "expected") {
        text.push_str(&format!(
            "{:<13} {:<60} ref {} obs [{}]{}{}\n",
            row.word,
            row.coordinate,
            reference_text(row),
            observations(row),
            row.side
                .as_deref()
                .map(|s| format!(" {s}"))
                .unwrap_or_default(),
            if row.child.is_some() {
                format!(" | full check: {}", child_text(row))
            } else {
                String::new()
            }
        ));
    }
    if let Some(highlight) = &screen.factor_failures {
        text.push_str(&crate::highlight::text(highlight));
    }
    if let Some(rates) = &screen.error_rates {
        text.push_str(&format!(
            "How wrong it can be: {}\n",
            super::rates::line(rates)
        ));
    }
    if let Some(check) = &screen.full_check {
        let lead = if check.screen_only {
            "Full check (not run, --screen-only)"
        } else {
            "Full check"
        };
        text.push_str(&format!("{lead}: {}\n", check.command));
    }
    for reason in &screen.status.reasons {
        text.push_str(&format!("{reason}\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{status, worse};
    use crate::artifacts::fast_screen::{ChildResult, FastRow};

    fn row(word: &str, side: Option<&str>, child: Option<&str>) -> FastRow {
        FastRow {
            coordinate: "c".into(),
            word: word.into(),
            side: side.map(str::to_owned),
            child: child.map(|verdict| ChildResult {
                verdict: verdict.into(),
                ..ChildResult::default()
            }),
            ..FastRow::default()
        }
    }

    #[test]
    fn the_exit_status_puts_a_confirmed_worsening_before_an_unusable_measurement() {
        assert_eq!(worse(3, 1), 1);
        assert_eq!(worse(1, 3), 1);
        assert_eq!(worse(0, 3), 3);
        let cases = [
            (
                vec![row("known", None, None), row("unreferenced", None, None)],
                0,
            ),
            (vec![row("changed", Some("faster"), Some("confirms"))], 0),
            (vec![row("changed", Some("slower"), Some("confirms"))], 1),
            (vec![row("changed", Some("slower"), Some("clears"))], 0),
            (
                vec![row("changed", Some("slower"), Some("incomparable"))],
                1,
            ),
            (vec![row("changed", Some("slower"), None)], 1),
            (vec![row("unresolved", Some("slower"), None)], 3),
            (vec![row("unresolved", Some("slower"), Some("confirms"))], 1),
            (vec![row("new_failure", None, None)], 1),
            (vec![row("new_failure", None, Some("clears"))], 3),
            (
                vec![
                    row("unresolved", Some("slower"), None),
                    row("new_failure", None, None),
                ],
                1,
            ),
        ];
        for (rows, code) in cases {
            assert_eq!(
                status(&rows, &[]).exit_code,
                code,
                "{:?}",
                rows.iter()
                    .map(|r| (&r.word, &r.side, r.child.as_ref().map(|c| &c.verdict)))
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(status(&[], &["not quiet".into()]).exit_code, 3);
        assert_eq!(
            status(&[row("new_failure", None, None)], &["not quiet".into()]).exit_code,
            1
        );
    }
}
