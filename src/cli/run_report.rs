//! Runner cost is diagnostic metadata, never application latency or promise proof.
use super::{MeasureOptions, ProducerSpec};
use crate::artifacts::measure_run::{
    MachineLockRecord, MeasureRunArtifact, PhaseSpan, ProducerRun, ProducerStatus, RunStatus,
    SourceCheck, StoreRecord, SCHEMA_VERSION,
};
use crate::phases;
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) struct RunReport {
    path: PathBuf,
    started: Instant,
    payload: MeasureRunArtifact,
}

impl RunReport {
    pub(super) fn start(
        output: &Path,
        selection: &str,
        producers: &[&ProducerSpec],
    ) -> Result<Self> {
        let started = Instant::now();
        phases::activate(started);
        let report = Self {
            path: output.join("measure_run.json"),
            started,
            payload: MeasureRunArtifact {
                schema_version: SCHEMA_VERSION,
                selection: selection.into(),
                started_at: crate::provenance::timestamp(),
                status: RunStatus::Running,
                measurement_scope: "lens_wall_time_including_build_setup_probes_and_reporting"
                    .into(),
                promise_evidence: false,
                producers: producers
                    .iter()
                    .map(|p| ProducerRun {
                        tool: p.tool.into(),
                        artifact: p.artifact.into(),
                        ..ProducerRun::default()
                    })
                    .collect(),
                ..MeasureRunArtifact::default()
            },
        };
        report.save()?;
        Ok(report)
    }

    /// Adds a row for a producer not named at the start (a fast screen's
    /// passes run their producers again, each under its own label).
    pub(super) fn add_producer(&mut self, producer: &ProducerSpec) -> Result<()> {
        self.payload.producers.push(ProducerRun {
            tool: producer.tool.into(),
            artifact: producer.artifact.into(),
            ..ProducerRun::default()
        });
        self.save()
    }

    pub(super) fn begin(&mut self, producer: &ProducerSpec, options: MeasureOptions) -> Result<()> {
        self.claim_run_phases();
        let row = self.row(producer);
        row.status = ProducerStatus::Running;
        row.started_at = Some(crate::provenance::timestamp());
        row.criterion_cache_requested = Some(!producer.benchmarks.is_empty() && options.skip_bench);
        row.requested_scenarios = Some(options.scenarios);
        self.save()
    }

    pub(super) fn finish(
        &mut self,
        producer: &ProducerSpec,
        elapsed: Duration,
        result: &Result<()>,
    ) -> Result<()> {
        let spans = phases::take_closed();
        self.payload
            .executables
            .extend(crate::builds::take_identities());
        let row = self.row(producer);
        row.status = if result.is_ok() {
            ProducerStatus::Completed
        } else {
            ProducerStatus::Failed
        };
        row.elapsed_seconds = Some(elapsed.as_secs_f64());
        row.unattributed_seconds = Some(residual(elapsed.as_secs_f64(), &spans));
        row.phases = spans;
        row.error = result.as_ref().err().map(|e| format!("{e:#}"));
        self.save()
    }

    pub(super) fn complete(&mut self, success: bool) -> Result<()> {
        self.claim_run_phases();
        let elapsed = self.started.elapsed().as_secs_f64();
        let producers: f64 = self
            .payload
            .producers
            .iter()
            .filter_map(|row| row.elapsed_seconds)
            .sum();
        self.payload.status = if success {
            RunStatus::Completed
        } else {
            RunStatus::Failed
        };
        self.payload.elapsed_seconds = Some(elapsed);
        self.payload.unattributed_seconds =
            Some(residual(elapsed - producers, &self.payload.phases));
        self.payload.phase_totals = phases::totals(
            self.payload
                .phases
                .iter()
                .chain(self.payload.producers.iter().flat_map(|row| &row.phases)),
        );
        let saved = self.save();
        phases::deactivate();
        saved
    }

    pub(super) fn machine_lock(&mut self, lock: MachineLockRecord) -> Result<()> {
        self.payload.machine_lock = Some(lock);
        self.save()
    }

    pub(super) fn source_check(&mut self, check: SourceCheck) -> Result<()> {
        self.payload.source_check = Some(check);
        self.save()
    }

    /// Records why the run stopped; `complete` follows.
    pub(super) fn record_error(&mut self, error: &anyhow::Error) {
        self.payload.error = Some(format!("{error:#}"));
    }

    /// Records the run store's state without saving: `complete` saves it.
    pub(super) fn set_store(&mut self, store: StoreRecord) {
        self.payload.store = Some(store);
    }

    /// Records the run store's state and saves.
    pub(super) fn store(&mut self, store: StoreRecord) -> Result<()> {
        self.set_store(store);
        self.save()
    }

    pub(super) fn run_scope(
        &mut self,
        scope: crate::artifacts::selection_plan::RunScope,
    ) -> Result<()> {
        self.payload.run_scope = Some(scope);
        self.save()
    }

    pub(super) fn payload(&self) -> &MeasureRunArtifact {
        &self.payload
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Spans closed outside any producer belong to the run, as do the
    /// executables built for it.
    fn claim_run_phases(&mut self) {
        self.payload.phases.extend(phases::take_closed());
        self.payload
            .executables
            .extend(crate::builds::take_identities());
    }

    fn row(&mut self, producer: &ProducerSpec) -> &mut ProducerRun {
        self.payload
            .producers
            .iter_mut()
            .find(|row| row.tool == producer.tool)
            .expect("selected producer has a row")
    }

    fn save(&self) -> Result<()> {
        // Persist between producers so a stopped run retains completed costs and
        // the active operation, rather than looking like a successful old run.
        std::fs::write(&self.path, serde_json::to_vec_pretty(&self.payload)?)?;
        Ok(())
    }
}

/// `elapsed` less the wall time of `spans`, never below zero.
fn residual(elapsed: f64, spans: &[PhaseSpan]) -> f64 {
    let spanned: f64 = spans.iter().map(|span| span.elapsed_seconds).sum();
    (elapsed - spanned).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::{MeasureOptions, ProducerSpec, RunReport};
    use crate::artifacts::measure_run::PhaseKind;
    use crate::phases;
    use anyhow::Result;
    use serde_json::Value;
    use std::time::Duration;

    #[test]
    fn failed_and_interrupted_runs_never_look_completed() -> Result<()> {
        let root = tempfile::tempdir()?;
        let first = ProducerSpec::new("first", "first.json", |_, _| Ok(()), &["suite"]);
        let second = ProducerSpec::new("second", "second.json", |_, _| Ok(()), &[]);
        let read = || -> Value {
            serde_json::from_slice(&std::fs::read(root.path().join("measure_run.json")).unwrap())
                .unwrap()
        };
        let mut report = RunReport::start(root.path(), "all", &[&first, &second])?;
        let options = MeasureOptions {
            skip_bench: true,
            fail_on_slow: false,
            index_only: false,
            scenarios: Vec::new(),
        };
        report.begin(&first, options.clone())?;
        report.finish(
            &first,
            Duration::from_secs(2),
            &Err(anyhow::anyhow!("probe failed")),
        )?;
        report.begin(&second, options)?;
        let partial = read();
        assert_eq!(partial["status"], "running");
        assert_eq!(partial["producers"][0]["error"], "probe failed");
        assert_eq!(partial["producers"][0]["elapsed_seconds"], 2.0);
        assert_eq!(partial["producers"][0]["criterion_cache_requested"], true);
        assert_eq!(partial["producers"][1]["status"], "running");
        report.finish(&second, Duration::from_secs(1), &Ok(()))?;
        report.complete(false)?;
        assert_eq!(read()["status"], "failed");
        assert_eq!(read()["promise_evidence"], false);
        // A new invocation cannot inherit the old durations or failure.
        let mut fresh = RunReport::start(root.path(), "second", &[&second])?;
        assert_eq!(read()["producers"][0]["elapsed_seconds"], Value::Null);
        fresh.complete(true)?;
        Ok(())
    }

    #[test]
    fn spans_land_in_their_producer_or_the_run_and_account_for_the_wall_time() -> Result<()> {
        let root = tempfile::tempdir()?;
        let producer = ProducerSpec::new("timed", "timed.json", |_, _| Ok(()), &[]);
        let mut report = RunReport::start(root.path(), "timed", &[&producer])?;
        phases::timed(PhaseKind::Build, "before producers", || {
            std::thread::sleep(Duration::from_millis(10))
        });
        let options = MeasureOptions {
            skip_bench: false,
            fail_on_slow: false,
            index_only: false,
            scenarios: Vec::new(),
        };
        report.begin(&producer, options)?;
        let started = std::time::Instant::now();
        phases::timed(PhaseKind::ProbeLaunch, "launch", || {
            phases::timed(PhaseKind::Control, "control", || {
                std::thread::sleep(Duration::from_millis(10))
            })
        });
        report.finish(&producer, started.elapsed(), &Ok(()))?;
        report.complete(true)?;
        let run: crate::artifacts::measure_run::MeasureRunArtifact =
            serde_json::from_slice(&std::fs::read(root.path().join("measure_run.json"))?)?;
        assert_eq!(run.schema_version, 2);
        assert_eq!(run.phases.len(), 1);
        assert_eq!(run.phases[0].kind, PhaseKind::Build);
        let row = &run.producers[0];
        assert_eq!(row.phases.len(), 1);
        assert_eq!(row.phases[0].children[0].kind, PhaseKind::Control);
        let accounted: f64 = run
            .phase_totals
            .iter()
            .map(|total| total.exclusive_seconds)
            .sum::<f64>()
            + row.unattributed_seconds.unwrap()
            + run.unattributed_seconds.unwrap();
        assert!((accounted - run.elapsed_seconds.unwrap()).abs() < 1e-6);
        assert_eq!(run.phase_totals.len(), 3);
        Ok(())
    }
}
