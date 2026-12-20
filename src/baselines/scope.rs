//! Whether a review covers what a baseline needs: a full run of the
//! promises, not a partial run, not one carrying rows from other runs, and
//! one whose scope can be established at all.
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

/// The selections whose full runs measure every promise's evidence.
const PROMISE_TOOLS: [&str; 3] = ["promises", "all", "all-with-flamegraphs"];

/// A run as the run store records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredRun {
    pub(crate) kind: Option<String>,
    pub(crate) status: String,
    pub(crate) plan_digest: Option<String>,
}

/// The plan digest a full run of a tool would have now.
pub(crate) type CurrentDigest<'a> = &'a dyn Fn(&str) -> Result<String>;
/// The run store's record of a run.
pub(crate) type StoredLookup<'a> = &'a dyn Fn(&str) -> Result<Option<StoredRun>>;

/// What a review's scope is checked against, beyond its own record.
pub(crate) struct Against<'a> {
    /// The digest a full run of a tool would have now, from the project's
    /// current inventory; `None` checks nothing (an archived review).
    pub(crate) digest: Option<CurrentDigest<'a>>,
    /// The run store's record of a run; `None` checks nothing.
    pub(crate) stored: Option<StoredLookup<'a>>,
}

/// Refuses a review a baseline cannot rest on, saying why.
pub(crate) fn establish(review: &Value, against: &Against<'_>) -> Result<()> {
    let scope = &review["meta"]["run_scope"];
    ensure!(
        scope.is_object(),
        "the review records no run scope, so whether it covers every promise cannot be established; \
         take a full `splens measure promises` (or `all`) with this lens"
    );
    let tool = scope["tool"].as_str().unwrap_or_default();
    let (run, total) = (scope["gates_run"].as_u64(), scope["gates_total"].as_u64());
    ensure!(
        scope["kind"] == "full",
        "the review comes from a partial run ({} of {} gates run); a baseline needs a full run",
        run.unwrap_or(0),
        total.unwrap_or(0)
    );
    ensure!(
        scope["carried"].as_u64() == Some(0),
        "the review carries results from other runs; a baseline needs one run's own evidence"
    );
    ensure!(
        PROMISE_TOOLS.contains(&tool),
        "the review was written by `measure {tool}`, which does not measure the promises' evidence itself"
    );
    ensure!(
        run.is_some() && run == total,
        "the review's run did not run every gate"
    );
    unevaluated(review)?;
    let run_id = scope["run_id"].as_str().unwrap_or_default();
    let digest = scope["plan_digest"].as_str();
    if let Some(current) = against.digest {
        ensure!(
            digest == Some(current(tool)?.as_str()),
            "the review's selection differs from a full `measure {tool}` of the project as it is now"
        );
    }
    if let Some(stored) = against.stored {
        let Some(record) = stored(run_id)? else {
            bail!("run {run_id} is not in the run store, so its scope cannot be established");
        };
        ensure!(
            record.kind.as_deref() == Some("full")
                && record.status != "running"
                && record.plan_digest.as_deref() == digest,
            "the run store records run {run_id} as {} ({}), not as the full run the review claims",
            record.kind.as_deref().unwrap_or("of unknown kind"),
            record.status
        );
    }
    Ok(())
}

/// No promise `not_evaluated`, no gate `not_run`: a review edited to claim
/// a full run still says what it did not do.
fn unevaluated(review: &Value) -> Result<()> {
    let rows = |field: &str| review[field].as_array().cloned().unwrap_or_default();
    if let Some(promise) = rows("scenarios")
        .iter()
        .find(|s| s["promise_health"] == "not_evaluated")
    {
        bail!("promise {} was not evaluated", promise["id"]);
    }
    if let Some(gate) = rows("outcome_matrix")
        .iter()
        .find(|g| g["verdict"] == "not_run")
    {
        bail!("gate {}/{} was not run", gate["kind"], gate["id"]);
    }
    Ok(())
}

/// The run store's record of `run_id`, if the store at `path` has it.
pub(crate) fn stored_run(path: &std::path::Path, run_id: &str) -> Result<Option<StoredRun>> {
    let store = crate::store::Store::open_existing(path)?;
    let rows = store
        .rows(
            "SELECT kind, status, plan_digest FROM run WHERE run_id = ?1",
            vec![turso::Value::Text(run_id.to_owned())],
        )
        .context("reading the run's kind (the store needs schema step 2)")?;
    let text = |value: &turso::Value| match value {
        turso::Value::Text(text) => Some(text.clone()),
        _ => None,
    };
    Ok(rows.first().map(|row| StoredRun {
        kind: text(&row[0]),
        status: text(&row[1]).unwrap_or_default(),
        plan_digest: text(&row[2]),
    }))
}

#[cfg(test)]
mod tests {
    use super::{establish, Against, StoredRun};
    use serde_json::{json, Value};

    fn review(kind: &str, run: u64, total: u64, digest: &str) -> Value {
        json!({"meta": {"run_scope": {"run_id": "r1", "tool": "promises", "kind": kind,
            "plan_digest": digest, "gates_run": run, "gates_total": total, "carried": 0}},
            "scenarios": [{"id": "search", "promise_health": "pass"}],
            "outcome_matrix": [{"kind": "capacity_budgets", "id": "a", "verdict": "pass"}]})
    }

    fn stored(kind: &str, digest: &str) -> StoredRun {
        StoredRun {
            kind: Some(kind.into()),
            status: "completed".into(),
            plan_digest: Some(digest.into()),
        }
    }

    #[test]
    fn only_a_full_run_recorded_as_full_establishes_its_scope() {
        let current = |_: &str| Ok("FULL".to_owned());
        let in_store = |record: Option<StoredRun>| move |_: &str| Ok(record.clone());
        let full_run = in_store(Some(stored("full", "FULL")));
        let partial_run = in_store(Some(stored("partial", "FULL")));
        let missing = in_store(None);
        let checked =
            |review: &Value, stored: &dyn Fn(&str) -> anyhow::Result<Option<StoredRun>>| {
                establish(
                    review,
                    &Against {
                        digest: Some(&current),
                        stored: Some(stored),
                    },
                )
            };
        assert!(checked(&review("full", 60, 60, "FULL"), &full_run).is_ok());
        // A legacy review, a partial one, one carrying rows or not evaluating a promise.
        assert!(checked(&json!({"meta": {}}), &full_run).is_err());
        assert!(checked(&review("partial", 12, 60, "FULL"), &full_run).is_err());
        let mut carried = review("full", 60, 60, "FULL");
        carried["meta"]["run_scope"]["carried"] = json!(3);
        assert!(checked(&carried, &full_run).is_err());
        let mut unevaluated = review("full", 60, 60, "FULL");
        unevaluated["scenarios"][0]["promise_health"] = json!("not_evaluated");
        assert!(checked(&unevaluated, &full_run).is_err());
        // A subset edited to claim 1 of 1: its digest is not the full plan's.
        assert!(checked(&review("full", 1, 1, "SUBSET"), &full_run).is_err());
        // Two complementary subsets offered as a whole: whatever the review
        // claims, the store records the run as partial, or not at all.
        assert!(checked(&review("full", 60, 60, "FULL"), &partial_run).is_err());
        assert!(checked(&review("full", 60, 60, "FULL"), &missing).is_err());
        // An archived review is checked on its own record.
        let archived = Against {
            digest: None,
            stored: None,
        };
        assert!(establish(&review("full", 60, 60, "ANY"), &archived).is_ok());
        assert!(establish(&review("partial", 1, 60, "ANY"), &archived).is_err());
    }
}
