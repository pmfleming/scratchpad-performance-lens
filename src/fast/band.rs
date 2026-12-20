//! The band a fast observation is judged against: in log space around a
//! frozen reference, inclusive. Its half-width is a floor per kind of
//! measurement until the reference has at least eight clean observations of
//! one build under the same protocol; then the larger of the floor and 2.5
//! robust standard deviations of their logs. A band wider than 1.5 marks
//! the case unstable (it is still used, at most 1.5 wide).

/// Floor for Criterion cases, development frame cases and A/B pairs.
pub(crate) const CRITERION_FLOOR: f64 = 1.15;
/// Floor for probe scenarios (capacity, resources, workflows, frame probes).
pub(crate) const PROBE_FLOOR: f64 = 1.20;
/// Above this a case's own spread makes it unstable.
pub(crate) const UNSTABLE: f64 = 1.5;
/// Clean observations of one build a reference needs before its own spread
/// sets the width.
pub(crate) const MIN_SPREAD: usize = 8;
/// Robust standard deviations either side.
pub(crate) const SPREAD_SIGMAS: f64 = 2.5;
/// MAD to standard deviation for normal data.
const MAD_TO_SD: f64 = 1.4826;

/// Where an observation lies against a band.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Side {
    Inside,
    Slower,
    Faster,
}

/// A reference value and its half-width in log space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Band {
    pub(crate) centre: f64,
    /// `ln` of the factor either side.
    pub(crate) half_width: f64,
    /// The case's own spread asked for more than [`UNSTABLE`].
    pub(crate) unstable: bool,
}

impl Band {
    /// The band around `centre` with `floor` (a factor, e.g. 1.15), widened
    /// by the spread of `logs` (natural logs of clean observations of one
    /// build) when there are at least [`MIN_SPREAD`].
    pub(crate) fn new(centre: f64, floor: f64, logs: &[f64]) -> Self {
        let floor = floor.ln();
        let own = (logs.len() >= MIN_SPREAD).then(|| SPREAD_SIGMAS * robust_sd(logs));
        let wanted = own.map_or(floor, |own| own.max(floor));
        Self {
            centre,
            half_width: wanted.min(UNSTABLE.ln()),
            unstable: wanted > UNSTABLE.ln(),
        }
    }

    /// A band with a given half-width (as stored with a pin).
    pub(crate) fn frozen(centre: f64, half_width: f64, unstable: bool) -> Self {
        Self {
            centre,
            half_width,
            unstable,
        }
    }

    pub(crate) fn lower(&self) -> f64 {
        self.centre * (-self.half_width).exp()
    }

    pub(crate) fn upper(&self) -> f64 {
        self.centre * self.half_width.exp()
    }

    /// Where `value` lies; the bounds count as inside. A value that is not
    /// positive has no place in log space and is reported faster than any
    /// positive reference (it is missing work or a broken measurement).
    pub(crate) fn side(&self, value: f64) -> Side {
        let positive = value > 0.0 && self.centre > 0.0;
        if !positive {
            return if value == self.centre {
                Side::Inside
            } else {
                Side::Faster
            };
        }
        let distance = (value / self.centre).ln();
        if distance > self.half_width + 1e-12 {
            Side::Slower
        } else if distance < -self.half_width - 1e-12 {
            Side::Faster
        } else {
            Side::Inside
        }
    }
}

/// The floors of a screen's bands: the defaults, the project's manifest
/// (`fast_band_floors`: `{"criterion": 1.15, "probe": 1.20}`), then the
/// command line (`--band-floor KIND=FACTOR`), each a factor above 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Floors {
    /// Criterion cases, development frame cases and A/B pairs.
    pub(crate) criterion: f64,
    /// Probe scenarios: capacity, resources, workflows, frame probes.
    pub(crate) probe: f64,
}

impl Default for Floors {
    fn default() -> Self {
        Self {
            criterion: CRITERION_FLOOR,
            probe: PROBE_FLOOR,
        }
    }
}

impl Floors {
    /// The defaults overridden by the manifest's `fast_band_floors` and
    /// then by `flags` (`KIND=FACTOR`).
    pub(crate) fn read(manifest: &serde_json::Value, flags: &[String]) -> anyhow::Result<Self> {
        let mut floors = Self::default();
        if let Some(declared) = manifest["fast_band_floors"].as_object() {
            for (kind, factor) in declared {
                let factor = factor.as_f64().unwrap_or(f64::NAN);
                floors.set(kind, factor, "fast_band_floors")?;
            }
        }
        for flag in flags {
            let (kind, factor) = flag.split_once('=').unwrap_or((flag, ""));
            floors.set(kind, factor.parse().unwrap_or(f64::NAN), "--band-floor")?;
        }
        Ok(floors)
    }

    fn set(&mut self, kind: &str, factor: f64, owner: &str) -> anyhow::Result<()> {
        if !(factor > 1.0 && factor.is_finite()) {
            return Err(crate::selection::usage(format!(
                "{owner}: {kind} must be a factor above 1"
            )));
        }
        match kind {
            "criterion" => self.criterion = factor,
            "probe" => self.probe = factor,
            other => {
                return Err(crate::selection::usage(format!(
                    "{owner}: unknown kind {other} (criterion or probe)"
                )))
            }
        }
        Ok(())
    }

    /// As the store and the artifacts record them.
    pub(crate) fn record(&self) -> std::collections::BTreeMap<String, f64> {
        [("criterion", self.criterion), ("probe", self.probe)]
            .into_iter()
            .map(|(kind, factor)| (kind.to_owned(), factor))
            .collect()
    }
}

/// 1.4826 times the median absolute deviation of `values`.
pub(crate) fn robust_sd(values: &[f64]) -> f64 {
    let centre = median(values);
    let deviations: Vec<f64> = values.iter().map(|v| (v - centre).abs()).collect();
    MAD_TO_SD * median(&deviations)
}

/// The median (the mean of the middle two for an even count); NaN when empty.
pub(crate) fn median(values: &[f64]) -> f64 {
    crate::frames::results::median(values)
}

#[cfg(test)]
mod tests {
    use super::{Band, Side, CRITERION_FLOOR, PROBE_FLOOR};

    #[test]
    fn the_band_is_inclusive_in_log_space_and_both_ways() {
        let band = Band::new(100.0, CRITERION_FLOOR, &[]);
        assert!((band.upper() - 115.0).abs() < 1e-9);
        assert!((band.lower() - 100.0 / 1.15).abs() < 1e-9);
        assert_eq!(band.side(115.0), Side::Inside);
        assert_eq!(band.side(100.0 / 1.15), Side::Inside);
        assert_eq!(band.side(115.1), Side::Slower);
        assert_eq!(band.side(86.0), Side::Faster);
        assert_eq!(band.side(0.0), Side::Faster);
        assert_eq!(Band::new(0.0, PROBE_FLOOR, &[]).side(0.0), Side::Inside);
        assert!((Band::new(1.0, PROBE_FLOOR, &[]).half_width.exp() - 1.2).abs() < 1e-12);
    }

    #[test]
    fn eight_observations_widen_the_band_and_a_wide_one_is_unstable() {
        // Seven are not enough, however spread.
        let wide: Vec<f64> = [-0.3, 0.3, -0.2, 0.2, -0.1, 0.1, 0.0].to_vec();
        assert_eq!(Band::new(1.0, 1.15, &wide).half_width, 1.15_f64.ln());
        let mut eight = wide.clone();
        eight.push(0.25);
        let band = Band::new(1.0, 1.15, &eight);
        assert!(band.half_width > 1.15_f64.ln());
        // A tight spread keeps the floor.
        let tight = [0.001; 9];
        assert_eq!(Band::new(1.0, 1.15, &tight).half_width, 1.15_f64.ln());
        // Far too wide: unstable, held at 1.5.
        let huge: Vec<f64> = (0..10)
            .map(|i| if i % 2 == 0 { -1.0 } else { 1.0 })
            .collect();
        let band = Band::new(1.0, 1.15, &huge);
        assert!(band.unstable);
        assert!((band.half_width.exp() - 1.5).abs() < 1e-9);
    }
}
