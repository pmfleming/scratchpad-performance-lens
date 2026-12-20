//! A screen's coordinates across its passes: the first observation of each
//! against its reference, the marks of its repeats, the vote, and the word
//! it ends with.
use super::judge::{self, Basis, First};
use super::observe::Observation;
use super::reference::{self, Reference};
use super::vote::{self, Mark, Vote};
use std::collections::{BTreeMap, BTreeSet};

/// The word a coordinate ends the screen with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Word {
    Expected,
    Unreferenced,
    Known,
    Changed,
    Transient,
    Unresolved,
    NewFailure,
}

impl Word {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Expected => "expected",
            Self::Unreferenced => "unreferenced",
            Self::Known => "known",
            Self::Changed => "changed",
            Self::Transient => "transient",
            Self::Unresolved => "unresolved",
            Self::NewFailure => "new_failure",
        }
    }

    /// Whether the full check takes the coordinate's case.
    pub(crate) fn flagged(self) -> bool {
        matches!(self, Self::Changed | Self::Unresolved | Self::NewFailure)
    }
}

/// One coordinate through the screen.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) coordinate: String,
    pub(crate) case_id: String,
    /// The repeat unit (the producer) that measured it.
    pub(crate) unit: String,
    pub(crate) reference: Option<Reference>,
    pub(crate) first: First,
    /// Every scored observation: value (none when missing) and mark.
    pub(crate) values: Vec<Option<f64>>,
    pub(crate) marks: Vec<Mark>,
    pub(crate) limit: Option<f64>,
    pub(crate) protocol: String,
}

impl Entry {
    pub(crate) fn basis(&self) -> Option<Basis> {
        self.first.trigger().map(|(basis, _)| basis)
    }

    pub(crate) fn vote(&self) -> Vote {
        match &self.first {
            First::Trigger { .. } => vote::decide(&self.marks),
            _ => Vote::Expected,
        }
    }

    /// Adds a later observation (none: missing), marked on the first's basis.
    pub(crate) fn observe(&mut self, observation: Option<&Observation>) {
        let Some(basis) = self.basis() else {
            return;
        };
        self.values.push(observation.and_then(|o| o.value));
        self.marks
            .push(judge::mark(basis, self.reference.as_ref(), observation));
    }

    /// Wants another observation.
    pub(crate) fn pending(&self) -> bool {
        self.vote() == Vote::Again
    }

    pub(crate) fn word(&self) -> Word {
        match &self.first {
            First::Expected => Word::Expected,
            First::Unreferenced => Word::Unreferenced,
            First::Known(_) => Word::Known,
            First::NewFailure(_) => Word::NewFailure,
            First::Trigger { .. } => match self.vote() {
                Vote::Changed => Word::Changed,
                Vote::Transient => Word::Transient,
                // A repeat that could not be taken leaves it unresolved.
                _ => Word::Unresolved,
            },
        }
    }

    /// The side of a trigger: `slower`, `faster`, `budget over`, `missing`.
    pub(crate) fn side(&self) -> Option<String> {
        self.first.trigger().map(|(_, mark)| mark.name())
    }

    pub(crate) fn reason(&self) -> String {
        match &self.first {
            First::Expected => String::new(),
            First::Unreferenced => "no reference on this machine and protocol".into(),
            First::Known(failure) | First::NewFailure(failure) => failure.clone(),
            First::Trigger { reason, .. } => reason.clone(),
        }
    }
}

/// Every coordinate of a screen.
#[derive(Clone, Debug, Default)]
pub(crate) struct Screen {
    pub(crate) entries: BTreeMap<String, Entry>,
}

/// What a pass measured: each observation with the unit that measured it.
pub(crate) type Pass<'a> = &'a [(String, Observation)];

/// A case's definition (the reference key's second part).
pub(crate) type Definitions = BTreeMap<String, String>;

impl Screen {
    /// The first observations of the cases in `scored` against `references`;
    /// a reference's coordinate a scored case did not report (under the
    /// protocol the case was measured with) is missing unless the case
    /// failed.
    pub(crate) fn judge(
        references: &BTreeMap<String, Reference>,
        definitions: &Definitions,
        pass: Pass<'_>,
        scored: &BTreeSet<String>,
    ) -> Self {
        let mut screen = Self::default();
        for (unit, observation) in pass.iter().filter(|(_, o)| scored.contains(&o.case_id)) {
            let definition = definitions.get(&observation.case_id);
            let found = definition.and_then(|definition| {
                references.get(&reference::key(
                    &observation.coordinate(),
                    definition,
                    &observation.protocol,
                ))
            });
            screen.insert(unit, found, Some(observation));
        }
        screen.missing(references, definitions, pass, scored);
        screen
    }

    fn insert(
        &mut self,
        unit: &str,
        reference: Option<&Reference>,
        observation: Option<&Observation>,
    ) {
        let first = judge::first(reference, observation);
        let (coordinate, case_id, protocol) = match (observation, reference) {
            (Some(o), _) => (o.coordinate(), o.case_id.clone(), o.protocol.clone()),
            (None, Some(r)) => (r.coordinate.clone(), r.case_id.clone(), r.protocol.clone()),
            (None, None) => return,
        };
        let marks = first
            .trigger()
            .map(|(_, mark)| vec![mark.clone()])
            .unwrap_or_default();
        self.entries.insert(
            coordinate.clone(),
            Entry {
                coordinate,
                case_id,
                unit: unit.to_owned(),
                reference: reference.cloned(),
                first,
                values: vec![observation.and_then(|o| o.value)],
                marks,
                limit: observation.and_then(|o| o.limit),
                protocol,
            },
        );
    }

    /// References of scored cases that the pass did not report.
    fn missing(
        &mut self,
        references: &BTreeMap<String, Reference>,
        definitions: &Definitions,
        pass: Pass<'_>,
        scored: &BTreeSet<String>,
    ) {
        let failed: BTreeSet<&str> = pass
            .iter()
            .filter(|(_, o)| o.failure.is_some())
            .map(|(_, o)| o.case_id.as_str())
            .collect();
        let measured: BTreeMap<&str, (&str, &str)> = pass
            .iter()
            .map(|(unit, o)| (o.case_id.as_str(), (unit.as_str(), o.protocol.as_str())))
            .collect();
        let absent: Vec<(String, Reference)> = references
            .values()
            .filter(|r| scored.contains(&r.case_id) && !self.entries.contains_key(&r.coordinate))
            .filter(|r| definitions.get(&r.case_id) == Some(&r.definition))
            .filter(|r| !failed.contains(r.case_id.as_str()))
            .filter_map(|r| {
                let (unit, protocol) = measured.get(r.case_id.as_str())?;
                (*protocol == r.protocol).then(|| ((*unit).to_owned(), r.clone()))
            })
            .collect();
        for (unit, reference) in absent {
            self.insert(&unit, Some(&reference), None);
        }
    }

    /// Cases with a coordinate that wants another observation.
    pub(crate) fn pending_cases(&self) -> BTreeSet<String> {
        self.entries
            .values()
            .filter(|entry| entry.pending())
            .map(|entry| entry.case_id.clone())
            .collect()
    }

    /// Marks the pending coordinates of `cases` with what `pass` shows.
    pub(crate) fn record(&mut self, pass: Pass<'_>, cases: &BTreeSet<String>) {
        let seen: BTreeMap<String, &Observation> = pass
            .iter()
            .map(|(_, observation)| (observation.coordinate(), observation))
            .collect();
        for entry in self.entries.values_mut() {
            if !cases.contains(&entry.case_id) || !entry.pending() {
                continue;
            }
            let observation = seen.get(&entry.coordinate).copied();
            entry.observe(observation);
        }
    }

    /// Cases of `unit` whose first observation fell outside on `side`
    /// against a reference, and how many cases of the unit had one.
    pub(crate) fn outside(&self, unit: &str, side: &Mark) -> (BTreeSet<String>, usize) {
        let referenced: BTreeSet<&str> = self
            .entries
            .values()
            .filter(|e| e.unit == unit && e.reference.is_some())
            .map(|e| e.case_id.as_str())
            .collect();
        let outside = self
            .entries
            .values()
            .filter(|e| e.unit == unit && e.first.trigger() == Some((Basis::Band, side)))
            .map(|e| e.case_id.clone())
            .collect();
        (outside, referenced.len())
    }

    /// Why `unit`'s pass is not believed: its hash control (status, median
    /// ratio) moved more than 1.10 or was noisy, or more than a quarter of
    /// its referenced cases (and at least two) fell outside on one side.
    pub(crate) fn crowded_reason(
        &self,
        unit: &str,
        (status, ratio): &(String, Option<f64>),
    ) -> Option<String> {
        let limit = super::history::CONTROL_LIMIT;
        if status == "noisy" || ratio.is_some_and(|r| r > limit) {
            return Some(format!(
                "hash control {status}, moved {:.3}x",
                ratio.unwrap_or(f64::NAN)
            ));
        }
        [Mark::Slower, Mark::Faster].iter().find_map(|side| {
            let (outside, referenced) = self.outside(unit, side);
            crowded(outside.len(), referenced).then(|| {
                format!(
                    "{} of {referenced} referenced cases {}",
                    outside.len(),
                    side.name()
                )
            })
        })
    }

    /// Scores a quarantined unit's replacement `redo` (measured as
    /// `observations`): as the second observation of what the first pass
    /// flagged when the replacement showed the same (`agreed`), else in
    /// place of the first.
    pub(crate) fn adopt(
        &mut self,
        redo: &Screen,
        observations: &[(String, Observation)],
        agreed: bool,
    ) {
        let seen: BTreeMap<String, &Observation> = observations
            .iter()
            .map(|(_, o)| (o.coordinate(), o))
            .collect();
        for (coordinate, replacement) in &redo.entries {
            match self.entries.get_mut(coordinate) {
                Some(entry) if agreed && entry.basis().is_some() => {
                    entry.observe(seen.get(coordinate).copied());
                }
                _ => {
                    self.entries.insert(coordinate.clone(), replacement.clone());
                }
            }
        }
    }

    /// The cases of `unit` a quarantine repeats: all but those whose failure
    /// is already known (a known failure is not repeated: repeating it only
    /// waits out its time limit again).
    pub(crate) fn replaceable(&self, unit: &str) -> BTreeSet<String> {
        let known: BTreeSet<&str> = self
            .entries
            .values()
            .filter(|e| e.word() == Word::Known)
            .map(|e| e.case_id.as_str())
            .collect();
        self.entries
            .values()
            .filter(|e| e.unit == unit && !known.contains(e.case_id.as_str()))
            .map(|e| e.case_id.clone())
            .collect()
    }

    /// Cases to give the full check: every case with a flagged coordinate.
    pub(crate) fn flagged_cases(&self) -> BTreeSet<String> {
        self.entries
            .values()
            .filter(|entry| entry.word().flagged())
            .map(|entry| entry.case_id.clone())
            .collect()
    }
}

/// A unit's first pass is quarantined when more than a quarter of its
/// referenced cases (and at least two) fall outside on one side.
pub(crate) fn crowded(outside: usize, referenced: usize) -> bool {
    outside >= 2 && outside * 4 > referenced
}

#[cfg(test)]
mod tests {
    use super::{crowded, Screen, Word};
    use crate::fast::observe::{Kind, Observation};
    use crate::fast::reference::{self, Reference};
    use std::collections::{BTreeMap, BTreeSet};

    fn observation(case: &str, workload: f64, value: f64) -> Observation {
        Observation {
            case_id: case.into(),
            workload: Some(workload),
            metric: "elapsed_ms".into(),
            value: Some(value),
            limit: None,
            category: None,
            failure: None,
            protocol: "p".into(),
            kind: Kind::Probe,
        }
    }

    fn references(observations: &[Observation]) -> BTreeMap<String, Reference> {
        observations
            .iter()
            .map(|o| {
                let r = crate::fast::judge::tests::reference(o);
                (reference::key(&r.coordinate, "d", &r.protocol), r)
            })
            .collect()
    }

    #[test]
    fn a_screen_repeats_only_what_is_unexpected_and_votes() {
        let refs = references(&[
            observation("a", 1.0, 10.0),
            observation("a", 2.0, 20.0),
            observation("b", 1.0, 10.0),
        ]);
        let definitions = BTreeMap::from([
            ("a".to_owned(), "d".to_owned()),
            ("b".to_owned(), "d".to_owned()),
        ]);
        let scored = BTreeSet::from(["a".to_owned(), "b".to_owned()]);
        let first = vec![
            ("u".to_owned(), observation("a", 1.0, 30.0)),
            ("u".to_owned(), observation("b", 1.0, 10.5)),
        ];
        let mut screen = Screen::judge(&refs, &definitions, &first, &scored);
        // a/2 went missing; a/1 is slower; b is expected.
        assert_eq!(screen.entries.len(), 3);
        assert_eq!(screen.pending_cases(), BTreeSet::from(["a".to_owned()]));
        let again = vec![
            ("u".to_owned(), observation("a", 1.0, 31.0)),
            ("u".to_owned(), observation("a", 2.0, 20.0)),
            ("u".to_owned(), observation("b", 1.0, 99.0)),
        ];
        screen.record(&again, &BTreeSet::from(["a".to_owned()]));
        let words: Vec<(String, Word)> = screen
            .entries
            .values()
            .map(|e| (e.coordinate.clone(), e.word()))
            .collect();
        assert_eq!(
            screen.entries["a|1|elapsed_ms"].word(),
            Word::Changed,
            "{words:?}"
        );
        // a/2 came back: a third observation decides.
        assert!(screen.entries["a|2|elapsed_ms"].pending());
        assert_eq!(
            screen.entries["b|1|elapsed_ms"].word(),
            Word::Expected,
            "an incidental rerun is not scored"
        );
        screen.record(&again, &BTreeSet::from(["a".to_owned()]));
        assert_eq!(screen.entries["a|2|elapsed_ms"].word(), Word::Transient);
        assert_eq!(screen.flagged_cases(), BTreeSet::from(["a".to_owned()]));
    }

    #[test]
    fn a_known_failure_is_shown_every_time_and_never_repeated() {
        let mut status = observation("a", 1.0, 1.0);
        status.workload = None;
        status.metric = crate::fast::observe::STATUS.into();
        status.value = None;
        status.failure = Some(crate::fast::observe::Failure {
            kind: "timeout".into(),
            last_completed: Some(1024.0),
            stalled: Some(2048.0),
            detail: String::new(),
        });
        let refs = references(&[status.clone()]);
        let definitions = BTreeMap::from([("a".to_owned(), "d".to_owned())]);
        let scored = BTreeSet::from(["a".to_owned()]);
        let screen = Screen::judge(&refs, &definitions, &[("u".to_owned(), status)], &scored);
        let entry = &screen.entries["a||status"];
        assert_eq!(entry.word(), Word::Known);
        assert!(
            screen.pending_cases().is_empty(),
            "a known failure is not repeated"
        );
        assert!(
            screen.flagged_cases().is_empty(),
            "nor sent to the full check"
        );
        assert!(
            screen.replaceable("u").is_empty(),
            "nor repeated when its block is quarantined"
        );
    }

    #[test]
    fn a_crowded_unit_is_more_than_a_quarter_and_at_least_two() {
        assert!(!crowded(1, 2));
        assert!(crowded(2, 7));
        assert!(!crowded(2, 8));
        assert!(crowded(40, 93));
    }
}
