//! Frozen references: what a fast screen compares each coordinate with.
//!
//! A reference is pinned once per coordinate, case definition, protocol and
//! machine: from the newest clean normal-protocol run that measured the
//! case (at its first use), by a person (`splens pin`), or provisionally
//! from a first clean fast observation when there is no history. It stays
//! until a person pins another, which supersedes it (both are kept). A
//! fast observation never moves a reference. A reference observed more
//! than 30 days ago is shown as stale and still compared.
use super::band::Band;
use super::observe::{Failure, Observation};
use crate::store::rows::{insert, Conflict};
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use serde::Serialize;
use turso::Value as Sql;

/// Days after which a reference is shown as stale.
pub(crate) const STALE_DAYS: f64 = 30.0;

/// A frozen reference.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Reference {
    pub(crate) reference_id: String,
    pub(crate) project_id: String,
    pub(crate) coordinate: String,
    pub(crate) case_id: String,
    /// The case definition (`case_def_id`), or `development`.
    pub(crate) definition: String,
    pub(crate) protocol: String,
    /// The environment id (promise cases) or machine identity (frames).
    pub(crate) machine: String,
    pub(crate) value: Option<f64>,
    pub(crate) category: Option<String>,
    pub(crate) failure: Option<Failure>,
    pub(crate) half_width: f64,
    pub(crate) spread_observations: i64,
    pub(crate) unstable: bool,
    pub(crate) source_run_id: Option<String>,
    /// `history`, `pinned` or `fast`.
    pub(crate) origin: String,
    pub(crate) provisional: bool,
    pub(crate) observed_at: f64,
    pub(crate) pinned_at: f64,
    pub(crate) reason: String,
}

/// Where a new reference comes from.
pub(crate) struct Source<'a> {
    pub(crate) project_id: &'a str,
    pub(crate) definition: &'a str,
    pub(crate) machine: &'a str,
    pub(crate) run_id: Option<&'a str>,
    pub(crate) origin: &'static str,
    pub(crate) provisional: bool,
    pub(crate) observed_at: f64,
    pub(crate) reason: String,
}

impl Reference {
    /// A reference to `observation`, with a band of `band`'s width.
    pub(crate) fn new(observation: &Observation, band: &Band, source: &Source<'_>) -> Self {
        let pinned_at = crate::provenance::timestamp();
        let coordinate = observation.coordinate();
        let identity = serde_json::json!([
            coordinate,
            source.definition,
            observation.protocol,
            source.machine,
            source.run_id,
            pinned_at,
            observation.value
        ]);
        Self {
            reference_id: crate::store::sha256_hex(identity.to_string().as_bytes()),
            project_id: source.project_id.to_owned(),
            coordinate,
            case_id: observation.case_id.clone(),
            definition: source.definition.to_owned(),
            protocol: observation.protocol.clone(),
            machine: source.machine.to_owned(),
            value: observation.value,
            category: observation.category.clone(),
            failure: observation.failure.clone(),
            half_width: band.half_width,
            spread_observations: 0,
            unstable: band.unstable,
            source_run_id: source.run_id.map(str::to_owned),
            origin: source.origin.into(),
            provisional: source.provisional,
            observed_at: source.observed_at,
            pinned_at,
            reason: source.reason.clone(),
        }
    }

    /// The band around the reference's value, when it has one.
    pub(crate) fn band(&self) -> Option<Band> {
        self.value
            .map(|value| Band::frozen(value, self.half_width, self.unstable))
    }

    /// Whether its observation is older than [`STALE_DAYS`] at `now`.
    pub(crate) fn stale(&self, now: f64) -> bool {
        now - self.observed_at > STALE_DAYS * 86_400.0
    }

    /// How a report names it: origin, provisional, stale.
    pub(crate) fn label(&self, now: f64) -> String {
        let mut label = self.origin.clone();
        if self.provisional {
            label.push_str(", provisional");
        }
        if self.stale(now) {
            label.push_str(", stale");
        }
        label
    }
}

/// The key a reference is current for.
pub(crate) fn key(coordinate: &str, definition: &str, protocol: &str) -> String {
    format!("{coordinate}\u{1f}{definition}\u{1f}{protocol}")
}

/// Every current reference of the project on `machine`, by [`key`].
pub(crate) fn current(
    store: &Store,
    project_id: &str,
    machine: &str,
) -> Result<std::collections::BTreeMap<String, Reference>> {
    if !store.has_table("fast_reference") {
        return Ok(Default::default());
    }
    let (names, rows) = store.named_rows(
        "SELECT * FROM fast_reference WHERE project_id = ?1 AND machine = ?2 AND superseded_by IS NULL",
        vec![Sql::Text(project_id.into()), Sql::Text(machine.into())],
    )?;
    Ok(rows
        .iter()
        .filter_map(|row| read(&names, row))
        .map(|reference| {
            let key = key(
                &reference.coordinate,
                &reference.definition,
                &reference.protocol,
            );
            (key, reference)
        })
        .collect())
}

fn read(names: &[String], row: &[Sql]) -> Option<Reference> {
    let column = |name: &str| names.iter().position(|n| n == name).map(|i| &row[i]);
    let text = |name: &str| column(name).and_then(as_text);
    let number = |name: &str| column(name).and_then(as_number);
    Some(Reference {
        reference_id: text("reference_id")?,
        project_id: text("project_id")?,
        coordinate: text("coordinate")?,
        case_id: text("case_id")?,
        definition: text("definition")?,
        protocol: text("protocol")?,
        machine: text("machine")?,
        value: number("value"),
        category: text("category"),
        failure: text("failure").and_then(|json| serde_json::from_str(&json).ok()),
        half_width: number("half_width")?,
        spread_observations: number("spread_observations")? as i64,
        unstable: number("unstable")? != 0.0,
        source_run_id: text("source_run_id"),
        origin: text("origin")?,
        provisional: number("provisional")? != 0.0,
        observed_at: number("observed_at")?,
        pinned_at: number("pinned_at")?,
        reason: text("reason")?,
    })
}

/// Pins `references`, superseding the current reference of each key (kept,
/// with a pointer to its successor); in the caller's transaction.
pub(crate) fn pin(store: &Store, references: &[Reference]) -> Result<usize> {
    for reference in references {
        let old = store.texts(
            "SELECT reference_id FROM fast_reference WHERE project_id = ?1 AND coordinate = ?2 \
                 AND definition = ?3 AND protocol = ?4 AND machine = ?5 AND superseded_by IS NULL",
            vec![
                Sql::Text(reference.project_id.clone()),
                Sql::Text(reference.coordinate.clone()),
                Sql::Text(reference.definition.clone()),
                Sql::Text(reference.protocol.clone()),
                Sql::Text(reference.machine.clone()),
            ],
        )?;
        insert_superseding(store, reference, &old)?;
    }
    Ok(references.len())
}

/// Points `old` at `reference`, then inserts it as the current one: the
/// unique index allows one current reference per key.
fn insert_superseding(store: &Store, reference: &Reference, old: &[String]) -> Result<()> {
    for id in old {
        store.execute(
            "UPDATE fast_reference SET superseded_by = ?1 WHERE reference_id = ?2",
            vec![
                Sql::Text(reference.reference_id.clone()),
                Sql::Text(id.clone()),
            ],
        )?;
    }
    insert(store, "fast_reference", reference, Conflict::Fail).map(drop)
}
#[cfg(test)]
mod tests {
    use super::{current, pin, Reference};
    use crate::frames::testing::{refuses, texts};
    use crate::store::host::Host;
    use crate::store::Store;

    fn reference(value: f64, pinned_at: f64) -> Reference {
        let observation = crate::fast::judge::tests::observation(Some(value), Some("within"));
        let mut reference = crate::fast::judge::tests::reference(&observation);
        reference.project_id = "p".into();
        reference.machine = "m".into();
        reference.pinned_at = pinned_at;
        reference.reference_id = format!("r{pinned_at}");
        reference
    }

    /// A store with running runs of `kinds` (run id = kind name).
    fn store(dir: &std::path::Path, runs: &[(&str, &str)]) -> Store {
        let store = Store::open(&dir.join("perf.db")).unwrap();
        for (run, kind) in runs {
            crate::store::tests::insert_run(&store, run, "running", &Host::current()).unwrap();
            let sql = format!("UPDATE run SET kind = '{kind}' WHERE run_id = '{run}'");
            store.execute(&sql, Vec::new()).unwrap();
        }
        store
    }

    #[test]
    fn a_reference_is_frozen_superseded_once_by_a_new_pin_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), &[("run", "partial")]);
        let first = reference(50.0, 1.0);
        store
            .transaction(|store| pin(store, std::slice::from_ref(&first)))
            .unwrap();
        refuses(
            &store,
            &[
                (
                    "UPDATE fast_reference SET value = 99 WHERE reference_id = 'r1'",
                    "only ever superseded",
                ),
                ("DELETE FROM fast_reference", "never deleted"),
            ],
        );
        // A person re-pins: the new reference is current, the old one kept
        // with a pointer to it.
        let second = reference(60.0, 2.0);
        store
            .transaction(|store| pin(store, std::slice::from_ref(&second)))
            .unwrap();
        let now = current(&store, "p", "m").unwrap();
        assert_eq!(now.len(), 1);
        assert_eq!(now.values().next().unwrap().value, Some(60.0));
        let all = texts(
            &store,
            "SELECT reference_id || ':' || COALESCE(superseded_by, '-') FROM fast_reference ORDER BY reference_id",
        );
        assert_eq!(all, ["r1:r2", "r2:-"]);
        // Superseded once only; another machine has its own references.
        refuses(
            &store,
            &[(
                "UPDATE fast_reference SET superseded_by = 'r2' WHERE reference_id = 'r1'",
                "only ever superseded",
            )],
        );
        assert!(current(&store, "p", "other").unwrap().is_empty());
    }

    #[test]
    fn a_fast_run_is_always_partial_and_never_promise_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(
            dir.path(),
            &[
                ("fast", "partial"),
                ("full", "full"),
                ("evidence", "partial"),
            ],
        );
        let row = |run: &str| crate::fast::store::FastRunRow {
            run_id: run.into(),
            tool: "promises".into(),
            selected: 1,
            floors: Default::default(),
            seed: None,
            screen_only: false,
        };
        let says = |result: anyhow::Result<()>, what: &str| {
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains(what), "{error}");
        };
        says(
            crate::fast::store::begin(&store, &row("full")),
            "always partial",
        );
        crate::fast::store::begin(&store, &row("fast")).unwrap();
        refuses(
            &store,
            &[
                ("INSERT INTO gate_outcome(run_id, kind, gate_id) VALUES('fast', 'criterion', 'x')", "no gate outcomes"),
                ("INSERT INTO promise_outcome(run_id, promise_id) VALUES('fast', 'many_tabs')", "no promise outcomes"),
                ("INSERT INTO baseline(baseline_id, project_id, name, run_id, accepted_at) VALUES('b', 'p', 'n', 'fast', 0)", "never a baseline"),
            ],
        );
        // The other order: a run with a gate outcome cannot become fast.
        store
            .execute("INSERT INTO gate_outcome(run_id, kind, gate_id) VALUES('evidence', 'criterion', 'x')", Vec::new())
            .unwrap();
        says(
            crate::fast::store::begin(&store, &row("evidence")),
            "promise evidence",
        );
        // A reference from a fast run must say it is provisional.
        let mut from_fast = reference(1.0, 3.0);
        from_fast.source_run_id = Some("fast".into());
        from_fast.provisional = false;
        says(
            store.transaction(|store| pin(store, std::slice::from_ref(&from_fast)).map(drop)),
            "provisional",
        );
    }

    #[test]
    fn gradual_drift_against_a_frozen_reference_is_caught_once_it_leaves_the_band() {
        // Five runs each 4% slower than the last: a moving reference would
        // never flag them; the frozen one flags the run that leaves its band.
        let frozen = reference(100.0, 1.0);
        let words: Vec<bool> = (1..=5)
            .map(|step| {
                let seen = crate::fast::judge::tests::observation(
                    Some(100.0 * 1.04_f64.powi(step)),
                    Some("within"),
                );
                crate::fast::judge::first(Some(&frozen), Some(&seen))
                    .trigger()
                    .is_some()
            })
            .collect();
        assert_eq!(words, [false, false, false, false, true]);
    }
}
