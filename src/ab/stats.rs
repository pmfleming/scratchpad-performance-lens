//! The comparison of one case between two builds.
//!
//! Each launch gives the case's statistic, the median over its samples of
//! the time per iteration, the same on both sides. A half round gives one
//! log ratio `ln(candidate / base)`; an ABBA round the mean of its two
//! halves, which cancels a drift linear in launch order exactly (the two
//! halves run in mirror order); rounds combine by the mean of their log
//! ratios. The two orders are reported apart (base first, candidate first):
//! drift shows there, not in the combined ratio. Percentages are never
//! negated: the ratio candidate/base is the one number.
//!
//! The interval pairs as the generic lens does (a paired percentile
//! bootstrap with a fixed seed), but resamples at two levels because a case
//! has one to a few rounds, not the six launch pairs the generic lens needs:
//! rounds with replacement (when there are two or more), and within each
//! launch its samples with replacement. It is a 95% interval of the
//! combined log ratio for these launches; variation from one process to the
//! next that the samples do not show enters through the threshold (the
//! case's recorded A-against-A spread), not the interval.
use crate::frames::results::median;

/// The method as the output and the store name it.
pub(crate) const INTERVAL_METHOD: &str = "two_level_percentile_bootstrap_rounds_then_samples_2000_resamples; nominal 95%; below nominal for one or two rounds";

const RESAMPLES: usize = 2000;

/// One half round: each side's per-iteration sample times.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Half {
    pub(crate) base_first: bool,
    pub(crate) base: Vec<f64>,
    pub(crate) candidate: Vec<f64>,
}

impl Half {
    fn log_ratio(&self) -> f64 {
        (median(&self.candidate) / median(&self.base)).ln()
    }
}

/// One ABBA round: two halves in mirror order.
pub(crate) type Round = [Half; 2];

/// One case's comparison.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Comparison {
    pub(crate) rounds: usize,
    /// candidate / base.
    pub(crate) ratio: f64,
    pub(crate) lower: f64,
    pub(crate) upper: f64,
    /// The ratio over the halves where the base ran first, and where the
    /// candidate ran first.
    pub(crate) base_first_ratio: f64,
    pub(crate) candidate_first_ratio: f64,
}

/// What the rule decided for a case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    Same,
    Slower,
    Faster,
    Undecided,
}

impl Verdict {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Slower => "slower",
            Self::Faster => "faster",
            Self::Undecided => "undecided",
        }
    }
}

/// The verdict for an interval `[lower, upper]` of candidate/base against
/// a threshold `t` (a fraction): `same` inside ±t, `slower` or `faster`
/// wholly outside, `undecided` otherwise. It never reads the point estimate.
pub(crate) fn verdict(lower: f64, upper: f64, t: f64) -> Verdict {
    let (low, high) = (lower.ln(), upper.ln());
    let (down, up) = ((1.0 - t).ln(), (1.0 + t).ln());
    if low >= down && high <= up {
        Verdict::Same
    } else if low > up {
        Verdict::Slower
    } else if high < down {
        Verdict::Faster
    } else {
        Verdict::Undecided
    }
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0usize), |(sum, count), value| {
        (sum + value, count + 1)
    });
    sum / count as f64
}

fn round_log_ratio(round: &Round) -> f64 {
    (round[0].log_ratio() + round[1].log_ratio()) / 2.0
}

fn order_ratio(rounds: &[Round], base_first: bool) -> f64 {
    mean(
        rounds
            .iter()
            .flatten()
            .filter(|half| half.base_first == base_first)
            .map(Half::log_ratio),
    )
    .exp()
}

/// Compares one case over `rounds`; `None` without a round or with a
/// sample that is not a positive finite time.
pub(crate) fn compare(rounds: &[Round], seed: u64) -> Option<Comparison> {
    let usable = !rounds.is_empty()
        && rounds.iter().flatten().all(|half| {
            [&half.base, &half.candidate]
                .iter()
                .all(|side| !side.is_empty() && side.iter().all(|t| t.is_finite() && *t > 0.0))
        });
    if !usable {
        return None;
    }
    let point = mean(rounds.iter().map(round_log_ratio));
    let (lower, upper) = interval(rounds, seed);
    Some(Comparison {
        rounds: rounds.len(),
        ratio: point.exp(),
        lower: lower.exp(),
        upper: upper.exp(),
        base_first_ratio: order_ratio(rounds, true),
        candidate_first_ratio: order_ratio(rounds, false),
    })
}

/// The 2.5% and 97.5% quantiles of the resampled combined log ratio.
fn interval(rounds: &[Round], seed: u64) -> (f64, f64) {
    let mut random = Random::new(seed);
    let mut estimates: Vec<f64> = (0..RESAMPLES)
        .map(|_| resampled(rounds, &mut random))
        .collect();
    estimates.sort_by(f64::total_cmp);
    let n = estimates.len();
    (estimates[n * 25 / 1000], estimates[n * 975 / 1000 - 1])
}

fn resampled(rounds: &[Round], random: &mut Random) -> f64 {
    let picks: Vec<&Round> = if rounds.len() < 2 {
        rounds.iter().collect()
    } else {
        (0..rounds.len())
            .map(|_| &rounds[random.below(rounds.len())])
            .collect()
    };
    let count = picks.len() as f64;
    picks
        .into_iter()
        .map(|round| {
            let halves = round.iter().map(|half| {
                let base = median(&resample(&half.base, random));
                let candidate = median(&resample(&half.candidate, random));
                (candidate / base).ln()
            });
            mean(halves)
        })
        .sum::<f64>()
        / count
}

fn resample(values: &[f64], random: &mut Random) -> Vec<f64> {
    (0..values.len())
        .map(|_| values[random.below(values.len())])
        .collect()
}

/// xorshift64 with a splitmix64-mixed seed, as the generic lens draws its
/// launch orders, so small or similar seeds do not start correlated.
pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        Self(if z == 0 { 0x9e37_79b9_7f4a_7c15 } else { z })
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uses the high bit; xorshift's low bits are its weakest.
    pub(crate) fn next_bool(&mut self) -> bool {
        self.next_u64() >> 63 == 1
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

/// A seed for one case's interval, from the run's seed and the case, so an
/// interval is reproducible and independent of other cases.
pub(crate) fn case_seed(run_seed: u64, case: &str) -> u64 {
    let digest = crate::store::sha256_hex(format!("{run_seed}/{case}").as_bytes());
    u64::from_str_radix(&digest[..16], 16).unwrap_or(run_seed)
}

#[cfg(test)]
mod tests {
    use super::{compare, verdict, Half, Random, Round, Verdict};

    /// Ten samples around `center` with a spread of about ±`spread`.
    fn samples(center: f64, spread: f64, random: &mut Random) -> Vec<f64> {
        (0..10)
            .map(|_| center * (1.0 + spread * ((random.next_u64() % 2001) as f64 / 1000.0 - 1.0)))
            .collect()
    }

    fn round(base: f64, candidate: f64, drift: f64, random: &mut Random) -> Round {
        // ABBA: positions 0..4 drift by `drift` each.
        let at = |position: f64, center: f64, random: &mut Random| {
            samples(center * (1.0 + drift * position), 0.01, random)
        };
        [
            Half {
                base_first: true,
                base: at(0.0, base, random),
                candidate: at(1.0, candidate, random),
            },
            Half {
                base_first: false,
                candidate: at(2.0, candidate, random),
                base: at(3.0, base, random),
            },
        ]
    }

    #[test]
    fn the_rule_reads_only_the_interval() {
        assert_eq!(verdict(0.995, 1.004, 0.01), Verdict::Same);
        assert_eq!(verdict(1.02, 1.05, 0.01), Verdict::Slower);
        assert_eq!(verdict(0.90, 0.97, 0.01), Verdict::Faster);
        assert_eq!(verdict(0.995, 1.03, 0.01), Verdict::Undecided);
        // A point estimate far outside cannot decide a wide interval.
        assert_eq!(verdict(0.5, 2.0, 0.01), Verdict::Undecided);
    }

    #[test]
    fn a_known_slowdown_is_measured_near_its_size_and_a_against_a_is_one() {
        let mut random = Random::new(7);
        for (candidate, expected) in [(100.0, Verdict::Same), (110.0, Verdict::Slower)] {
            let rounds: Vec<Round> = (0..2)
                .map(|_| round(100.0, candidate, 0.0, &mut random))
                .collect();
            let result = compare(&rounds, 1).unwrap();
            assert!(
                (result.ratio - candidate / 100.0).abs() < 0.01,
                "{result:?}"
            );
            assert_eq!(verdict(result.lower, result.upper, 0.02), expected);
        }
    }

    #[test]
    fn linear_drift_cancels_in_abba_and_shows_in_the_two_orders() {
        let mut random = Random::new(11);
        let drifted = [round(100.0, 100.0, 0.05, &mut random)];
        let result = compare(&drifted, 3).unwrap();
        assert!((result.ratio - 1.0).abs() < 0.01, "{result:?}");
        // Base first: the candidate ran later, so it looks slower; the
        // mirror half shows the opposite.
        assert!(result.base_first_ratio > 1.03, "{result:?}");
        assert!(result.candidate_first_ratio < 0.97, "{result:?}");
    }

    #[test]
    fn the_interval_is_reproducible_and_refuses_unusable_samples() {
        let mut random = Random::new(5);
        let rounds = [round(50.0, 51.0, 0.0, &mut random)];
        assert_eq!(compare(&rounds, 9), compare(&rounds, 9));
        assert!(compare(&[], 9).is_none());
        let mut broken = rounds.clone();
        broken[0][0].base[0] = 0.0;
        assert!(compare(&broken, 9).is_none());
    }
}
