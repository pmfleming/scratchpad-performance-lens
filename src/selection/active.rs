//! What a partial run's producers measure. Outside a partial run nothing is
//! active and every producer measures what it always did.
//!
//! - Criterion suites run with one anchored alternation of the selected
//!   exact ids, into a Criterion directory the run owns, and the produced
//!   set must equal the selected set: no stale case file of an earlier run
//!   can be read as this run's.
//! - Capacity and resource producers run the selected scenarios (fixture
//!   groups are whole by selection).
use crate::artifacts::selection_plan::{RunKind, RunScope};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

/// A partial run's selection, as its producers need it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Active {
    /// The Criterion directory the run owns.
    pub(crate) criterion_home: PathBuf,
    /// Exact Criterion ids (`group/parameter`) by suite.
    pub(crate) criterion: BTreeMap<String, BTreeSet<String>>,
    /// Probe scenario ids by probe (`capacity_probe`, `resource_probe`).
    pub(crate) scenarios: BTreeMap<String, BTreeSet<String>>,
}

impl Active {
    /// From the measured cases' inventory ids.
    pub(crate) fn from_cases<'a>(
        criterion_home: PathBuf,
        cases: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Self {
        let mut active = Self {
            criterion_home,
            ..Self::default()
        };
        for (case_id, suite) in cases {
            let Some((kind, id)) = case_id.split_once('/') else {
                continue;
            };
            let (map, key) = match (kind, suite) {
                ("criterion", Some(suite)) => (&mut active.criterion, suite),
                ("capacity_budgets", _) => (&mut active.scenarios, "capacity_probe"),
                ("resource_budgets", _) => (&mut active.scenarios, "resource_probe"),
                _ => continue,
            };
            map.entry(key.to_owned()).or_default().insert(id.to_owned());
        }
        active
    }

    /// The suites of `suites` the run measures.
    pub(crate) fn suites<'a>(&self, suites: &[&'a str]) -> Vec<&'a str> {
        suites
            .iter()
            .filter(|suite| self.criterion.contains_key(**suite))
            .copied()
            .collect()
    }

    /// The Criterion filter selecting exactly the suite's selected ids.
    pub(crate) fn filter(&self, suite: &str) -> Option<String> {
        let ids = self.criterion.get(suite)?;
        let alternatives: Vec<String> = ids.iter().map(|id| escape(id)).collect();
        Some(format!("^(?:{})$", alternatives.join("|")))
    }

    /// The selected scenarios of `probe`, in the order of `all`.
    pub(crate) fn scenarios_of<'a>(&self, probe: &str, all: &[&'a str]) -> Vec<&'a str> {
        let selected = self.scenarios.get(probe);
        all.iter()
            .filter(|id| selected.is_some_and(|selected| selected.contains(**id)))
            .copied()
            .collect()
    }
}

/// `text` as a regular expression matching only itself.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// What the review of the run in progress may claim: the run's scope and
/// the gates it did not run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReviewScope {
    pub(crate) scope: RunScope,
    pub(crate) not_run: BTreeSet<String>,
    /// The accepted baseline of the output directory (a partial run writes
    /// elsewhere but compares with it).
    pub(crate) baseline: Option<PathBuf>,
}

impl ReviewScope {
    pub(crate) fn partial(&self) -> bool {
        self.scope.kind == RunKind::Partial
    }

    /// Whether the run evaluates `promise`.
    pub(crate) fn evaluates(&self, promise: &str) -> bool {
        !self.partial() || self.scope.evaluated_promises.iter().any(|p| p == promise)
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<Rc<Active>>> = const { RefCell::new(None) };
    static SCOPE: RefCell<Option<Rc<ReviewScope>>> = const { RefCell::new(None) };
}

/// Runs `work` with `slot` holding `value`, when there is one.
fn with_slot<S: 'static, T>(
    slot: &'static std::thread::LocalKey<RefCell<Option<Rc<S>>>>,
    value: Option<S>,
    work: impl FnOnce() -> T,
) -> T {
    match value {
        Some(value) => crate::scoped::with_value(slot, Rc::new(value), work),
        None => work(),
    }
}

/// Runs `work` with `scope` as the run's review scope.
pub(crate) fn with_scope<T>(scope: Option<ReviewScope>, work: impl FnOnce() -> T) -> T {
    with_slot(&SCOPE, scope, work)
}

/// The review scope of the run in progress, if it resolved one.
pub(crate) fn review_scope() -> Option<Rc<ReviewScope>> {
    SCOPE.with(|slot| slot.borrow().clone())
}

/// Runs `work` with `active` as the run's selection.
pub(crate) fn with<T>(active: Option<Active>, work: impl FnOnce() -> T) -> T {
    with_slot(&ACTIVE, active, work)
}

/// The active selection of the run in progress, if it is partial.
pub(crate) fn current() -> Option<Rc<Active>> {
    ACTIVE.with(|slot| slot.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::Active;

    #[test]
    fn criterion_ids_become_one_exact_filter_per_suite_and_scenarios_keep_their_order() {
        let active = Active::from_cases(
            "/run/criterion".into(),
            [
                (
                    "criterion/tab_reorder_latency/1000",
                    Some("promise_latency"),
                ),
                ("criterion/a.b/(1)", Some("promise_latency")),
                ("capacity_budgets/tab_count_ceiling", None),
                ("resource_budgets/b", None),
                ("resource_budgets/a", None),
                ("probe_measurements/x", None),
            ],
        );
        assert_eq!(
            active.filter("promise_latency").unwrap(),
            r"^(?:a\.b/\(1\)|tab_reorder_latency/1000)$"
        );
        assert_eq!(active.filter("search_speed"), None);
        assert_eq!(
            active.suites(&["search_speed", "promise_latency"]),
            ["promise_latency"]
        );
        assert_eq!(
            active.scenarios_of("resource_probe", &["a", "c", "b"]),
            ["a", "b"]
        );
        assert!(active.scenarios_of("capacity_probe", &["other"]).is_empty());
    }
}
