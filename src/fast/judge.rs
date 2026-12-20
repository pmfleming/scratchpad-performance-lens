//! What a coordinate's first observation says against its reference, and
//! what each later observation shows on the same basis.
//!
//! Unexpected is any of: outside the band, slower or faster; a budget
//! category other than the reference's, either way, even inside the band;
//! a workload newly missed; a failure the reference did not have (or a
//! failure where the reference had none, or the reverse). Being near a
//! budget triggers nothing. A failure the reference had too (same kind,
//! same last completed and stalled step) is known: shown, not repeated.
//! Without a reference a coordinate is judged on its budget only.
use super::observe::{Observation, STATUS};
use super::reference::Reference;
use super::vote::Mark;
use serde::Serialize;

/// The basis a first observation was unexpected on; later observations
/// are marked on the same basis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Basis {
    /// Outside the band.
    Band,
    /// Another budget category (or over budget without a reference).
    Budget,
    /// A workload or result missing.
    Presence,
}

/// What a first observation says.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum First {
    Expected,
    /// No reference, and nothing against its budget.
    Unreferenced,
    /// The reference's own failure.
    Known(String),
    /// A failure (or recovery) the reference did not have: straight to one
    /// normal-protocol check, never voted on.
    NewFailure(String),
    /// Unexpected: to be repeated and voted on.
    Trigger {
        basis: Basis,
        mark: Mark,
        reason: String,
    },
}

impl First {
    pub(crate) fn trigger(&self) -> Option<(Basis, &Mark)> {
        match self {
            Self::Trigger { basis, mark, .. } => Some((*basis, mark)),
            _ => None,
        }
    }
}

/// The first observation of a coordinate against its reference; `None`
/// observation means the coordinate was not measured (its case ran).
pub(crate) fn first(reference: Option<&Reference>, observation: Option<&Observation>) -> First {
    let status = observation.map_or_else(
        || reference.is_some_and(|r| r.coordinate.ends_with(&format!("|{STATUS}"))),
        |o| o.metric == STATUS,
    );
    if status {
        return first_status(reference, observation);
    }
    match (reference, observation) {
        (None, None) => First::Unreferenced,
        (None, Some(observation)) => unreferenced(observation),
        (Some(_), None) => trigger(
            Basis::Presence,
            Mark::Missing,
            "a workload the reference measured is missing".into(),
        ),
        (Some(reference), Some(observation)) => against(reference, observation),
    }
}

fn trigger(basis: Basis, mark: Mark, reason: String) -> First {
    First::Trigger {
        basis,
        mark,
        reason,
    }
}

fn first_status(reference: Option<&Reference>, observation: Option<&Observation>) -> First {
    let seen = observation.and_then(|o| o.failure.as_ref());
    let known = reference.and_then(|r| r.failure.as_ref());
    match (seen, known) {
        (Some(seen), Some(known)) if seen.same(known) => First::Known(seen.describe()),
        (Some(seen), Some(known)) => First::NewFailure(format!(
            "{} (the reference: {})",
            seen.describe(),
            known.describe()
        )),
        (Some(seen), None) => First::NewFailure(seen.describe()),
        (None, Some(known)) => First::NewFailure(format!(
            "no longer fails (the reference: {})",
            known.describe()
        )),
        (None, None) if reference.is_none() => First::Unreferenced,
        (None, None) => First::Expected,
    }
}

fn over_budget(category: Option<&str>) -> bool {
    matches!(category, Some("over" | "fail"))
}

fn unreferenced(observation: &Observation) -> First {
    if over_budget(observation.category.as_deref()) {
        return trigger(
            Basis::Budget,
            mark(Basis::Budget, None, Some(observation)),
            "over its budget, with no reference".into(),
        );
    }
    First::Unreferenced
}

fn against(reference: &Reference, observation: &Observation) -> First {
    if observation.value.is_none() {
        return trigger(Basis::Presence, Mark::Missing, "no value".into());
    }
    let category = mark(Basis::Budget, Some(reference), Some(observation));
    if category != Mark::Inside {
        let reason = format!(
            "budget category {} (the reference: {})",
            observation.category.as_deref().unwrap_or("none"),
            reference.category.as_deref().unwrap_or("none")
        );
        return trigger(Basis::Budget, category, reason);
    }
    let band = mark(Basis::Band, Some(reference), Some(observation));
    if band != Mark::Inside {
        let ratio = observation.value.unwrap_or(f64::NAN) / reference.value.unwrap_or(f64::NAN);
        let reason = format!(
            "{} outside the band ({ratio:.3}x the reference)",
            band.name()
        );
        return trigger(Basis::Band, band, reason);
    }
    First::Expected
}

/// What `observation` shows on `basis` against `reference`.
pub(crate) fn mark(
    basis: Basis,
    reference: Option<&Reference>,
    observation: Option<&Observation>,
) -> Mark {
    let Some(observation) = observation.filter(|o| o.value.is_some()) else {
        return Mark::Missing;
    };
    match basis {
        Basis::Presence => Mark::Inside,
        Basis::Band => reference
            .and_then(Reference::band)
            .map_or(Mark::Inside, |band| {
                band.side(observation.value.unwrap_or(f64::NAN)).into()
            }),
        Basis::Budget => budget_mark(reference, observation),
    }
}

fn budget_mark(reference: Option<&Reference>, observation: &Observation) -> Mark {
    let seen = observation.category.as_deref();
    match reference {
        Some(reference) => match (seen, reference.category.as_deref()) {
            (Some(seen), Some(known)) if seen != known => Mark::Category(seen.into()),
            _ => Mark::Inside,
        },
        None if over_budget(seen) => Mark::Category(seen.unwrap_or_default().into()),
        None => Mark::Inside,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{first, mark, Basis, First};
    use crate::fast::band::Band;
    use crate::fast::observe::{Failure, Kind, Observation, STATUS};
    use crate::fast::reference::{Reference, Source};
    use crate::fast::vote::Mark;

    pub(crate) fn observation(value: Option<f64>, category: Option<&str>) -> Observation {
        Observation {
            case_id: "capacity_budgets/x".into(),
            workload: Some(10.0),
            metric: "elapsed_ms".into(),
            value,
            limit: Some(100.0),
            category: category.map(str::to_owned),
            failure: None,
            protocol: "p".into(),
            kind: Kind::Probe,
        }
    }

    pub(crate) fn reference(observation: &Observation) -> Reference {
        let source = Source {
            project_id: "p",
            definition: "d",
            machine: "m",
            run_id: None,
            origin: "history",
            provisional: false,
            observed_at: 0.0,
            reason: "test".into(),
        };
        Reference::new(
            observation,
            &Band::new(observation.value.unwrap_or(1.0), 1.2, &[]),
            &source,
        )
    }

    fn failure(stalled: f64) -> Failure {
        Failure {
            kind: "timeout".into(),
            last_completed: Some(1024.0),
            stalled: Some(stalled),
            detail: String::new(),
        }
    }

    #[test]
    fn a_first_observation_is_expected_unexpected_known_or_new() {
        let base = observation(Some(50.0), Some("within"));
        let known = reference(&base);
        assert_eq!(
            first(Some(&known), Some(&observation(Some(55.0), Some("within")))),
            First::Expected
        );
        let slower = first(Some(&known), Some(&observation(Some(70.0), Some("within"))));
        assert_eq!(slower.trigger(), Some((Basis::Band, &Mark::Slower)));
        let faster = first(Some(&known), Some(&observation(Some(30.0), Some("within"))));
        assert_eq!(faster.trigger(), Some((Basis::Band, &Mark::Faster)));
        // A budget flip wins even inside the band.
        let flipped = first(Some(&known), Some(&observation(Some(55.0), Some("over"))));
        assert_eq!(
            flipped.trigger(),
            Some((Basis::Budget, &Mark::Category("over".into())))
        );
        assert_eq!(
            first(Some(&known), None).trigger(),
            Some((Basis::Presence, &Mark::Missing))
        );
        // No reference: the budget only.
        assert_eq!(
            first(None, Some(&observation(Some(500.0), Some("within")))),
            First::Unreferenced
        );
        assert!(first(None, Some(&observation(Some(500.0), Some("over"))))
            .trigger()
            .is_some());
        // Status: the same failure is known, any other is new, recovery too.
        let mut status = observation(None, None);
        status.metric = STATUS.into();
        status.workload = None;
        status.failure = Some(failure(2048.0));
        let failed = reference(&status);
        assert!(matches!(
            first(Some(&failed), Some(&status)),
            First::Known(_)
        ));
        let mut earlier = status.clone();
        earlier.failure = Some(failure(1500.0));
        assert!(matches!(
            first(Some(&failed), Some(&earlier)),
            First::NewFailure(_)
        ));
        let mut fine = status.clone();
        fine.failure = None;
        assert!(matches!(
            first(Some(&failed), Some(&fine)),
            First::NewFailure(_)
        ));
        assert!(matches!(first(None, Some(&status)), First::NewFailure(_)));
        assert_eq!(first(None, Some(&fine)), First::Unreferenced);
    }

    #[test]
    fn later_observations_are_marked_on_the_first_ones_basis() {
        let known = reference(&observation(Some(50.0), Some("within")));
        let later = observation(Some(70.0), Some("over"));
        assert_eq!(mark(Basis::Band, Some(&known), Some(&later)), Mark::Slower);
        assert_eq!(
            mark(Basis::Budget, Some(&known), Some(&later)),
            Mark::Category("over".into())
        );
        assert_eq!(
            mark(Basis::Presence, Some(&known), Some(&later)),
            Mark::Inside
        );
        assert_eq!(mark(Basis::Band, Some(&known), None), Mark::Missing);
    }
}
