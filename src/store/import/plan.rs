//! Deciding, before anything is written, what each imported file is: a
//! file of the directory's one invocation, a launch's output, or an unbound
//! fragment, and why.
use super::probes::ProbeLaunch;
use super::{File, Request};
use crate::artifacts::measure_run::{MeasureRunArtifact, ProducerRun, ProducerStatus};
use crate::store::inventory::Inventory;
use crate::store::selection::Producer;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Disposition {
    RunFile(&'static str),
    LaunchOutput,
    Fragment,
}

impl Disposition {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::RunFile(_) => "run_file",
            Self::LaunchOutput => "launch_output",
            Self::Fragment => "fragment",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Decision {
    pub(super) disposition: Disposition,
    pub(super) reason: String,
}

/// A launch placed in the run, by its index among the launches read.
#[derive(Clone, Debug)]
pub(super) struct Placed {
    pub(super) index: usize,
    pub(super) producer: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct Plan {
    pub(super) record: Option<MeasureRunArtifact>,
    pub(super) skipped: Vec<(String, String)>,
    pub(super) pid: Option<i64>,
    pub(super) context: Option<Value>,
    pub(super) launches: Vec<Placed>,
    decisions: BTreeMap<String, Decision>,
    window: Option<(f64, f64)>,
    verified: usize,
    asserted: usize,
    pid_source: Option<&'static str>,
}

/// The run record and the artifacts it binds, from what `files` holds.
pub(super) fn plan(
    files: &[File],
    skipped: Vec<(String, String)>,
    request: &Request<'_>,
) -> Result<Plan> {
    let mut plan = Plan {
        skipped,
        ..Plan::default()
    };
    let Some(record_file) = files.iter().find(|file| file.path == "measure_run.json") else {
        for file in files {
            plan.fragment(&file.path, "no run record (measure_run.json) in this directory, so nothing can be bound to one invocation");
        }
        return Ok(plan);
    };
    let record: MeasureRunArtifact = serde_json::from_slice(&record_file.bytes)
        .context("measure_run.json is not a run record")?;
    plan.window = Some(window(&record));
    plan.bind(
        &record_file.path,
        "run_record",
        "the directory's run record".into(),
    );
    for row in record
        .producers
        .iter()
        .filter(|row| row.status != ProducerStatus::Pending)
    {
        plan.bind_producer(row, files);
    }
    plan.classify_rest(files, request.producers);
    plan.check_revision(request.revision.as_deref())?;
    plan.record = Some(record);
    Ok(plan)
}

/// From the run's start to its end, or its last producer's end.
fn window(record: &MeasureRunArtifact) -> (f64, f64) {
    let last = record
        .producers
        .iter()
        .filter_map(|row| Some(row.started_at? + row.elapsed_seconds?))
        .fold(record.started_at, f64::max);
    let end = record
        .elapsed_seconds
        .map_or(last, |elapsed| record.started_at + elapsed);
    (record.started_at, end)
}

/// The pid and context a sidecar binds an artifact to, or why it does not
/// belong to `row`'s producer in this invocation.
fn verify(
    row: &ProducerRun,
    artifact: &File,
    sidecar: &Value,
) -> std::result::Result<(i64, Value), String> {
    if sidecar["artifact_fingerprint"].as_str()
        != Some(&crate::provenance::fingerprint(&artifact.bytes))
    {
        return Err("its provenance sidecar's fingerprint does not match the file".into());
    }
    let run_id = sidecar["run_id"].as_str().unwrap_or_default();
    let pid = run_id
        .split('-')
        .next()
        .and_then(|pid| pid.parse::<i64>().ok())
        .ok_or("its provenance sidecar names no process")?;
    let started = sidecar["started_at"].as_f64().unwrap_or(f64::NAN);
    let from = row.started_at.unwrap_or(f64::NAN);
    let to = from + row.elapsed_seconds.unwrap_or(0.0);
    if !(from - 1.0..=to + 1.0).contains(&started) {
        return Err(format!(
            "its provenance sidecar names invocation {run_id} (started {started:.3}), not this run record's {} producer (started {from:.3})",
            row.tool
        ));
    }
    Ok((pid, sidecar["context"].clone()))
}

impl Plan {
    fn bind(&mut self, path: &str, role: &'static str, reason: String) {
        self.decisions.insert(
            path.to_owned(),
            Decision {
                disposition: Disposition::RunFile(role),
                reason,
            },
        );
    }

    fn fragment(&mut self, path: &str, reason: &str) {
        self.decisions.insert(
            path.to_owned(),
            Decision {
                disposition: Disposition::Fragment,
                reason: reason.to_owned(),
            },
        );
    }

    fn bind_producer(&mut self, row: &ProducerRun, files: &[File]) {
        let find = |path: &str| files.iter().find(|file| file.path == path);
        let Some(artifact) = find(&row.artifact) else {
            return;
        };
        let sidecar_path = format!("{}.provenance.json", row.artifact);
        let reason = match find(&sidecar_path) {
            Some(sidecar) => match self.verified_by(row, artifact, sidecar) {
                Ok(reason) => {
                    self.bind(&sidecar_path, "sidecar", reason.clone());
                    reason
                }
                Err(reason) => {
                    self.fragment(&artifact.path, &reason);
                    self.fragment(&sidecar_path, &reason);
                    return;
                }
            },
            None => {
                self.asserted += 1;
                format!(
                    "written by the run record's {} producer; no provenance sidecar survives to verify it",
                    row.tool
                )
            }
        };
        self.bind(&artifact.path, "artifact", reason.clone());
        if row.tool == "performance-review" && find("promise-outcomes.md").is_some() {
            self.bind(
                "promise-outcomes.md",
                "artifact",
                format!("written with performance_review.json: {reason}"),
            );
        }
    }

    fn verified_by(
        &mut self,
        row: &ProducerRun,
        artifact: &File,
        sidecar: &File,
    ) -> std::result::Result<String, String> {
        let meta: Value = serde_json::from_slice(&sidecar.bytes)
            .map_err(|_| "its provenance sidecar is not JSON".to_owned())?;
        let (pid, context) = verify(row, artifact, &meta)?;
        if self.pid.is_some_and(|known| known != pid) {
            return Err(format!(
                "its provenance sidecar names process {pid}; the run's other sidecars name another"
            ));
        }
        self.pid = Some(pid);
        self.context.get_or_insert(context);
        self.verified += 1;
        Ok(format!(
            "written by the run record's {} producer; its provenance sidecar agrees (process {pid}, start time, fingerprint)",
            row.tool
        ))
    }

    /// Files no producer binds: stray artifacts and sidecars are fragments,
    /// anything else is kept with the run as material found beside it.
    fn classify_rest(&mut self, files: &[File], producers: &[Producer]) {
        for file in files {
            if self.decisions.contains_key(&file.path) {
                continue;
            }
            let artifact = producers
                .iter()
                .any(|producer| producer.artifact == file.path)
                || file.path == "promise-outcomes.md";
            let named = named_invocation(files, &file.path);
            if file.path.ends_with(".provenance.json") {
                let reason = format!(
                    "the provenance sidecar of a file this run record does not bind{named}"
                );
                self.fragment(&file.path, &reason);
            } else if artifact {
                let reason = format!("an artifact the run record's producers did not write in this invocation{named}");
                self.fragment(&file.path, &reason);
            } else {
                self.bind(
                    &file.path,
                    "attachment",
                    "found beside the run record; kept with the run as material, not evidence"
                        .into(),
                );
            }
        }
    }

    /// A verified revision that contradicts `--revision` is refused.
    fn check_revision(&self, revision: Option<&str>) -> Result<()> {
        let recorded = self
            .context
            .as_ref()
            .and_then(|context| context["revision"].as_str());
        if let (Some(recorded), Some(given)) = (recorded, revision) {
            if !recorded.starts_with(given) && !given.starts_with(recorded) {
                bail!("--revision {given} contradicts the revision {recorded} the directory's provenance sidecars record");
            }
        }
        Ok(())
    }

    /// Takes `--probe-pid` as the run's process when no sidecar names one; a
    /// pid that contradicts the sidecars is refused.
    pub(super) fn assert_pid(&mut self, given: Option<i64>) -> Result<()> {
        match (self.pid, given) {
            (Some(recorded), Some(given)) if recorded != given => bail!(
                "--probe-pid {given} contradicts the process {recorded} the provenance sidecars record"
            ),
            (Some(_), _) => self.pid_source = Some("provenance sidecars"),
            (None, Some(given)) => {
                self.pid = Some(given);
                self.pid_source = Some("--probe-pid, asserted");
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// `verified_by_import` when every bound artifact's sidecar agrees.
    pub(super) fn provenance(&self) -> &'static str {
        if self.verified > 0 && self.asserted == 0 {
            "verified_by_import"
        } else {
            "asserted_by_import"
        }
    }

    pub(super) fn role(&self, path: &str) -> Option<&'static str> {
        match self.decisions.get(path)?.disposition {
            Disposition::RunFile(role) => Some(role),
            _ => None,
        }
    }

    pub(super) fn decision(&self, path: &str) -> Decision {
        self.decisions.get(path).cloned().unwrap_or(Decision {
            disposition: Disposition::Fragment,
            reason: "not bound to any invocation".into(),
        })
    }

    /// Places the launches that started inside the run's time window.
    pub(super) fn place_launches(&mut self, launches: &[ProbeLaunch], producers: &[Producer]) {
        for (index, launch) in launches.iter().enumerate() {
            let inside = self
                .window
                .is_some_and(|(from, to)| (from - 1.0..=to + 1.0).contains(&launch.started_at));
            let decision = if inside {
                self.launches.push(Placed {
                    index,
                    producer: producers
                        .iter()
                        .find(|producer| producer.probes.contains(&launch.probe.as_str()))
                        .map(|producer| producer.tool.to_owned()),
                });
                Decision {
                    disposition: Disposition::LaunchOutput,
                    reason: format!(
                        "output of launch {}, started inside the run's time window",
                        self.launches.len() - 1
                    ),
                }
            } else {
                Decision {
                    disposition: Disposition::Fragment,
                    reason: "a launch of the run's process outside the run's time window".into(),
                }
            };
            for file in launch.files() {
                self.decisions.insert(file.path.clone(), decision.clone());
            }
        }
    }

    /// What the import found, for its batch row and for people.
    pub(super) fn account(
        &self,
        run_id: Option<&str>,
        inventory: &std::result::Result<Inventory, String>,
        command: &[String],
    ) -> Value {
        let listed = |wanted: fn(&Disposition) -> bool| -> Vec<Value> {
            self.decisions
                .iter()
                .filter(|(_, decision)| wanted(&decision.disposition))
                .map(|(path, decision)| json!({"path": path, "reason": decision.reason}))
                .collect()
        };
        json!({
            "run_id": run_id,
            "provenance": run_id.map(|_| self.provenance()),
            "pid": self.pid,
            "pid_source": self.pid_source,
            "bound": listed(|d| matches!(d, Disposition::RunFile(_))),
            "launches": self.launches.len(),
            "fragments": listed(|d| *d == Disposition::Fragment),
            "skipped": self.skipped.iter().map(|(path, reason)| json!({"path": path, "reason": reason})).collect::<Vec<_>>(),
            "inventory": match inventory {
                Ok(inventory) => json!(format!("reconstructed at the revision: {} cases, {} promise links", inventory.cases.len(), inventory.promises.len())),
                Err(reason) => json!(reason),
            },
            "import_command": command,
        })
    }
}

/// `; its provenance sidecar names invocation <id> at revision <rev>`, for a
/// file (or a sidecar) whose sidecar says where it came from.
fn named_invocation(files: &[File], path: &str) -> String {
    let sidecar_path = if path.ends_with(".provenance.json") {
        path.to_owned()
    } else {
        format!("{path}.provenance.json")
    };
    let Some(meta) = files
        .iter()
        .find(|file| file.path == sidecar_path)
        .and_then(|file| serde_json::from_slice::<Value>(&file.bytes).ok())
    else {
        return String::new();
    };
    format!(
        "; its provenance sidecar names invocation {} at revision {}",
        meta["run_id"].as_str().unwrap_or("unknown"),
        meta["context"]["revision"].as_str().unwrap_or("unknown")
    )
}
