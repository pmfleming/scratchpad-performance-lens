//! The vote that decides an unexpected first observation: the same
//! coordinate on the same side twice is `changed`; a second observation
//! that does not agree asks for a third, which decides two of three. Never
//! more than three observations; the vote reads only the marks, never an
//! interval computed after looking.

/// What one observation shows on the basis its first observation was
/// unexpected on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Mark {
    /// Inside the band, the reference's budget category, present.
    Inside,
    Slower,
    Faster,
    /// A budget category other than the reference's (the category).
    Category(String),
    /// A workload or result the reference had is missing.
    Missing,
}

impl Mark {
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Inside => "inside".into(),
            Self::Slower => "slower".into(),
            Self::Faster => "faster".into(),
            Self::Category(category) => format!("budget {category}"),
            Self::Missing => "missing".into(),
        }
    }
}

impl From<super::band::Side> for Mark {
    fn from(side: super::band::Side) -> Self {
        match side {
            super::band::Side::Inside => Self::Inside,
            super::band::Side::Slower => Self::Slower,
            super::band::Side::Faster => Self::Faster,
        }
    }
}

/// The vote's outcome so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Vote {
    /// Another observation is needed.
    Again,
    /// The first observation was inside: nothing to repeat.
    Expected,
    /// Two observations agree on the first's side.
    Changed,
    /// The first was outside, the two after it inside.
    Transient,
    /// Three observations that do not settle it (an opposite side among them).
    Unresolved,
}

/// Most observations a coordinate gets.
pub(crate) const CAP: usize = 3;

/// The vote over `marks`, in the order they were taken.
pub(crate) fn decide(marks: &[Mark]) -> Vote {
    let Some(first) = marks.first() else {
        return Vote::Again;
    };
    if *first == Mark::Inside {
        return Vote::Expected;
    }
    if marks[1..].iter().take(CAP - 1).any(|mark| mark == first) {
        return Vote::Changed;
    }
    if marks.len() < CAP {
        return Vote::Again;
    }
    if marks[1..CAP].iter().all(|mark| *mark == Mark::Inside) {
        Vote::Transient
    } else {
        Vote::Unresolved
    }
}

#[cfg(test)]
mod tests {
    use super::{decide, Mark, Vote};

    #[test]
    fn every_sequence_of_up_to_three_marks_is_decided_by_the_rule() {
        use Mark::{Faster, Inside, Missing, Slower};
        let budget = || Mark::Category("fail".into());
        let cases: Vec<(Vec<Mark>, Vote)> = vec![
            (vec![], Vote::Again),
            (vec![Inside], Vote::Expected),
            (vec![Slower], Vote::Again),
            (vec![Slower, Slower], Vote::Changed),
            (vec![Faster, Faster], Vote::Changed),
            (vec![Slower, Inside], Vote::Again),
            (vec![Slower, Faster], Vote::Again),
            (vec![Slower, Inside, Slower], Vote::Changed),
            (vec![Slower, Faster, Slower], Vote::Changed),
            (vec![Slower, Inside, Inside], Vote::Transient),
            (vec![Slower, Inside, Faster], Vote::Unresolved),
            (vec![Slower, Faster, Inside], Vote::Unresolved),
            (vec![Slower, Faster, Faster], Vote::Unresolved),
            (vec![budget(), budget()], Vote::Changed),
            (vec![budget(), Inside, Inside], Vote::Transient),
            (
                vec![budget(), Mark::Category("uncertain".into()), Inside],
                Vote::Unresolved,
            ),
            (vec![Missing, Missing], Vote::Changed),
        ];
        for (marks, vote) in cases {
            assert_eq!(decide(&marks), vote, "{marks:?}");
        }
        // Every one of the 27 three-mark sequences that starts outside ends
        // in a decision, and none needs a fourth.
        let sides = [Inside, Slower, Faster];
        for a in &sides[1..] {
            for b in &sides {
                for c in &sides {
                    let vote = decide(&[a.clone(), b.clone(), c.clone()]);
                    assert_ne!(vote, Vote::Again);
                    assert_ne!(vote, Vote::Expected);
                }
            }
        }
    }
}
