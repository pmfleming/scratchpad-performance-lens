//! How often a screen is wrong on this machine.
//!
//! Model: one coordinate with a correct reference, independent normal
//! errors of standard deviation `s` in log space, a band of factor `k`.
//! The first observation is outside on the slower side with probability
//! `p = 1 - Φ((ln k - ln r) / s)` for a true ratio `r`; the vote then calls
//! it `changed` slower with probability `p²(2 - p)` (the second agrees, or
//! the second does not and the third does). An unchanged case (`r = 1`) can
//! go either way: twice those. The spread comes from the first launch pairs
//! of A-against-A runs in the store (same executable both sides); without
//! any, from stage L4's 25 recorded pairs on this laptop (0.0771).
use crate::artifacts::fast_screen::ErrorRates;
use crate::store::{as_number, as_text, Store};
use std::collections::BTreeMap;
use turso::Value as Sql;

/// The log spread of stage L4's first A-against-A pairs on this laptop.
pub(crate) const RECORDED_SPREAD: f64 = 0.0771;

/// The real changes the rates are given for.
pub(crate) const SHIFTS: [f64; 3] = [1.05, 1.10, 1.20];

/// The standard normal distribution function.
pub(crate) fn phi(x: f64) -> f64 {
    0.5 * erfc(-x / std::f64::consts::SQRT_2)
}

/// The complementary error function (Numerical Recipes' `erfcc`, relative
/// error under 1.2e-7).
fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let poly = -z * z - 1.265_512_23
        + t * (1.000_023_68
            + t * (0.374_091_96
                + t * (0.096_784_18
                    + t * (-0.186_288_06
                        + t * (0.278_868_07
                            + t * (-1.135_203_98
                                + t * (1.488_515_87 + t * (-0.822_152_23 + t * 0.170_872_77))))))));
    let value = t * poly.exp();
    if x >= 0.0 {
        value
    } else {
        2.0 - value
    }
}

/// The probability the vote calls a coordinate with true ratio `ratio`
/// `changed` slower, with band factor `factor` and log spread `spread`.
pub(crate) fn caught(ratio: f64, factor: f64, spread: f64) -> f64 {
    let p = phi((ratio.ln() - factor.ln()) / spread);
    p * p * (2.0 - p)
}

/// The rates for `factor` and `spread`, saying where the spread came from.
pub(crate) fn rates(factor: f64, spread: f64, source: &str) -> ErrorRates {
    let p = phi(-factor.ln() / spread);
    ErrorRates {
        source: source.to_owned(),
        spread,
        factor,
        unchanged_repeated: 2.0 * p,
        unchanged_persists: 2.0 * p * p * (2.0 - p),
        caught: SHIFTS
            .iter()
            .map(|shift| {
                (
                    format!("+{:.0}%", (shift - 1.0) * 100.0),
                    caught(*shift, factor, spread),
                )
            })
            .collect(),
    }
}

/// Each case's first A-against-A launch-pair log ratios on `machine`: the
/// first half of round 0 of every A/B run whose sides used one executable
/// for the case's suite (never a fast run's pairs).
pub(crate) fn aa_first_pairs(store: &Store, machine: &str) -> BTreeMap<String, Vec<f64>> {
    let not_fast = if store.has_table("fast_run") {
        "AND NOT EXISTS (SELECT 1 FROM fast_run x WHERE x.run_id = l.run_id)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT l.run_id, l.side, r.case_id, r.median_ns, f.sides, l.suite FROM frame_launch l \
         JOIN frame_result r ON r.run_id = l.run_id AND r.launch = l.ordinal \
         JOIN frame_run f ON f.run_id = l.run_id JOIN run x ON x.run_id = l.run_id \
         WHERE f.purpose = 'ab' AND f.machine_identity = ?1 AND l.round = 0 AND l.attempt = 0 \
         AND l.half = 0 AND l.carried_from IS NULL AND x.status <> 'running' {not_fast}"
    );
    let rows = store
        .rows(&sql, vec![Sql::Text(machine.into())])
        .unwrap_or_default();
    let mut sides: BTreeMap<(String, String), [Option<f64>; 2]> = BTreeMap::new();
    for row in &rows {
        let (Some(run), Some(side), Some(case), Some(value), Some(record), Some(suite)) = (
            as_text(&row[0]),
            as_text(&row[1]),
            as_text(&row[2]),
            as_number(&row[3]),
            as_text(&row[4]),
            as_text(&row[5]),
        ) else {
            continue;
        };
        if crate::ab::history::same_executable(&record, &suite) {
            sides.entry((run, case)).or_default()[usize::from(side == "candidate")] = Some(value);
        }
    }
    let mut logs: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for ((_, case), [base, candidate]) in sides {
        let log = base.zip(candidate).map(|(b, c)| (c / b).ln());
        if let Some(log) = log.filter(|log| log.is_finite()) {
            logs.entry(case).or_default().push(log);
        }
    }
    logs
}

/// The standard deviation of every first A-against-A launch pair's log
/// ratio on `machine`, and how many pairs.
pub(crate) fn aa_spread(store: &Store, machine: &str) -> Option<(f64, usize)> {
    let logs: Vec<f64> = aa_first_pairs(store, machine)
        .into_values()
        .flatten()
        .collect();
    (logs.len() >= 2).then(|| (standard_deviation(&logs), logs.len()))
}

fn standard_deviation(values: &[f64]) -> f64 {
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let squares: f64 = values.iter().map(|v| (v - mean).powi(2)).sum();
    (squares / (values.len() - 1) as f64).sqrt()
}

/// The rates for `factor` from the store's A-against-A data on `machine`,
/// or from the recorded spread when there is none.
pub(crate) fn for_machine(store: Option<&Store>, machine: &str, factor: f64) -> ErrorRates {
    match store.and_then(|store| aa_spread(store, machine)) {
        Some((spread, pairs)) => rates(
            factor,
            spread,
            &format!("{pairs} first A-against-A launch pairs in the store on this machine"),
        ),
        None => rates(
            factor,
            RECORDED_SPREAD,
            "no A-against-A pairs in the store on this machine: stage L4's 25 recorded pairs on this laptop",
        ),
    }
}

/// The rates as one line of text.
pub(crate) fn line(rates: &ErrorRates) -> String {
    let caught: Vec<String> = rates
        .caught
        .iter()
        .map(|(shift, p)| format!("{shift} {:.0}%", p * 100.0))
        .collect();
    format!(
        "band {:.2}x, spread {:.3}: an unchanged case is repeated {:.1}% of the time and still called changed {:.2}%; a real slowdown is caught {} ({})",
        rates.factor,
        rates.spread,
        rates.unchanged_repeated * 100.0,
        rates.unchanged_persists * 100.0,
        caught.join(", "),
        rates.source
    )
}

#[cfg(test)]
mod tests {
    use super::{caught, phi, rates};

    #[test]
    fn the_model_reproduces_the_recorded_first_numbers() {
        assert!((phi(0.0) - 0.5).abs() < 1e-7);
        assert!((phi(1.959_964) - 0.975).abs() < 1e-6);
        // At 1.15 and the recorded spread 0.0771: 7.0% repeated, 0.48%
        // persisting; +5%, +10%, +20% caught 2.7%, 13.7%, 65.0%.
        let r = rates(1.15, 0.0771, "recorded");
        assert!((r.unchanged_repeated - 0.070).abs() < 0.001, "{r:?}");
        assert!((r.unchanged_persists - 0.0048).abs() < 0.0002, "{r:?}");
        assert!((caught(1.05, 1.15, 0.0771) - 0.027).abs() < 0.002);
        assert!((caught(1.10, 1.15, 0.0771) - 0.137).abs() < 0.003);
        assert!((caught(1.20, 1.15, 0.0771) - 0.650).abs() < 0.005);
    }
}
