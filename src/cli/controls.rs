//! A partial run's controls against their reference: the latest full run in
//! the run store of the same case definition on the same machine identity.
//!
//! A control has drifted when its value differs from the reference by more
//! than 20% either way and the two ranges do not overlap: the lens's
//! regression rule, both ways. A Criterion control compares its mean and
//! mean interval; a probe control the median and range of its repetitions
//! at each workload. A drifted control, or one that measured nothing, makes
//! the run's comparisons unusable; a control without a reference is
//! reported unchecked.
use crate::artifacts::partial_outcomes::ControlCheck;
use crate::store::as_number as real;
use crate::store::Store;
use anyhow::Result;
use std::collections::BTreeMap;
use turso::Value as Sql;

/// A measured value and the range around it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Observed {
    pub(super) value: f64,
    pub(super) low: f64,
    pub(super) high: f64,
}

/// Checks each control of run `run_id` against its reference.
pub(super) fn check(store: &Store, run_id: &str, controls: &[String]) -> Vec<ControlCheck> {
    controls
        .iter()
        .map(|case| {
            one(store, run_id, case).unwrap_or_else(|error| ControlCheck {
                case_id: case.clone(),
                status: "unchecked".into(),
                detail: format!("the run store could not be read: {error:#}"),
            })
        })
        .collect()
}

fn one(store: &Store, run_id: &str, case: &str) -> Result<ControlCheck> {
    let check = |status: &str, detail: String| ControlCheck {
        case_id: case.to_owned(),
        status: status.into(),
        detail,
    };
    if case.starts_with("probe_measurements/") {
        return Ok(check(
            "unchecked",
            "a probe measurement keeps no repetitions to compare; declare Criterion or probe-scenario controls".into(),
        ));
    }
    let current = observations(store, run_id, case)?;
    if current.is_empty() {
        return Ok(check("drifted", "the control measured nothing".into()));
    }
    let Some(reference) = reference(store, run_id, case)? else {
        return Ok(check(
            "unchecked",
            "no full run of this case definition on this machine".into(),
        ));
    };
    let before = observations(store, &reference, case)?;
    let drifted: Vec<String> = current
        .iter()
        .filter_map(|(workload, now)| {
            let then = before.get(workload)?;
            drifted(*then, *now).then(|| format!("{workload}: {:.3}x", now.value / then.value))
        })
        .collect();
    let compared = current.keys().filter(|w| before.contains_key(*w)).count();
    Ok(if !drifted.is_empty() {
        check(
            "drifted",
            format!("against {reference}: {}", drifted.join(", ")),
        )
    } else if compared == 0 {
        check(
            "unchecked",
            format!("{reference} measured no common workload"),
        )
    } else {
        check("quiet", format!("within the reference {reference}"))
    })
}

/// More than 20% either way and ranges apart.
pub(super) fn drifted(reference: Observed, current: Observed) -> bool {
    if reference.value <= 0.0 {
        return false;
    }
    let ratio = current.value / reference.value;
    let apart = current.low > reference.high || current.high < reference.low;
    !(1.0 / 1.2..=1.2).contains(&ratio) && apart
}

/// The latest finished full run before this one with the same machine
/// identity and the same definition of `case`, that reported it.
fn reference(store: &Store, run_id: &str, case: &str) -> Result<Option<String>> {
    let rows = store.texts(
        "SELECT r.run_id FROM run r \
         JOIN run_item i ON i.run_id = r.run_id AND i.case_id = ?2 \
         JOIN run_item c ON c.run_id = ?1 AND c.case_id = ?2 AND c.case_def_id = i.case_def_id \
         WHERE r.run_id <> ?1 AND r.status <> 'running' \
         AND r.env_id = (SELECT env_id FROM run WHERE run_id = ?1) \
         AND (r.kind = 'full' OR (r.kind IS NULL AND r.selection IN ('promises', 'all', 'all-with-flamegraphs') \
              AND r.arguments NOT LIKE '%--scenario%')) \
         AND EXISTS (SELECT 1 FROM case_result x WHERE x.run_id = r.run_id AND x.inventory_case = ?2) \
         ORDER BY r.started_at DESC LIMIT 1",
        vec![Sql::Text(run_id.to_owned()), Sql::Text(case.to_owned())],
    )?;
    Ok(rows.into_iter().next())
}

/// A case's observations in one run, by workload (`-` for a Criterion case).
fn observations(store: &Store, run_id: &str, case: &str) -> Result<BTreeMap<String, Observed>> {
    type Parse = fn(Vec<Vec<Sql>>) -> BTreeMap<String, Observed>;
    let (columns, filter, parse): (&str, &str, Parse) = if case.starts_with("criterion/") {
        (
            "s.metric, s.value FROM summary s",
            "s.metric IN ('mean_ns', 'mean_confidence_interval_ns.lower_bound', 'mean_confidence_interval_ns.upper_bound')",
            criterion,
        )
    } else {
        (
            "s.workload, s.elapsed_ns FROM sample s",
            "s.elapsed_ns IS NOT NULL",
            probe,
        )
    };
    Ok(parse(case_rows(store, columns, filter, (run_id, case))?))
}

/// `columns` of a per-case table `s` joined to the case's result rows in a
/// run, where `filter` holds.
fn case_rows(
    store: &Store,
    columns: &str,
    filter: &str,
    (run_id, case): (&str, &str),
) -> Result<Vec<Vec<Sql>>> {
    store.rows(
        &format!(
            "SELECT {columns} JOIN case_result c \
             ON s.run_id = c.run_id AND s.artifact = c.artifact AND s.case_id = c.case_id \
             WHERE c.run_id = ?1 AND c.inventory_case = ?2 AND {filter}"
        ),
        vec![Sql::Text(run_id.to_owned()), Sql::Text(case.to_owned())],
    )
}

/// A Criterion case's mean and mean interval.
fn criterion(rows: Vec<Vec<Sql>>) -> BTreeMap<String, Observed> {
    let metrics: BTreeMap<String, f64> = rows
        .into_iter()
        .filter_map(|row| match row.as_slice() {
            [Sql::Text(metric), value] => Some((metric.clone(), real(value)?)),
            _ => None,
        })
        .collect();
    let Some(value) = metrics.get("mean_ns").copied() else {
        return BTreeMap::new();
    };
    let bound = |name: &str| metrics.get(name).copied().unwrap_or(value);
    BTreeMap::from([(
        "-".to_owned(),
        Observed {
            value,
            low: bound("mean_confidence_interval_ns.lower_bound"),
            high: bound("mean_confidence_interval_ns.upper_bound"),
        },
    )])
}

/// A probe case's repetitions: median and range at each workload.
fn probe(rows: Vec<Vec<Sql>>) -> BTreeMap<String, Observed> {
    let mut by_workload: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for row in rows {
        if let [workload, elapsed] = row.as_slice() {
            let workload = real(workload).map_or_else(|| "-".to_owned(), |w| w.to_string());
            if let Some(elapsed) = real(elapsed) {
                by_workload.entry(workload).or_default().push(elapsed);
            }
        }
    }
    by_workload
        .into_iter()
        .map(|(workload, mut values)| {
            values.sort_by(f64::total_cmp);
            let observed = Observed {
                value: values[values.len() / 2],
                low: values[0],
                high: values[values.len() - 1],
            };
            (workload, observed)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{drifted, Observed};

    fn observed(value: f64, spread: f64) -> Observed {
        Observed {
            value,
            low: value - spread,
            high: value + spread,
        }
    }

    /// A store with one finished full run (`full`, on environment `e1`) and a
    /// running partial run (`now`), both measuring `case` with `values`.
    fn store(
        case: &str,
        reference: &[f64],
        current: &[f64],
        same_definition: bool,
    ) -> (tempfile::TempDir, crate::store::Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&directory.path().join("perf.db")).unwrap();
        let run = |sql: &str| {
            store.execute(sql, Vec::new()).unwrap();
        };
        run("INSERT INTO project(project_id, name, first_seen_path) VALUES('p', 'p', '/p')");
        run("INSERT INTO environment(env_id, identity) VALUES('e1', '{}')");
        for definition in ["d1", "d2"] {
            run(&format!("INSERT INTO case_def(case_def_id, case_id, kind, tool, definition) VALUES('{definition}', '{case}', 'capacity_budgets', 'capacity_probe', '{definition}')"));
        }
        for (run_id, kind, started, values, definition) in [
            ("full", "full", 1.0, reference, "d1"),
            (
                "now",
                "partial",
                2.0,
                current,
                if same_definition { "d1" } else { "d2" },
            ),
        ] {
            run(&format!("INSERT INTO run(run_id, project_id, env_id, lens_version, command, arguments, selection, purpose, provenance, started_at, status, kind) VALUES('{run_id}', 'p', 'e1', '0', 'measure', '[]', 'promises', 'measure', 'recorded', {started}, 'running', '{kind}')"));
            run(&format!("INSERT INTO run_item(run_id, case_id, case_def_id, disposition, reason, state) VALUES('{run_id}', '{case}', '{definition}', 'selected', 'r', 'pending')"));
            run(&format!("INSERT INTO case_result(run_id, artifact, case_id, inventory_case) VALUES('{run_id}', 'a.json', 'c', '{case}')"));
            for (ordinal, value) in values.iter().enumerate() {
                run(&format!("INSERT INTO sample(run_id, artifact, case_id, ordinal, workload, elapsed_ns, pointer) VALUES('{run_id}', 'a.json', 'c', {ordinal}, 100, {value}, '/')"));
            }
        }
        run("UPDATE run SET status = 'completed' WHERE run_id = 'full'");
        (directory, store)
    }

    #[test]
    fn controls_compare_with_the_latest_full_run_of_the_same_definition_on_the_machine() {
        let case = "capacity_budgets/c";
        let status = |reference: &[f64], current: &[f64], same: bool| {
            let (_directory, store) = store(case, reference, current, same);
            super::check(&store, "now", &[case.to_owned()])[0]
                .status
                .clone()
        };
        assert_eq!(
            status(&[100.0, 101.0, 102.0], &[103.0, 104.0, 105.0], true),
            "quiet"
        );
        assert_eq!(
            status(&[100.0, 101.0, 102.0], &[150.0, 151.0, 152.0], true),
            "drifted"
        );
        assert_eq!(
            status(&[100.0, 101.0, 102.0], &[], true),
            "drifted",
            "measured nothing"
        );
        assert_eq!(
            status(&[100.0, 101.0, 102.0], &[150.0, 151.0, 152.0], false),
            "unchecked"
        );
    }

    #[test]
    fn a_control_drifts_only_beyond_twenty_percent_with_separate_ranges() {
        let reference = observed(100.0, 2.0);
        assert!(!drifted(reference, observed(110.0, 2.0)), "10% is quiet");
        assert!(
            drifted(reference, observed(130.0, 2.0)),
            "30% slower, apart"
        );
        assert!(drifted(reference, observed(75.0, 2.0)), "faster counts too");
        assert!(
            !drifted(reference, observed(130.0, 40.0)),
            "overlapping ranges"
        );
        assert!(!drifted(observed(0.0, 0.0), observed(5.0, 0.0)));
    }
}
