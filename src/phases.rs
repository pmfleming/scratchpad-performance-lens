//! Monotonic spans of one `measure` invocation: where the lens's own time goes.
//!
//! Spans nest. A span's `elapsed_seconds` includes its children and its
//! `exclusive_seconds` does not, so summing `exclusive_seconds` over a tree
//! never counts a second twice. Recording is scoped to the thread that runs
//! `measure`; outside it every span is a no-op.
use crate::artifacts::measure_run::{
    ArtifactCount, CargoTarget, PhaseKind, PhaseOutcome, PhaseSpan, PhaseTotal,
};
use std::cell::RefCell;
use std::time::Instant;

struct Open {
    span: PhaseSpan,
    started: Instant,
}

struct Recorder {
    origin: Instant,
    open: Vec<Open>,
    closed: Vec<PhaseSpan>,
}

thread_local! {
    static RECORDER: RefCell<Option<Recorder>> = const { RefCell::new(None) };
}

/// Starts recording on this thread; `origin` is the run's start.
pub(crate) fn activate(origin: Instant) {
    RECORDER.with(|slot| {
        slot.replace(Some(Recorder {
            origin,
            open: Vec::new(),
            closed: Vec::new(),
        }))
    });
}

/// Stops recording on this thread and drops unclaimed spans.
pub(crate) fn deactivate() {
    RECORDER.with(|slot| slot.replace(None));
}

/// The closed outermost spans recorded since the last call.
pub(crate) fn take_closed() -> Vec<PhaseSpan> {
    RECORDER.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|recorder| std::mem::take(&mut recorder.closed))
            .unwrap_or_default()
    })
}

/// An open span; it closes when dropped.
pub(crate) struct Span {
    depth: Option<usize>,
}

/// Opens a span of `kind` named `label` until the returned guard is dropped.
pub(crate) fn start(kind: PhaseKind, label: impl Into<String>) -> Span {
    let depth = RECORDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let recorder = slot.as_mut()?;
        let started = Instant::now();
        recorder.open.push(Open {
            span: PhaseSpan {
                kind,
                label: label.into(),
                started_seconds: started.duration_since(recorder.origin).as_secs_f64(),
                ..PhaseSpan::default()
            },
            started,
        });
        Some(recorder.open.len() - 1)
    });
    Span { depth }
}

impl Span {
    fn edit(&self, change: impl FnOnce(&mut PhaseSpan)) {
        let Some(depth) = self.depth else {
            return;
        };
        RECORDER.with(|slot| {
            if let Some(open) = slot
                .borrow_mut()
                .as_mut()
                .and_then(|recorder| recorder.open.get_mut(depth))
            {
                change(&mut open.span);
            }
        });
    }

    pub(crate) fn outcome(&self, outcome: PhaseOutcome) {
        self.edit(|span| span.outcome = Some(outcome));
    }

    pub(crate) fn group(&self, group: impl Into<String>) {
        let group = group.into();
        self.edit(|span| span.group = Some(group));
    }

    pub(crate) fn log(&self, log: impl Into<String>) {
        let log = log.into();
        self.edit(|span| span.log = Some(log));
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some(depth) = self.depth else {
            return;
        };
        RECORDER.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(recorder) = slot.as_mut() else {
                return;
            };
            // Guards close in reverse order of opening; a span left open by an
            // unwinding child closes with its parent.
            while recorder.open.len() > depth {
                let Open { mut span, started } = recorder.open.pop().expect("open span");
                span.elapsed_seconds = started.elapsed().as_secs_f64();
                let children: f64 = span
                    .children
                    .iter()
                    .map(|child| child.elapsed_seconds)
                    .sum();
                span.exclusive_seconds = (span.elapsed_seconds - children).max(0.0);
                match recorder.open.last_mut() {
                    Some(parent) => parent.span.children.push(span),
                    None => recorder.closed.push(span),
                }
            }
        });
    }
}

/// Runs `work` inside a span of `kind` named `label`.
#[cfg(test)]
pub(crate) fn timed<T>(kind: PhaseKind, label: impl Into<String>, work: impl FnOnce() -> T) -> T {
    let _span = start(kind, label);
    work()
}

/// Records on a build span what Cargo's `--message-format=json` output in
/// `messages` says it built: the project's own targets one by one with their
/// `fresh` flag, dependency artifacts as a count.
pub(crate) fn record_build(span: &Span, messages: &[u8], success: bool) {
    let mut targets = Vec::new();
    let mut dependencies = ArtifactCount::default();
    for message in String::from_utf8_lossy(messages)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
    {
        let fresh = message["fresh"].as_bool().unwrap_or(false);
        if message["package_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("path+"))
        {
            targets.push(CargoTarget {
                name: message["target"]["name"].as_str().unwrap_or("").into(),
                kind: message["target"]["kind"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|kind| kind.as_str().map(str::to_owned))
                    .collect(),
                fresh,
            });
        } else {
            dependencies.total += 1;
            dependencies.fresh += usize::from(fresh);
        }
    }
    span.edit(|span| {
        span.cargo_targets = targets;
        span.dependency_artifacts = Some(dependencies);
    });
    span.outcome(if success {
        PhaseOutcome::Ok
    } else {
        PhaseOutcome::Failed
    });
}

/// Runs fallible `work` inside a span that records whether it succeeded.
pub(crate) fn timed_result<T, E>(
    kind: PhaseKind,
    label: impl Into<String>,
    work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let span = start(kind, label);
    let result = work();
    span.outcome(if result.is_ok() {
        PhaseOutcome::Ok
    } else {
        PhaseOutcome::Failed
    });
    result
}

/// Exclusive seconds and span count per kind over `spans` and their children.
pub(crate) fn totals<'a>(spans: impl IntoIterator<Item = &'a PhaseSpan>) -> Vec<PhaseTotal> {
    fn add(span: &PhaseSpan, totals: &mut Vec<PhaseTotal>) {
        match totals.iter_mut().find(|total| total.kind == span.kind) {
            Some(total) => {
                total.count += 1;
                total.exclusive_seconds += span.exclusive_seconds;
            }
            None => totals.push(PhaseTotal {
                kind: span.kind,
                count: 1,
                exclusive_seconds: span.exclusive_seconds,
            }),
        }
        span.children.iter().for_each(|child| add(child, totals));
    }
    let mut totals = Vec::new();
    spans.into_iter().for_each(|span| add(span, &mut totals));
    totals.sort_by(|left, right| right.exclusive_seconds.total_cmp(&left.exclusive_seconds));
    totals
}

#[cfg(test)]
mod tests {
    use super::{activate, deactivate, start, take_closed, timed, totals};
    use crate::artifacts::measure_run::{PhaseKind, PhaseOutcome};
    use std::time::{Duration, Instant};

    #[test]
    fn nested_spans_separate_exclusive_from_inclusive_time() {
        activate(Instant::now());
        {
            let outer = start(PhaseKind::BenchExecutable, "suite");
            std::thread::sleep(Duration::from_millis(20));
            timed(PhaseKind::Control, "hash", || {
                std::thread::sleep(Duration::from_millis(30))
            });
            outer.outcome(PhaseOutcome::Ok);
        }
        timed(PhaseKind::ArtifactWrite, "write", || ());
        let closed = take_closed();
        deactivate();
        assert_eq!(closed.len(), 2);
        let outer = &closed[0];
        assert_eq!(outer.children.len(), 1);
        assert_eq!(outer.outcome, Some(PhaseOutcome::Ok));
        let child = &outer.children[0];
        assert!(child.elapsed_seconds >= 0.03);
        assert!(child.started_seconds >= outer.started_seconds);
        let sum = outer.exclusive_seconds + child.exclusive_seconds;
        assert!((sum - outer.elapsed_seconds).abs() < 1e-9);
        assert!(outer.exclusive_seconds >= 0.02);
        let kinds = totals(&closed);
        assert_eq!(kinds.len(), 3);
        assert!(kinds.iter().all(|total| total.count == 1));
        assert!(take_closed().is_empty());
    }

    #[test]
    fn spans_are_free_and_unrecorded_outside_a_run() {
        deactivate();
        let span = start(PhaseKind::Build, "outside");
        span.outcome(PhaseOutcome::Failed);
        drop(span);
        assert!(take_closed().is_empty());
    }

    #[test]
    fn a_child_left_open_closes_with_its_parent() {
        activate(Instant::now());
        let outer = start(PhaseKind::ProbeLaunch, "outer");
        std::mem::forget(start(PhaseKind::Control, "leaked"));
        drop(outer);
        let closed = take_closed();
        deactivate();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].children[0].label, "leaked");
    }
}
