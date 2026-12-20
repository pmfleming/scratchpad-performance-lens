//! One provenance context per `measure` invocation, checked again at its end.
//!
//! Hashing every tracked source of the project costs the same for each
//! producer, and the sources must not change during a run anyway. A run
//! therefore computes the context once, after its builds and before its
//! first producer, and every producer's evidence is bound to it. At the end
//! the context is computed again: if it differs, the sources changed under
//! the run, and nothing the run wrote is evidence.
use super::compute_context;
use crate::artifacts::measure_run::{SourceCheck, SourceStatus};
use serde_json::Value;
use std::cell::RefCell;
use std::path::{Path, PathBuf};

struct RunContext {
    root: PathBuf,
    value: Option<Value>,
}

thread_local! {
    static RUN_CONTEXT: RefCell<Option<RunContext>> = const { RefCell::new(None) };
}

/// Runs `work` with one context for `root`, computed at its first request.
pub(crate) fn with_run_context<T>(root: &Path, work: impl FnOnce() -> T) -> T {
    let run = RunContext {
        root: root.to_owned(),
        value: None,
    };
    crate::scoped::with_value(&RUN_CONTEXT, run, work)
}

/// The run's context for `root`, when a run for `root` is active.
pub(super) fn shared(root: &Path) -> Option<Value> {
    RUN_CONTEXT.with(|slot| {
        let mut slot = slot.borrow_mut();
        let run = slot.as_mut().filter(|run| run.root == root)?;
        Some(
            run.value
                .get_or_insert_with(|| compute_context(root))
                .clone(),
        )
    })
}

/// Computes the context of `root` again and compares it with the one the run
/// used. `None` when the run never computed one.
pub(crate) fn recheck(root: &Path) -> Option<SourceCheck> {
    let used = RUN_CONTEXT.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|run| run.root == root)
            .and_then(|run| run.value.clone())
    })?;
    Some(compare(&used, &compute_context(root)))
}

/// Which top-level parts of the context differ between `used` and `now`.
pub(crate) fn compare(used: &Value, now: &Value) -> SourceCheck {
    let mut changed: Vec<String> = used
        .as_object()
        .into_iter()
        .chain(now.as_object())
        .flat_map(|fields| fields.keys())
        .filter(|key| used[key.as_str()] != now[key.as_str()])
        .cloned()
        .collect();
    changed.sort_unstable();
    changed.dedup();
    SourceCheck {
        status: if changed.is_empty() {
            SourceStatus::Unchanged
        } else {
            SourceStatus::Changed
        },
        changed,
    }
}

#[cfg(test)]
mod tests {
    use super::{recheck, with_run_context};
    use crate::artifacts::measure_run::SourceStatus;

    #[test]
    fn a_run_hashes_once_and_detects_a_change_under_it() -> anyhow::Result<()> {
        let root = crate::provenance::git_fixture()?;
        with_run_context(root.path(), || -> anyhow::Result<()> {
            assert!(recheck(root.path()).is_none(), "nothing computed yet");
            let first = crate::provenance::context(root.path());
            // Producers inside the run see the run's context, not each their own.
            crate::provenance::with_run_snapshot(root.path(), || {
                assert_eq!(crate::provenance::context(root.path()), first);
            });
            assert_eq!(
                recheck(root.path()).unwrap().status,
                SourceStatus::Unchanged
            );
            std::fs::write(root.path().join("Cargo.lock"), "edited during the run")?;
            assert_eq!(crate::provenance::context(root.path()), first);
            let check = recheck(root.path()).unwrap();
            assert_eq!(check.status, SourceStatus::Changed);
            assert!(check.changed.contains(&"source_fingerprint".to_owned()));
            Ok(())
        })?;
        assert_ne!(
            crate::provenance::context(root.path())["source_fingerprint"],
            serde_json::Value::Null
        );
        Ok(())
    }
}
