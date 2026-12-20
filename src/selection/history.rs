//! How long a selection should take, from the run store's history of the
//! same producers and cases on this machine.
//!
//! Launch time only: builds and the lens's own work are left out. A probe
//! launch's time is its recorded elapsed time, or for imported runs the
//! time to the next launch of the producer (or to the producer's end),
//! shared evenly by the scenarios it ran. A Criterion case's time is its
//! suite's executable time shared evenly by the suite's cases. A producer
//! that runs whole takes its recorded time.
use crate::artifacts::selection_plan::{ExpectedTime, ProducerTime};
use crate::store::Store;
use anyhow::Result;
use std::collections::BTreeMap;
use turso::Value as Sql;

/// What the plan asks the history about: each producer the run runs and the
/// cases it measures (empty for one that runs whole).
pub(crate) struct Asked<'a> {
    pub(crate) tool: &'a str,
    pub(crate) granular: Granularity,
    pub(crate) cases: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Granularity {
    /// Per probe scenario.
    Probe,
    /// Per Criterion case.
    Criterion,
    /// The producer's whole time.
    Whole,
}

/// The expected launch time of `asked`, from the newest finished runs of
/// `project_id` on `host` (else on an unrecorded host) that ran each producer.
pub(crate) fn expected(
    store: Option<&Store>,
    project_id: &str,
    host: Option<&str>,
    asked: &[Asked<'_>],
) -> ExpectedTime {
    let Some(store) = store else {
        return no_history(asked, "no history (no run store)");
    };
    match estimate(store, project_id, host, asked) {
        Ok(expected) => expected,
        Err(error) => no_history(asked, &format!("no history ({error:#})")),
    }
}

fn no_history(asked: &[Asked<'_>], basis: &str) -> ExpectedTime {
    ExpectedTime {
        seconds: None,
        basis: basis.to_owned(),
        producers: asked
            .iter()
            .map(|asked| ProducerTime {
                tool: asked.tool.to_owned(),
                seconds: None,
                without_history: asked.cases.clone(),
                note: None,
            })
            .collect(),
    }
}

fn estimate(
    store: &Store,
    project_id: &str,
    host: Option<&str>,
    asked: &[Asked<'_>],
) -> Result<ExpectedTime> {
    let runs = runs(store, project_id, host)?;
    let mut used = Vec::new();
    let mut producers = Vec::new();
    for asked in asked {
        let time = match best(store, &runs, asked)? {
            Some((run, time)) => {
                used.push(run.label());
                time
            }
            None => ProducerTime {
                tool: asked.tool.to_owned(),
                seconds: None,
                without_history: asked.cases.clone(),
                note: None,
            },
        };
        producers.push(time);
    }
    used.sort();
    used.dedup();
    let known: Vec<f64> = producers.iter().filter_map(|p| p.seconds).collect();
    Ok(ExpectedTime {
        seconds: (!known.is_empty()).then(|| known.iter().sum()),
        basis: if used.is_empty() {
            "no history".to_owned()
        } else {
            format!("runs {}", used.join(", "))
        },
        producers,
    })
}

/// The newest run that has history for every asked case, else the one with
/// history for the most.
fn best<'r>(
    store: &Store,
    runs: &'r [Run],
    asked: &Asked<'_>,
) -> Result<Option<(&'r Run, ProducerTime)>> {
    let mut best: Option<(&Run, ProducerTime)> = None;
    for run in runs {
        let Some(time) = producer_time(store, run, asked)? else {
            continue;
        };
        if time.without_history.is_empty() {
            return Ok(Some((run, time)));
        }
        if best
            .as_ref()
            .is_none_or(|(_, kept)| time.without_history.len() < kept.without_history.len())
        {
            best = Some((run, time));
        }
    }
    Ok(best)
}

struct Run {
    run_id: String,
    recorded_host: bool,
}

impl Run {
    fn label(&self) -> String {
        if self.recorded_host {
            self.run_id.clone()
        } else {
            format!("{} (host not recorded)", self.run_id)
        }
    }
}

/// Finished runs of the project, newest first: this host's, then those
/// whose host was not recorded.
fn runs(store: &Store, project_id: &str, host: Option<&str>) -> Result<Vec<Run>> {
    let rows = store.rows(
        "SELECT run_id, host FROM run WHERE project_id = ?1 AND status <> 'running' ORDER BY started_at DESC",
        vec![Sql::Text(project_id.to_owned())],
    )?;
    let mut mine = Vec::new();
    let mut unknown = Vec::new();
    for row in rows {
        let run_id = text(&row[0]).unwrap_or_default();
        match text(&row[1]).filter(|name| !name.is_empty()) {
            Some(name) if Some(name.as_str()) == host => mine.push(Run {
                run_id,
                recorded_host: true,
            }),
            Some(_) => {}
            None => unknown.push(Run {
                run_id,
                recorded_host: false,
            }),
        }
    }
    mine.extend(unknown);
    Ok(mine)
}

/// The producer's time in `run`, or `None` when the run did not run it.
fn producer_time(store: &Store, run: &Run, asked: &Asked<'_>) -> Result<Option<ProducerTime>> {
    let rows = store.rows(
        "SELECT elapsed_seconds, started_at FROM producer_run WHERE run_id = ?1 AND tool = ?2 AND elapsed_seconds IS NOT NULL",
        vec![Sql::Text(run.run_id.clone()), Sql::Text(asked.tool.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let elapsed = real(&row[0]).unwrap_or_default();
    let per_case = match asked.granular {
        Granularity::Whole => {
            return Ok(Some(ProducerTime {
                tool: asked.tool.to_owned(),
                seconds: Some(elapsed),
                without_history: Vec::new(),
                note: None,
            }))
        }
        Granularity::Probe => (
            probe_cases(store, &run.run_id, asked.tool, elapsed, real(&row[1]))?,
            None,
        ),
        Granularity::Criterion => criterion_cases(store, &run.run_id, elapsed)?,
    };
    let (per_case, note) = per_case;
    let (known, unknown): (Vec<&String>, Vec<&String>) = asked
        .cases
        .iter()
        .partition(|case| per_case.contains_key(*case));
    if known.is_empty() {
        return Ok(None);
    }
    Ok(Some(ProducerTime {
        tool: asked.tool.to_owned(),
        seconds: Some(known.iter().map(|case| per_case[*case]).sum()),
        without_history: unknown.into_iter().cloned().collect(),
        note,
    }))
}

/// Seconds per probe case in one run of a probe producer.
fn probe_cases(
    store: &Store,
    run_id: &str,
    tool: &str,
    elapsed: f64,
    started: Option<f64>,
) -> Result<BTreeMap<String, f64>> {
    let launches = store.rows(
        "SELECT ordinal, started_at, elapsed_seconds FROM launch WHERE run_id = ?1 AND producer = ?2 ORDER BY ordinal",
        vec![Sql::Text(run_id.to_owned()), Sql::Text(tool.to_owned())],
    )?;
    let end = started.map(|start| start + elapsed);
    let kind = if tool == "capacity" {
        "capacity_budgets"
    } else {
        "resource_budgets"
    };
    let mut seconds = BTreeMap::new();
    for (index, launch) in launches.iter().enumerate() {
        let next = launches
            .get(index + 1)
            .and_then(|next| real(&next[1]))
            .or(end);
        let duration = real(&launch[2]).or_else(|| Some(next? - real(&launch[1])?));
        let scenarios = store.texts(
            "SELECT DISTINCT scenario FROM event WHERE run_id = ?1 AND launch = ?2 AND scenario IS NOT NULL",
            vec![Sql::Text(run_id.to_owned()), launch[0].clone()],
        )?;
        let (Some(duration), false) = (duration, scenarios.is_empty()) else {
            continue;
        };
        let share = duration / scenarios.len() as f64;
        for scenario in scenarios {
            *seconds.entry(format!("{kind}/{scenario}")).or_default() += share;
        }
    }
    Ok(seconds)
}

/// Seconds per Criterion case in one run: each suite's executable time (or
/// the producer's time shared by case count, before suites were timed
/// apart) shared evenly by the suite's cases the run measured.
/// The note says when the time came from the producer's, build included.
fn criterion_cases(
    store: &Store,
    run_id: &str,
    elapsed: f64,
) -> Result<(BTreeMap<String, f64>, Option<String>)> {
    let run = Sql::Text(run_id.to_owned());
    let cases = store.rows(
        "SELECT i.case_id, d.suite FROM run_item i JOIN case_def d ON d.case_def_id = i.case_def_id \
         WHERE i.run_id = ?1 AND i.disposition = 'selected' AND d.kind = 'criterion'",
        vec![run.clone()],
    )?;
    let mut by_suite: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in &cases {
        if let (Some(case), Some(suite)) = (text(&row[0]), text(&row[1])) {
            by_suite.entry(suite).or_default().push(case);
        }
    }
    let timed: BTreeMap<String, f64> = store
        .rows(
            "SELECT label, SUM(elapsed_seconds) FROM run_phase WHERE run_id = ?1 AND kind = 'bench_executable' GROUP BY label",
            vec![run],
        )?
        .iter()
        .filter_map(|row| Some((text(&row[0])?, real(&row[1])?)))
        .collect();
    let total = cases.len().max(1) as f64;
    let mut seconds = BTreeMap::new();
    let mut note = None;
    for (suite, cases) in by_suite {
        let suite_seconds = timed.get(&suite).copied().unwrap_or_else(|| {
            note = Some(format!(
                "shared from the producer's time in {run_id}, which includes its build"
            ));
            elapsed * cases.len() as f64 / total
        });
        let share = suite_seconds / cases.len() as f64;
        seconds.extend(cases.into_iter().map(|case| (case, share)));
    }
    Ok((seconds, note))
}

fn text(value: &Sql) -> Option<String> {
    match value {
        Sql::Text(text) => Some(text.clone()),
        _ => None,
    }
}

fn real(value: &Sql) -> Option<f64> {
    match value {
        Sql::Real(real) => Some(*real),
        Sql::Integer(integer) => Some(*integer as f64),
        _ => None,
    }
}
