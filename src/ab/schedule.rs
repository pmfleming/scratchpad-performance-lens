//! The A/B schedule: the selected cases split into blocks of about a minute
//! of measurement per launch, each block a suite's cases in its listing
//! order (the order Criterion runs them, the same on both sides), and for
//! each block and round an order drawn from the run's seed (ABBA or BAAB)
//! whose second half mirrors the first.
use super::stats::Random;
use crate::frames::DevCase;

/// One block: cases of one suite that run together, one process per side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) index: usize,
    pub(crate) suite: String,
    pub(crate) cases: Vec<DevCase>,
}

impl Block {
    /// A launch's directory name: block, `tag` (round or pass, attempt),
    /// position and side.
    pub(crate) fn label(&self, tag: &str, position: usize, side: &str) -> String {
        format!("b{:03}-{tag}/{position}-{side}", self.index)
    }

    pub(crate) fn ids(&self) -> Vec<String> {
        self.cases.iter().map(|case| case.id.clone()).collect()
    }
}

/// Which side runs first in each half of a round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    /// Base, candidate, candidate, base.
    Abba,
    /// Candidate, base, base, candidate.
    Baab,
}

impl Order {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Abba => "ABBA",
            Self::Baab => "BAAB",
        }
    }

    /// The four launches as (half, side is base).
    pub(crate) fn launches(self) -> [(usize, bool); 4] {
        let first = self == Self::Abba;
        [(0, first), (0, !first), (1, !first), (1, first)]
    }
}

/// Splits `cases` (in listing order) into blocks whose expected seconds per
/// launch stay within `block_seconds` (one case at least), suite by suite.
pub(crate) fn blocks(
    cases: &[DevCase],
    block_seconds: f64,
    seconds: &dyn Fn(&DevCase) -> f64,
) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut used = 0.0;
    for case in cases {
        let cost = seconds(case);
        let fits = blocks
            .last()
            .is_some_and(|block| block.suite == case.suite && used + cost <= block_seconds);
        if fits {
            if let Some(block) = blocks.last_mut() {
                block.cases.push(case.clone());
            }
            used += cost;
            continue;
        }
        blocks.push(Block {
            index: blocks.len(),
            suite: case.suite.clone(),
            cases: vec![case.clone()],
        });
        used = cost;
    }
    blocks
}

/// The order of `block` in `round`, drawn from `seed` alone, so it is the
/// same whatever else the run did (a resumed or extended run draws the
/// same order for the same block and round).
pub(crate) fn order(seed: u64, block: usize, round: usize) -> Order {
    let mixed = seed ^ ((block as u64) << 32) ^ (round as u64).wrapping_mul(0x9e37_79b9);
    if Random::new(mixed).next_bool() {
        Order::Abba
    } else {
        Order::Baab
    }
}

/// A seed for a run that names none: the time and the process.
pub(crate) fn fresh_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64);
    Random::new(nanos ^ u64::from(std::process::id())).next_u64() >> 1
}

#[cfg(test)]
mod tests {
    use super::{blocks, order, Order};
    use crate::frames::DevCase;

    #[test]
    fn the_seed_reproduces_the_schedule_and_the_mirror_is_exact() {
        let draws: Vec<Order> = (0..64).map(|block| order(42, block, 0)).collect();
        assert_eq!(
            draws,
            (0..64).map(|block| order(42, block, 0)).collect::<Vec<_>>()
        );
        assert!(draws.contains(&Order::Abba) && draws.contains(&Order::Baab));
        assert_ne!(
            draws,
            (0..64).map(|block| order(43, block, 0)).collect::<Vec<_>>()
        );
        for order in [Order::Abba, Order::Baab] {
            let launches = order.launches();
            assert_eq!(launches[0].1, !launches[1].1, "a half runs both sides");
            assert_eq!(
                launches[0].1, launches[3].1,
                "the second half mirrors the first"
            );
            assert_eq!(launches[1].1, launches[2].1);
            assert_eq!([launches[0].0, launches[3].0], [0, 1]);
        }
        assert!(Order::Abba.launches()[0].1, "ABBA starts with the base");
    }

    #[test]
    fn blocks_stay_within_their_seconds_and_their_suite() {
        let cases: Vec<DevCase> = (0..7)
            .map(|n| {
                DevCase::new(
                    if n < 5 {
                        "editor_frames"
                    } else {
                        "frame_budget"
                    },
                    &format!("g/{n}"),
                )
            })
            .collect();
        let made = blocks(&cases, 20.0, &|_| 6.5);
        let sizes: Vec<usize> = made.iter().map(|block| block.cases.len()).collect();
        assert_eq!(sizes, [3, 2, 2]);
        assert_eq!(made[2].suite, "frame_budget");
        assert_eq!(made.iter().map(|b| b.index).collect::<Vec<_>>(), [0, 1, 2]);
        // A case longer than a block gets a block of its own.
        assert_eq!(blocks(&cases[..2], 1.0, &|_| 6.5).len(), 2);
    }
}
