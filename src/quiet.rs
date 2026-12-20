//! Whether the machine is quiet enough to time on, from what
//! `environment::conditions` reads: load, CPU and I/O pressure, the power
//! source and temperatures, plus the governors from the machine identity.
//!
//! Every measuring command (`measure`, `measure frames`, `ab`, and their
//! fast screens) waits, before each timed launch or block and with the
//! machine lock released, until the machine is quiet (up to a stated limit,
//! saying why once a minute; then exit status 3). After the lens's own
//! builds, after a busy reading and after waiting for the lock, it cools
//! down: the machine must read quiet twice, ten seconds apart. The limits
//! are fixed and recorded.
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// CPU pressure (`some avg10`, % of time a task waited for a CPU) above
/// which another job competes for the processors.
pub(crate) const CPU_PRESSURE_LIMIT: f64 = 5.0;
/// One-minute load per logical CPU above which the machine is busy (a
/// build keeps it near one per CPU; the comparison itself adds one).
pub(crate) const LOAD_PER_CPU_LIMIT: f64 = 0.5;
/// Any thermal zone above this many degrees Celsius.
pub(crate) const TEMPERATURE_LIMIT_C: f64 = 90.0;

/// The limits as recorded.
pub(crate) fn limits(io_limit: Option<f64>) -> Value {
    json!({"cpu_pressure_avg10": CPU_PRESSURE_LIMIT, "io_pressure_avg10": io_limit,
        "load1_per_cpu": LOAD_PER_CPU_LIMIT, "temperature_c": TEMPERATURE_LIMIT_C,
        "power": "external power when the machine has a battery"})
}

/// One reading of the machine: what it read and why it is not quiet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reading {
    pub(crate) conditions: Value,
    pub(crate) reasons: Vec<String>,
    /// The limits it was judged against.
    pub(crate) limits: Value,
}

impl Reading {
    pub(crate) fn quiet(&self) -> bool {
        self.reasons.is_empty()
    }
}

/// `some avg10` of a pressure file's text.
fn avg10(text: &str) -> Option<f64> {
    text.lines()
        .find(|line| line.starts_with("some"))?
        .split_whitespace()
        .find_map(|field| field.strip_prefix("avg10="))?
        .parse()
        .ok()
}

/// Why `conditions` (as `environment::conditions` reads them) are not
/// quiet on a machine with `cpus` logical CPUs; empty when quiet. I/O
/// pressure counts only with a limit (`--io-pressure-limit`): kernel
/// workers waiting on I/O can hold it at 50-95% with the disk nearly idle,
/// so by default it is recorded, not judged.
pub(crate) fn reasons(conditions: &Value, cpus: usize, io_limit: Option<f64>) -> Vec<String> {
    let mut reasons = Vec::new();
    let pressure = |key: &str| conditions[key].as_str().and_then(avg10);
    if let Some(cpu) = pressure("cpu_pressure").filter(|p| *p > CPU_PRESSURE_LIMIT) {
        reasons.push(format!("CPU pressure {cpu:.1}% > {CPU_PRESSURE_LIMIT}%"));
    }
    if let (Some(io), Some(limit)) = (pressure("io_pressure"), io_limit) {
        if io > limit {
            reasons.push(format!("I/O pressure {io:.1}% > {limit}%"));
        }
    }
    let load = conditions["loadavg"]
        .as_str()
        .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok());
    let limit = LOAD_PER_CPU_LIMIT * cpus.max(1) as f64;
    if let Some(load) = load.filter(|load| *load > limit) {
        reasons.push(format!("load {load:.2} > {limit:.1}"));
    }
    reasons.extend(power(&conditions["power_supplies"]));
    reasons.extend(temperature(&conditions["temperatures_millicelsius"]));
    reasons
}

/// On battery: a machine with a battery and no external supply online.
fn power(supplies: &Value) -> Option<String> {
    let supplies = supplies.as_object()?;
    let has_battery = supplies.values().any(|s| s["type"] == "Battery");
    let external = supplies
        .values()
        .any(|s| s["type"].as_str().is_some_and(|kind| kind != "Battery") && s["online"] == "1");
    (has_battery && !external).then(|| "running on battery".to_owned())
}

fn temperature(zones: &Value) -> Option<String> {
    let hottest = zones
        .as_object()?
        .values()
        .filter_map(|milli| milli.as_str()?.parse::<f64>().ok())
        .map(|milli| milli / 1000.0)
        .fold(f64::NAN, f64::max);
    (hottest > TEMPERATURE_LIMIT_C)
        .then(|| format!("temperature {hottest:.0} °C > {TEMPERATURE_LIMIT_C} °C"))
}

/// `SPLENS_QUIET_CHECK=off`: the lens's own integration tests run real
/// probes on a machine that is building and testing; every reading then
/// counts as quiet, records `quiet_check: off`, and each wait says so.
fn check_off() -> bool {
    std::env::var_os("SPLENS_QUIET_CHECK").is_some_and(|value| value == "off")
}

/// Reads the machine now.
pub(crate) fn read(io_limit: Option<f64>) -> Reading {
    if check_off() {
        return Reading {
            conditions: json!({"quiet_check": "off"}),
            reasons: Vec::new(),
            limits: limits(io_limit),
        };
    }
    let conditions = conditions();
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    Reading {
        reasons: reasons(&conditions, cpus, io_limit),
        conditions,
        limits: limits(io_limit),
    }
}

fn conditions() -> Value {
    #[cfg(test)]
    if let Some(forced) = crate::frames::testing::next("SPLENS_TEST_CONDITIONS") {
        return forced;
    }
    crate::environment::conditions()
}

/// Waits until a reading is quiet, at most `limit`, polling every `every`
/// and saying why once a minute; `release` is called before each wait so
/// the machine lock is not held while waiting. The last reading either way.
pub(crate) fn wait(
    limit: Duration,
    every: Duration,
    io_limit: Option<f64>,
    release: &mut dyn FnMut(),
) -> Reading {
    let started = Instant::now();
    let mut said: Option<Instant> = None;
    loop {
        let reading = read(io_limit);
        if reading.quiet() || started.elapsed() >= limit {
            return reading;
        }
        if said.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
            eprintln!(
                "splens: waiting for a quiet machine ({}); giving up after {:.0} s",
                reading.reasons.join(", "),
                limit.as_secs_f64()
            );
            said = Some(Instant::now());
        }
        release();
        std::thread::sleep(every.min(limit.saturating_sub(started.elapsed())));
    }
}

/// How long a cooled-down machine must stay quiet: a second quiet reading
/// this much later.
pub(crate) const COOL_DOWN: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(10)
};

/// How often a wait reads the machine again.
pub(crate) const POLL: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(10)
};

/// Held the lock without waiting for it.
const NO_WAIT: Duration = Duration::from_secs(1);

/// The exclusive machine lock taken on a quiet machine: waits for quiet
/// with the lock released (cooling down first when `cool`: after the
/// lens's own builds), takes the lock, and when taking it meant waiting
/// for another process, lets it go and cools down again. Exit status 3
/// once `limit` has passed without that.
pub(crate) fn hold_quiet(
    lock: &mut crate::machine_lock::MeasureLock,
    purpose: &str,
    (limit, io_limit): (Duration, Option<f64>),
    mut cool: bool,
) -> anyhow::Result<Reading> {
    lock.may_time(purpose)?;
    if check_off() {
        eprintln!("splens: the quiet-machine check is off (SPLENS_QUIET_CHECK=off): times may come from a busy machine");
    }
    let started = Instant::now();
    loop {
        let left = limit.saturating_sub(started.elapsed());
        let reading = settle(lock, (left, io_limit), cool);
        if !reading.quiet() {
            return Err(not_quiet(limit, &reading));
        }
        let asked = Instant::now();
        lock.hold(crate::artifacts::measure_run::LockMode::Exclusive, purpose)?;
        if asked.elapsed() < NO_WAIT {
            return Ok(reading);
        }
        lock.release();
        cool = true;
    }
}

/// A quiet reading within `limit` (the lock released while waiting); with
/// `cool`, or after any busy reading, only once a second reading
/// `COOL_DOWN` later is quiet too. The last reading either way.
pub(crate) fn settle(
    lock: &mut crate::machine_lock::MeasureLock,
    (limit, io_limit): (Duration, Option<f64>),
    cool: bool,
) -> Reading {
    let started = Instant::now();
    let mut release = || lock.release();
    let mut reading = wait(limit, POLL, io_limit, &mut release);
    let mut cool = cool || started.elapsed() >= POLL;
    while cool && reading.quiet() && started.elapsed() < limit {
        std::thread::sleep(COOL_DOWN.min(limit.saturating_sub(started.elapsed())));
        let again = read(io_limit);
        cool = !again.quiet();
        reading = if again.quiet() {
            again
        } else {
            wait(
                limit.saturating_sub(started.elapsed()),
                POLL,
                io_limit,
                &mut release,
            )
        };
    }
    reading
}

/// The error a machine that stayed busy ends a run with (exit status 3).
pub(crate) fn not_quiet(limit: Duration, reading: &Reading) -> anyhow::Error {
    anyhow::Error::new(crate::cli::scope::ExitStatus {
        code: 3,
        message: format!(
            "the machine did not become quiet within {} s ({}); nothing more was timed",
            limit.as_secs(),
            reading.reasons.join(", ")
        ),
    })
}

/// The wait `measure` runs take (`--quiet-wait`), set once per process.
static WAIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(900);

pub(crate) fn set_wait(seconds: u64) {
    WAIT.store(seconds, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn wait_limit() -> Duration {
    Duration::from_secs(WAIT.load(std::sync::atomic::Ordering::Relaxed))
}

/// A hash control drift worth a reader's attention beside a verdict.
pub(crate) const DRIFT_NOTED: f64 = 1.05;

/// The hash control around each producer that wrote one of `artifacts` in
/// `directory` (its sidecar): the ratio of the medians before and after,
/// by artifact. Reported with its size even under the 1.25 that makes a
/// producer noisy: a reader of a flipped verdict sees it beside the verdict.
pub(crate) fn drift(
    directory: &std::path::Path,
    artifacts: &[&str],
) -> std::collections::BTreeMap<String, f64> {
    artifacts
        .iter()
        .filter_map(|name| {
            let sidecar = crate::provenance::sidecar(&directory.join(name));
            let quality: Value = serde_json::from_slice(&std::fs::read(sidecar).ok()?).ok()?;
            let ratio = quality["measurement_quality"]["control_median_ratio"].as_f64()?;
            Some(((*name).to_owned(), ratio))
        })
        .collect()
}

/// The drift as the run's last lines.
pub(crate) fn drift_text(drift: &std::collections::BTreeMap<String, f64>) -> String {
    if drift.is_empty() {
        return String::new();
    }
    let each: Vec<String> = drift
        .iter()
        .map(|(artifact, ratio)| {
            let mark = if *ratio > crate::fast::history::CONTROL_LIMIT {
                " (moved more than 1.10: read its gates with this beside them)"
            } else {
                ""
            };
            format!("{artifact} {ratio:.3}x{mark}")
        })
        .collect();
    format!(
        "Hash control around each producer (larger median over smaller; 1.25 makes it noisy): {}\n",
        each.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::{avg10, reasons};
    use serde_json::json;

    fn quiet() -> serde_json::Value {
        json!({"loadavg": "1.10 1.00 0.90 2/900 1234",
            "cpu_pressure": "some avg10=0.00 avg60=0.10 avg300=0.20 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0",
            "io_pressure": "some avg10=1.50 avg60=1.00 avg300=1.00 total=1\nfull avg10=1.00 avg60=0.00 avg300=0.00 total=0",
            "power_supplies": {"AC": {"type": "Mains", "online": "1"}, "BAT0": {"type": "Battery", "status": "Full"}},
            "temperatures_millicelsius": {"thermal_zone0": "52000"}})
    }

    #[test]
    fn each_kind_of_noise_is_named() {
        assert!(reasons(&quiet(), 16, Some(10.0)).is_empty());
        assert_eq!(avg10("some avg10=53.37 avg60=1\nfull avg10=2"), Some(53.37));
        let mut busy = quiet();
        busy["io_pressure"] = json!("some avg10=53.37 avg60=53.36 avg300=50.72 total=1");
        busy["loadavg"] = json!("12.0 9.0 8.0 2/900 1");
        busy["power_supplies"]["AC"]["online"] = json!("0");
        busy["temperatures_millicelsius"]["thermal_zone1"] = json!("95000");
        busy["cpu_pressure"] = json!("some avg10=7.50 avg60=1.0 avg300=1.0 total=1");
        let mut said = reasons(&busy, 16, Some(10.0));
        assert_eq!(said.len(), 5, "{said:?}");
        assert!(said.remove(0).starts_with("CPU pressure 7.5%"), "{said:?}");
        assert!(said[0].starts_with("I/O pressure 53.4%"), "{said:?}");
        assert!(said[1].starts_with("load 12.00 > 8.0"), "{said:?}");
        assert_eq!(said[2], "running on battery");
        assert!(said[3].starts_with("temperature 95"), "{said:?}");
        // Without a limit, I/O pressure is recorded, not judged.
        assert!(!reasons(&busy, 16, None)
            .iter()
            .any(|r| r.starts_with("I/O")));
        // A desktop without a battery is on external power.
        let mut desktop = quiet();
        desktop["power_supplies"] = json!({});
        assert!(reasons(&desktop, 16, None).is_empty());
    }
}
