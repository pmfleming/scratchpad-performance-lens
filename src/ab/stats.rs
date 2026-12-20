//! The comparison of one case between two builds.
//!
//! Each launch gives the case's statistic, the median over its samples of
//! the time per iteration, the same on both sides. A half round is a launch
//! pair (a base and a candidate process run one after the other) and gives
//! one log ratio `ln(candidate / base)`; an ABBA round the mean of its two
//! halves, which cancels a drift linear in launch order exactly (the two
//! halves run in mirror order); rounds combine by the mean of their log
//! ratios. The two orders are reported apart (base first, candidate first):
//! drift shows there, not in the combined ratio. Percentages are never
//! negated: the ratio candidate/base is the one number.
//!
//! The interval is paired over launch pairs, as the generic lens pairs
//! launches, because the variation that matters is from one process to the
//! next: on the editor frame suites one executable's launch medians differ
//! by up to 30% between processes while a launch's own samples agree within
//! a percent, so an interval from within-launch samples decides falsely. A
//! case has two to six pairs, too few for the generic lens's percentile
//! bootstrap (it needs six), so the interval is Student's t over the pairs'
//! log ratios. When the machine has A-against-A history for the case (same
//! method, same machine identity), that history's pair variance is pooled
//! with the run's, so a case whose noise is known can be decided after one
//! round; otherwise one round leaves one degree of freedom and only a
//! large, consistent difference is decided.
use crate::frames::results::median;

/// How a comparison is computed, as the store records it (an A/B run's
/// `frame_run.statistic`): history pools only runs computed the same way.
pub(crate) const METHOD: &str = "median_of_sample_means_ns; paired_t_over_launch_pairs_v1";

/// The method as the output names it.
pub(crate) const INTERVAL_METHOD: &str = "95% Student t interval of the mean log ratio over launch pairs (each half round's base and candidate launch), with the pair variance of this machine's A-against-A history pooled in when there is one";

/// Two-sided 95% quantiles of Student's t for 1 to 30 degrees of freedom.
const T_975: [f64; 30] = [
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160,
    2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056,
    2.052, 2.048, 2.045, 2.042,
];

fn t975(degrees: usize) -> f64 {
    T_975
        .get(degrees.saturating_sub(1))
        .copied()
        .unwrap_or(1.96)
}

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

/// What earlier A-against-A runs on this machine say about a case's
/// launch-pair noise: the sum of squared deviations of their pair log
/// ratios and its degrees of freedom.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Prior {
    pub(crate) squares: f64,
    pub(crate) degrees: usize,
}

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

/// The pair log ratios of `rounds`: two per round.
pub(crate) fn pairs(rounds: &[Round]) -> Vec<f64> {
    rounds.iter().flatten().map(Half::log_ratio).collect()
}

/// The sum of squared deviations of `values` from their mean.
pub(crate) fn squares(values: &[f64]) -> f64 {
    let center = mean(values.iter().copied());
    values.iter().map(|value| (value - center).powi(2)).sum()
}

/// Compares one case over `rounds`, pooling `prior`; `None` without a
/// round or with a sample that is not a positive finite time.
pub(crate) fn compare(rounds: &[Round], prior: Option<Prior>) -> Option<Comparison> {
    let usable = !rounds.is_empty()
        && rounds.iter().flatten().all(|half| {
            [&half.base, &half.candidate]
                .iter()
                .all(|side| !side.is_empty() && side.iter().all(|t| t.is_finite() && *t > 0.0))
        });
    if !usable {
        return None;
    }
    let pairs = pairs(rounds);
    // The mean over pairs is the mean of the rounds' means: each round has two.
    let point = mean(pairs.iter().copied());
    let prior = prior.unwrap_or_default();
    let degrees = pairs.len() - 1 + prior.degrees;
    let variance = (squares(&pairs) + prior.squares) / degrees as f64;
    let half_width = t975(degrees) * (variance / pairs.len() as f64).sqrt();
    Some(Comparison {
        rounds: rounds.len(),
        ratio: point.exp(),
        lower: (point - half_width).exp(),
        upper: (point + half_width).exp(),
        base_first_ratio: order_ratio(rounds, true),
        candidate_first_ratio: order_ratio(rounds, false),
    })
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
}

#[cfg(test)]
mod tests {
    use super::{compare, pairs, squares, verdict, Half, Prior, Random, Round, Verdict};

    fn unit(random: &mut Random) -> f64 {
        (random.next_u64() % 2001) as f64 / 1000.0 - 1.0
    }

    /// Ten samples around `center` with a spread of about ±1%.
    fn samples(center: f64, random: &mut Random) -> Vec<f64> {
        (0..10)
            .map(|_| center * (1.0 + 0.01 * unit(random)))
            .collect()
    }

    /// An ABBA round: positions 0..4 drift by `drift` each, and each launch
    /// as a whole is off by up to ±`process` (a process's own level).
    fn round(candidate: f64, (drift, process): (f64, f64), random: &mut Random) -> Round {
        let mut at = |position: f64, center: f64| {
            let level = 1.0 + process * unit(random);
            samples(center * level * (1.0 + drift * position), random)
        };
        let first = Half {
            base_first: true,
            base: at(0.0, 100.0),
            candidate: at(1.0, candidate),
        };
        let second = Half {
            base_first: false,
            candidate: at(2.0, candidate),
            base: at(3.0, 100.0),
        };
        [first, second]
    }

    fn rounds(n: usize, candidate: f64, noise: (f64, f64), random: &mut Random) -> Vec<Round> {
        (0..n).map(|_| round(candidate, noise, random)).collect()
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
            let result = compare(&rounds(3, candidate, (0.0, 0.002), &mut random), None).unwrap();
            assert!(
                (result.ratio - candidate / 100.0).abs() < 0.01,
                "{result:?}"
            );
            assert_eq!(
                verdict(result.lower, result.upper, 0.02),
                expected,
                "{result:?}"
            );
        }
    }

    #[test]
    fn variation_between_processes_widens_the_interval_and_history_narrows_it() {
        let mut random = Random::new(3);
        // Processes 15% apart: rounds decide nothing, whatever the samples say.
        let noisy = compare(&rounds(3, 100.0, (0.0, 0.15), &mut random), None).unwrap();
        assert_eq!(
            verdict(noisy.lower, noisy.upper, 0.02),
            Verdict::Undecided,
            "{noisy:?}"
        );
        // A quiet case after one round: one degree of freedom is not enough
        // alone, but the machine's A-against-A history is.
        let quiet = rounds(1, 100.0, (0.0, 0.002), &mut random);
        let alone = compare(&quiet, None).unwrap();
        let history = rounds(3, 100.0, (0.0, 0.002), &mut random);
        let prior = Prior {
            squares: squares(&pairs(&history)),
            degrees: 5,
        };
        let pooled = compare(&quiet, Some(prior)).unwrap();
        assert!(
            pooled.upper - pooled.lower < (alone.upper - alone.lower) / 3.0,
            "{alone:?} {pooled:?}"
        );
        assert_eq!(
            verdict(pooled.lower, pooled.upper, 0.02),
            Verdict::Same,
            "{pooled:?}"
        );
    }

    #[test]
    fn linear_drift_cancels_in_abba_and_shows_in_the_two_orders() {
        let mut random = Random::new(11);
        let result = compare(&rounds(1, 100.0, (0.05, 0.0), &mut random), None).unwrap();
        assert!((result.ratio - 1.0).abs() < 0.01, "{result:?}");
        // Base first: the candidate ran later, so it looks slower; the
        // mirror half shows the opposite.
        assert!(result.base_first_ratio > 1.03, "{result:?}");
        assert!(result.candidate_first_ratio < 0.97, "{result:?}");
    }

    #[test]
    fn unusable_samples_give_no_comparison() {
        let mut random = Random::new(5);
        let good = rounds(1, 101.0, (0.0, 0.0), &mut random);
        assert!(compare(&[], None).is_none());
        let mut broken = good.clone();
        broken[0][0].base[0] = 0.0;
        assert!(compare(&broken, None).is_none());
        assert!(compare(&good, None).is_some());
    }
}
