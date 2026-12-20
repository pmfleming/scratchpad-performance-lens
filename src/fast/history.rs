//! Which earlier runs may give a case its reference, and what they show.
//!
//! Eligibility is per case: a normal-protocol run (never a fast, frames or
//! A/B run) on the same environment, finished and sealed, not asserted by
//! an import, whose sources did not change under it, that selected the
//! case under the same definition, and whose producer of the case was
//! quiet: its hash control stable and within 1.10 before and after, and
//! the machine quiet (load, CPU pressure, power, temperature) at both ends.
//! A failed run still holds usable cases. A verified import gives
//! provisional references only.
use super::observe::{self, Observation};
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use turso::Value as Sql;

/// A producer's hash control may differ by at most this much between before
/// and after for its cases to be eligible.
pub(crate) const CONTROL_LIMIT: f64 = 1.10;
/// The most runs read for a coordinate's spread.
const SPREAD_RUNS: usize = 20;

/// A run that may hold references.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) run_id: String,
    pub(crate) started_at: f64,
    pub(crate) verified_import: bool,
    pub(crate) source_id: Option<String>,
}

/// Why a producer of a run is or is not quiet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Quiet {
    pub(crate) quiet: bool,
    pub(crate) why: String,
}

/// The artifacts that may hold a case of `case_id`'s kind.
pub(crate) fn artifacts_of(case_id: &str) -> &'static [&'static str] {
    match case_id.split('/').next() {
        Some("criterion") => &["slowspots.json", "search_speed.json"],
        Some("capacity_budgets") => &["capacity_report.json"],
        Some("resource_budgets") => &["resource_profiles.json"],
        Some("probe_measurements") => &["search_workflow_metrics.json", "frame_metrics.json"],
        _ => &[],
    }
}

/// Reads earlier runs of one project and environment, caching what it read.
pub(crate) struct History<'a> {
    store: &'a Store,
    manifest: &'a Value,
    candidates: Vec<Candidate>,
    artifacts: BTreeMap<(String, String), Option<Vec<Observation>>>,
    quiet: BTreeMap<(String, String), Quiet>,
}

impl<'a> History<'a> {
    /// The candidate runs of `project_id` on environment `env_id`, newest
    /// first.
    pub(crate) fn new(
        store: &'a Store,
        manifest: &'a Value,
        project_id: &str,
        env_id: &str,
    ) -> Result<Self> {
        Ok(Self {
            candidates: candidates(store, project_id, env_id)?,
            store,
            manifest,
            artifacts: BTreeMap::new(),
            quiet: BTreeMap::new(),
        })
    }

    /// The newest eligible run's observations of the case (every coordinate
    /// of it), with the run; `None` when no run is eligible. `skipped`
    /// receives why newer runs were passed over.
    pub(crate) fn newest(
        &mut self,
        case_id: &str,
        definition: &str,
        skipped: &mut Vec<String>,
    ) -> Result<Option<(Candidate, Vec<Observation>)>> {
        for candidate in self.candidates.clone() {
            match self.case_in(&candidate, case_id, definition)? {
                Ok(observations) => return Ok(Some((candidate, observations))),
                Err(why) => skipped.push(format!("{}: {why}", candidate.run_id)),
            }
        }
        Ok(None)
    }

    /// Natural logs of `coordinate`'s value in up to 20 eligible runs of
    /// one source (the build that measured them), the largest such group.
    pub(crate) fn spread(
        &mut self,
        case_id: &str,
        definition: &str,
        coordinate: &str,
    ) -> Result<Vec<f64>> {
        let mut groups: BTreeMap<Option<String>, Vec<f64>> = BTreeMap::new();
        for candidate in self.candidates.clone().into_iter().take(SPREAD_RUNS) {
            let Ok(observations) = self.case_in(&candidate, case_id, definition)? else {
                continue;
            };
            let value = observations
                .iter()
                .find(|o| o.coordinate() == coordinate)
                .and_then(|o| o.value)
                .filter(|v| *v > 0.0);
            if let Some(value) = value {
                groups
                    .entry(candidate.source_id.clone())
                    .or_default()
                    .push(value.ln());
            }
        }
        Ok(groups
            .into_values()
            .max_by_key(Vec::len)
            .unwrap_or_default())
    }

    /// The case's observations in `candidate`, or why it is not eligible.
    fn case_in(
        &mut self,
        candidate: &Candidate,
        case_id: &str,
        definition: &str,
    ) -> Result<std::result::Result<Vec<Observation>, String>> {
        if !selected(self.store, &candidate.run_id, case_id, definition)? {
            return Ok(Err("did not measure this definition of the case".into()));
        }
        for name in artifacts_of(case_id) {
            let observations = self.observations(&candidate.run_id, name)?;
            let Some(observations) = observations else {
                continue;
            };
            let mine: Vec<Observation> = observations
                .into_iter()
                .filter(|o| o.case_id == case_id)
                .collect();
            if mine.is_empty() {
                continue;
            }
            // The first artifact that reports the case is the producer that
            // timed it (`slowspots` before `search`, which only reads the
            // suites `slowspots` ran): its conditions decide.
            let quiet = self.quiet(&candidate.run_id, name)?;
            if !quiet.quiet {
                return Ok(Err(format!("{name} not quiet ({})", quiet.why)));
            }
            return Ok(Ok(mine));
        }
        Ok(Err("no stored artifact reports the case".into()))
    }

    fn observations(&mut self, run_id: &str, name: &str) -> Result<Option<Vec<Observation>>> {
        let key = (run_id.to_owned(), name.to_owned());
        if let Some(found) = self.artifacts.get(&key) {
            return Ok(found.clone());
        }
        let found = artifact(self.store, run_id, name)?.map(|json| {
            observe::artifact(name, &json, self.manifest, &|_| {
                observe::CRITERION_SUITE.to_owned()
            })
        });
        self.artifacts.insert(key, found.clone());
        Ok(found)
    }

    fn quiet(&mut self, run_id: &str, name: &str) -> Result<Quiet> {
        let key = (run_id.to_owned(), name.to_owned());
        if let Some(found) = self.quiet.get(&key) {
            return Ok(found.clone());
        }
        let found = producer_quiet(self.store, run_id, name)?;
        self.quiet.insert(key, found.clone());
        Ok(found)
    }
}

/// Normal-protocol runs of the project on the environment, newest first.
fn candidates(store: &Store, project_id: &str, env_id: &str) -> Result<Vec<Candidate>> {
    let not = |table: &str| {
        if store.has_table(table) {
            format!("AND NOT EXISTS (SELECT 1 FROM {table} x WHERE x.run_id = r.run_id) ")
        } else {
            String::new()
        }
    };
    let sql = format!(
        "SELECT r.run_id, r.started_at, r.provenance, r.source_id, r.source_check FROM run r \
         WHERE r.project_id = ?1 AND r.env_id = ?2 AND r.status IN ('completed', 'failed') \
         AND r.seal IS NOT NULL AND r.provenance <> 'asserted_by_import' {}{}\
         ORDER BY r.started_at DESC",
        not("fast_run"),
        not("frame_run")
    );
    let rows = store.rows(
        &sql,
        vec![Sql::Text(project_id.into()), Sql::Text(env_id.into())],
    )?;
    Ok(rows
        .iter()
        .filter(|row| !source_changed(as_text(&row[4]).as_deref()))
        .filter_map(|row| {
            Some(Candidate {
                run_id: as_text(&row[0])?,
                started_at: as_number(&row[1])?,
                verified_import: as_text(&row[2]).as_deref() == Some("verified_by_import"),
                source_id: as_text(&row[3]),
            })
        })
        .collect())
}

fn source_changed(check: Option<&str>) -> bool {
    check
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .is_some_and(|check| check["status"] == "changed")
}

/// Whether `run_id` selected `case_id` under `definition`.
fn selected(store: &Store, run_id: &str, case_id: &str, definition: &str) -> Result<bool> {
    let count = store.integer(
        "SELECT COUNT(*) FROM run_item WHERE run_id = ?1 AND case_id = ?2 AND case_def_id = ?3 \
         AND disposition = 'selected'",
        vec![
            Sql::Text(run_id.into()),
            Sql::Text(case_id.into()),
            Sql::Text(definition.into()),
        ],
    )?;
    Ok(count > 0)
}

/// The stored artifact `name` of `run_id`, parsed.
pub(crate) fn artifact(store: &Store, run_id: &str, name: &str) -> Result<Option<Value>> {
    let rows = store.rows(
        "SELECT b.bytes FROM artifact a JOIN blob b ON b.sha256 = a.sha256 \
         WHERE a.run_id = ?1 AND a.name = ?2",
        vec![Sql::Text(run_id.into()), Sql::Text(name.into())],
    )?;
    Ok(rows.first().and_then(|row| match &row[0] {
        Sql::Blob(bytes) => serde_json::from_slice(bytes).ok(),
        Sql::Text(text) => serde_json::from_str(text).ok(),
        _ => None,
    }))
}

/// Whether the producer that wrote `artifact` in `run_id` ran on a quiet
/// machine, from the conditions and hash control the run recorded.
pub(crate) fn producer_quiet(store: &Store, run_id: &str, artifact: &str) -> Result<Quiet> {
    let rows = store.rows(
        "SELECT boundary, conditions, quality FROM condition WHERE run_id = ?1 \
         AND scope = 'producer' AND subject = ?2",
        vec![Sql::Text(run_id.into()), Sql::Text(artifact.into())],
    )?;
    let parse = |value: &Sql| as_text(value).and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let mut reasons = Vec::new();
    let mut quality = None;
    for row in &rows {
        let boundary = as_text(&row[0]).unwrap_or_default();
        if let Some(conditions) = parse(&row[1]) {
            reasons.extend(
                machine_reasons(&conditions)
                    .into_iter()
                    .map(|why| format!("{boundary}: {why}")),
            );
        }
        quality = quality.or_else(|| parse(&row[2]));
    }
    reasons.extend(control_reasons(quality.as_ref()));
    if rows.is_empty() {
        reasons.push("no conditions recorded".into());
    }
    Ok(Quiet {
        quiet: reasons.is_empty(),
        why: reasons.join(", "),
    })
}

/// Why recorded conditions were not quiet, by the quiet-machine limits.
pub(crate) fn machine_reasons(conditions: &Value) -> Vec<String> {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    crate::ab::quiet::reasons(conditions, cpus, None)
}

/// Why a producer's hash control makes its cases ineligible.
pub(crate) fn control_reasons(quality: Option<&Value>) -> Vec<String> {
    let Some(quality) = quality else {
        return vec!["no hash control recorded".into()];
    };
    let mut reasons = Vec::new();
    if quality["status"] != "stable" {
        reasons.push(format!(
            "hash control {}",
            quality["status"].as_str().unwrap_or("unknown")
        ));
    }
    if let Some(ratio) = quality["control_median_ratio"]
        .as_f64()
        .filter(|ratio| *ratio > CONTROL_LIMIT)
    {
        reasons.push(format!(
            "hash control moved {ratio:.3}x (> {CONTROL_LIMIT})"
        ));
    }
    reasons
}

#[cfg(test)]
mod tests {
    use super::{artifacts_of, control_reasons};
    use serde_json::json;

    #[test]
    fn a_producer_is_eligible_only_with_a_stable_control_within_ten_percent() {
        assert!(control_reasons(Some(
            &json!({"status": "stable", "control_median_ratio": 1.05})
        ))
        .is_empty());
        let drifted = control_reasons(Some(
            &json!({"status": "stable", "control_median_ratio": 1.148}),
        ));
        assert_eq!(drifted.len(), 1, "{drifted:?}");
        assert!(drifted[0].contains("1.148"));
        assert_eq!(
            control_reasons(Some(
                &json!({"status": "noisy", "control_median_ratio": 1.0})
            ))
            .len(),
            1
        );
        assert_eq!(control_reasons(None).len(), 1);
        assert_eq!(
            artifacts_of("criterion/a/1"),
            ["slowspots.json", "search_speed.json"]
        );
        assert!(artifacts_of("development/editor_frames/x/1").is_empty());
    }
}
