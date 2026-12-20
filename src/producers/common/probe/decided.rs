//! A probe launch stops once its failure is decided: when a finished
//! repetition is over its budget by a factor the project declares, no later
//! repetition of that workload can make the gate pass (any failed
//! repetition fails it), so the lens stops the launch instead of waiting
//! out its time limit. Off unless the manifest declares a factor: a
//! top-level `decided_failure_factor` for every capacity and resource
//! budget, or one on a budget entry (which wins). A factor must be above 1.
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// One scenario's budget and factor.
#[derive(Clone, Debug, PartialEq)]
struct Rule {
    metric: String,
    limit: f64,
    factor: f64,
}

/// The rules of one launch's scenarios.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::producers) struct Watch {
    rules: BTreeMap<String, Rule>,
}

/// A decided failure: the finished repetition that decided it.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::producers) struct Decision {
    pub(in crate::producers) scenario: String,
    pub(in crate::producers) workload: Option<u64>,
    pub(in crate::producers) value: f64,
    pub(in crate::producers) limit: f64,
    pub(in crate::producers) factor: f64,
    pub(in crate::producers) metric: String,
}

impl Watch {
    /// The rules for `scenarios` of probe `bin`; `None` when the manifest
    /// declares no factor for any of them.
    pub(in crate::producers) fn of(
        manifest: &Value,
        bin: &str,
        scenarios: &[&str],
    ) -> Result<Option<Self>> {
        let budgets = if bin == "capacity_probe" {
            "capacity_budgets"
        } else {
            "resource_budgets"
        };
        let default = factor(
            &manifest["decided_failure_factor"],
            "decided_failure_factor",
        )?;
        let mut rules = BTreeMap::new();
        for scenario in scenarios {
            let budget = &manifest[budgets][*scenario];
            let own = factor(&budget["decided_failure_factor"], scenario)?;
            let (Some(factor), Some((metric, limit))) = (own.or(default), limit(budget, budgets))
            else {
                continue;
            };
            rules.insert(
                (*scenario).to_owned(),
                Rule {
                    metric,
                    limit,
                    factor,
                },
            );
        }
        Ok((!rules.is_empty()).then_some(Self { rules }))
    }

    /// The decision a finished repetition makes, if it is over its budget
    /// by the factor.
    pub(in crate::producers) fn decide(&self, event: &Value) -> Option<Decision> {
        if event["event"] == "step_started" || !super::valid_event(event) {
            return None;
        }
        let scenario = event["scenario"].as_str()?;
        let rule = self.rules.get(scenario)?;
        let value = event.pointer(&rule.metric).and_then(Value::as_f64)?;
        (value > rule.factor * rule.limit).then(|| Decision {
            scenario: scenario.to_owned(),
            workload: event["workload_value"].as_u64(),
            value,
            limit: rule.limit,
            factor: rule.factor,
            metric: rule.metric.clone(),
        })
    }
}

fn factor(value: &Value, owner: &str) -> Result<Option<f64>> {
    if value.is_null() {
        return Ok(None);
    }
    let factor = value.as_f64().filter(|f| f.is_finite() && *f > 1.0);
    ensure!(
        factor.is_some(),
        "{owner}: decided_failure_factor must be a number above 1"
    );
    Ok(factor)
}

/// A budget's metric pointer and limit in the metric's unit.
fn limit(budget: &Value, budgets: &str) -> Option<(String, f64)> {
    if budgets == "capacity_budgets" {
        let limit = budget["threshold_ms"].as_f64().filter(|l| *l > 0.0)?;
        return Some(("/elapsed_ns".into(), limit * 1e6));
    }
    let limit = budget["max"].as_f64().filter(|l| *l > 0.0)?;
    let metric = budget["metric"].as_str().unwrap_or("/elapsed_ns");
    Some((metric.to_owned(), limit))
}

impl Decision {
    /// How the launch's rows record the stop.
    pub(in crate::producers) fn record(&self) -> Value {
        json!({"reason": "decided_failure", "scenario": self.scenario, "workload_value": self.workload,
            "metric": self.metric, "value": self.value, "limit": self.limit, "factor": self.factor,
            "larger_workloads": "not_attempted"})
    }

    pub(in crate::producers) fn message(&self) -> String {
        let workload = self
            .workload
            .map_or_else(|| "a workload".to_owned(), |w| format!("workload {w}"));
        format!(
            "stopped: decided failure: {} at {workload} reported {} = {}, {:.1} times its limit {} (factor {}); larger workloads not attempted",
            self.scenario,
            self.metric,
            self.value,
            self.value / self.limit,
            self.limit,
            self.factor
        )
    }
}

/// The complete lines appended to a file since the last read.
pub(in crate::producers) struct Tail {
    path: PathBuf,
    offset: u64,
    partial: Vec<u8>,
}

impl Tail {
    pub(in crate::producers) fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            offset: 0,
            partial: Vec::new(),
        }
    }

    /// The lines completed since the last call.
    pub(in crate::producers) fn lines(&mut self) -> Vec<Vec<u8>> {
        let mut bytes = Vec::new();
        if let Ok(mut file) = std::fs::File::open(&self.path) {
            if file.seek(SeekFrom::Start(self.offset)).is_ok() {
                let _ = file.read_to_end(&mut bytes);
            }
        }
        self.offset += bytes.len() as u64;
        self.partial.extend(bytes);
        let mut lines = Vec::new();
        while let Some(end) = self.partial.iter().position(|b| *b == b'\n') {
            lines.push(self.partial.drain(..=end).take(end).collect());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::{Tail, Watch};
    use serde_json::json;

    fn repetition(scenario: &str, elapsed_ns: u64) -> serde_json::Value {
        json!({"scenario": scenario, "workload_value": 2048, "step_index": 0, "elapsed_ns": elapsed_ns, "status": "ok"})
    }

    #[test]
    fn nine_times_over_continues_and_eleven_times_stops_at_factor_ten() {
        let manifest = json!({"decided_failure_factor": 10,
            "capacity_budgets": {"many": {"threshold_ms": 100}, "own": {"threshold_ms": 100, "decided_failure_factor": 2}}});
        let watch = Watch::of(&manifest, "capacity_probe", &["many", "own", "absent"])
            .unwrap()
            .unwrap();
        assert_eq!(watch.decide(&repetition("many", 900_000_000)), None);
        let decision = watch.decide(&repetition("many", 1_100_000_000)).unwrap();
        assert_eq!((decision.factor, decision.workload), (10.0, Some(2048)));
        assert!(decision.message().contains("11.0 times its limit"));
        assert!(watch.decide(&repetition("own", 210_000_000)).is_some());
        let mut started = repetition("many", 1_100_000_000);
        started["event"] = json!("step_started");
        assert_eq!(watch.decide(&started), None);
        // Undeclared: no watch at all; malformed: refused.
        assert!(Watch::of(
            &json!({"capacity_budgets": {"many": {"threshold_ms": 100}}}),
            "capacity_probe",
            &["many"]
        )
        .unwrap()
        .is_none());
        for factor in [json!(1), json!(0.5), json!("10")] {
            let manifest = json!({"decided_failure_factor": factor, "capacity_budgets": {"many": {"threshold_ms": 100}}});
            assert!(Watch::of(&manifest, "capacity_probe", &["many"]).is_err());
        }
        let resources = json!({"resource_budgets": {"r": {"max": 50, "metric": "/peak_live_bytes", "decided_failure_factor": 10}}});
        let watch = Watch::of(&resources, "resource_probe", &["r"])
            .unwrap()
            .unwrap();
        let mut row = repetition("r", 1);
        row["peak_live_bytes"] = json!(501);
        assert!(watch.decide(&row).is_some());
    }

    #[test]
    fn a_tail_returns_each_completed_line_once() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("out.ndjson");
        let mut tail = Tail::new(&path);
        assert!(tail.lines().is_empty());
        std::fs::write(&path, "one\ntw").unwrap();
        assert_eq!(tail.lines(), [b"one".to_vec()]);
        std::fs::write(&path, "one\ntwo\n").unwrap();
        assert_eq!(tail.lines(), [b"two".to_vec()]);
        assert!(tail.lines().is_empty());
    }
}
