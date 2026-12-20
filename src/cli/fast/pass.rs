//! One pass of a fast screen: the producers that measure the pass's cases,
//! under the fast protocol, into a directory of the pass's own, each after
//! a quiet-machine check and under the exclusive lock; then what they
//! wrote, read back as observations.
use super::{cases_request, of_cases, options, Prepared};
use crate::artifacts::fast_screen::{FastPass, Quarantine};
use crate::artifacts::measure_run::LockMode;
use crate::cli::run_report::RunReport;
use crate::cli::{plan, ProducerSpec};
use crate::fast::observe::{self, Observation};
use crate::fast::outcome::Outcome;
use crate::fast::reference::Reference;
use crate::fast::screen::Screen;
use crate::machine_lock::MeasureLock;
use crate::selection::active::Active;
use crate::store::writer::RunWriter;
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

/// What one pass measured.
struct Measured {
    observations: Vec<(String, Observation)>,
    /// Each producer's hash control: its status and median ratio.
    controls: BTreeMap<String, (String, Option<f64>)>,
}

pub(super) struct Runner<'a> {
    pub(super) prepared: &'a Prepared,
    pub(super) report: &'a mut RunReport,
    pub(super) lock: &'a mut MeasureLock,
    pub(super) quiet_wait: Duration,
    pub(super) outcome: Outcome,
}

impl Runner<'_> {
    /// The references, the first pass, quarantine, the repeats, and the
    /// provisional references of what had none.
    pub(super) fn run(&mut self, context: &Value, writer: &mut RunWriter) -> Result<()> {
        let (machine, references) =
            super::references(self.prepared, context, writer, &mut self.outcome)?;
        let all: BTreeSet<String> = self.prepared.definitions.keys().cloned().collect();
        let first = self.pass(1, 0, &all)?;
        self.outcome.screen = Screen::judge(
            &references,
            &self.prepared.definitions,
            &first.observations,
            &all,
        );
        self.quarantine(&references, &first)?;
        for number in 2..=3 {
            let pending = self.outcome.screen.pending_cases();
            if pending.is_empty() {
                break;
            }
            let pass = self.pass(number, 0, &pending)?;
            let scored: Vec<(String, Observation)> =
                of_cases(&pass.observations, &pending).cloned().collect();
            self.outcome.screen.record(&scored, &pending);
        }
        if let Some(machine) = machine {
            self.provisional(&machine, writer);
        }
        Ok(())
    }

    /// Runs one pass of `cases` (and whatever they run with).
    fn pass(&mut self, number: u32, attempt: u32, cases: &BTreeSet<String>) -> Result<Measured> {
        let prepared = self.prepared;
        let (_, _, selected) = plan::resolve(
            &prepared.tool,
            &prepared.config,
            &options(),
            &cases_request(cases),
        )?;
        let measured: BTreeSet<String> = selected
            .resolution
            .measured()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let suffix = if attempt == 0 { "" } else { "-replacement" };
        let directory = prepared.directory.join(format!("pass-{number}{suffix}"));
        let all = crate::cli::selected_producers(&prepared.tool);
        let producers: Vec<&'static ProducerSpec> = selected
            .running
            .iter()
            .map(|index| all[*index])
            .filter(|producer| super::measuring(producer))
            .collect();
        let clock = Instant::now();
        let active = active(prepared, &directory, &measured);
        crate::selection::active::with(Some(active), || {
            crate::fast::with_protocol(|| self.producers(&producers, &directory, number, attempt))
        })?;
        let read = read_pass(&directory, &producers, &prepared.project.manifest)?;
        self.outcome.attempted.extend(cases.iter().cloned());
        self.record(number, attempt, cases, &read);
        self.outcome.passes.push(FastPass {
            pass: number,
            attempt,
            units: producers.iter().map(|p| p.tool.to_owned()).collect(),
            scored_cases: cases.iter().cloned().collect(),
            incidental_cases: measured.difference(cases).cloned().collect(),
            seconds: clock.elapsed().as_secs_f64(),
            directory: directory.display().to_string(),
        });
        Ok(read)
    }

    fn record(&mut self, number: u32, attempt: u32, cases: &BTreeSet<String>, read: &Measured) {
        self.outcome
            .take((number, attempt), cases, &read.observations);
    }

    /// Runs `producers` into `directory`, each after a quiet machine and
    /// under the exclusive lock.
    fn producers(
        &mut self,
        producers: &[&'static ProducerSpec],
        directory: &Path,
        number: u32,
        attempt: u32,
    ) -> Result<()> {
        std::fs::create_dir_all(directory)?;
        let mut config = self.prepared.config.clone();
        config.output_dir = directory.to_path_buf();
        for producer in producers {
            let spec = labelled(producer, number, attempt);
            self.report.add_producer(&spec)?;
            self.quiet()?;
            self.lock.hold(LockMode::Exclusive, producer.tool)?;
            let result = crate::cli::run_reported(&config, &spec, options(), self.report);
            self.lock.release();
            if let Err(error) = result? {
                self.outcome
                    .notes
                    .push(format!("{} (pass {number}): {error:#}", producer.tool));
            }
        }
        Ok(())
    }

    /// Waits for a quiet machine with the lock released; exit 3 after the
    /// limit.
    fn quiet(&mut self) -> Result<()> {
        crate::fast::quiet(self.lock, self.quiet_wait)
    }

    /// Repeats once, after a quiet machine, each producer whose first pass
    /// is not believed (`Screen::crowded_reason`). The replacement is
    /// scored; if it shows the same, those cases have been seen twice.
    fn quarantine(
        &mut self,
        references: &BTreeMap<String, Reference>,
        first: &Measured,
    ) -> Result<()> {
        for (unit, control) in &first.controls {
            let Some(reason) = self.outcome.screen.crowded_reason(unit, control) else {
                continue;
            };
            eprintln!("fast: {unit}'s first pass is quarantined ({reason}); repeating it once");
            let cases: BTreeSet<String> = self
                .outcome
                .screen
                .entries
                .values()
                .filter(|e| &e.unit == unit)
                .map(|e| e.case_id.clone())
                .collect();
            let replacement = self.pass(1, 1, &cases)?;
            let mine: Vec<(String, Observation)> = of_cases(&replacement.observations, &cases)
                .cloned()
                .collect();
            let redo = Screen::judge(references, &self.prepared.definitions, &mine, &cases);
            let agreed = replacement
                .controls
                .get(unit)
                .and_then(|control| redo.crowded_reason(unit, control))
                .is_some();
            self.outcome.screen.adopt(&redo, &mine, agreed);
            if !agreed {
                self.outcome.unscore_first(&cases);
            }
            self.outcome.quarantined.push(Quarantine {
                unit: unit.clone(),
                reason,
                replacement_agreed: agreed,
            });
        }
        Ok(())
    }

    /// Provisional references for coordinates that had none, from the first
    /// pass's clean, scored observations.
    fn provisional(&mut self, machine: &str, writer: &mut RunWriter) {
        let project_id =
            crate::store::project::identify(&self.prepared.config.project_root).project_id;
        let scope = crate::fast::resolve::Scope {
            project_id: &project_id,
            machine,
            manifest: &self.prepared.project.manifest,
            floors: self.prepared.floors,
        };
        let definitions = &self.prepared.definitions;
        let new = crate::fast::resolve::provisional_from(
            &self.outcome,
            &scope,
            &|case| definitions.get(case).cloned(),
            &self.prepared.run_id,
        );
        self.outcome.pinned += new.len();
        writer.rows("pin provisional references", |store, _| {
            crate::fast::reference::pin(store, &new).map(drop)
        });
    }
}

/// A producer labelled with its pass, so each pass has its own row in the
/// run record.
fn labelled(producer: &ProducerSpec, number: u32, attempt: u32) -> ProducerSpec {
    let suffix = if attempt == 0 { "" } else { " replacement" };
    let tool: &'static str =
        Box::leak(format!("{} (pass {number}{suffix})", producer.tool).into_boxed_str());
    ProducerSpec { tool, ..*producer }
}

/// The selection a pass's producers measure: `measured`, into the pass's
/// own Criterion directory.
fn active(prepared: &Prepared, directory: &Path, measured: &BTreeSet<String>) -> Active {
    Active::from_cases(
        directory.join("criterion"),
        prepared
            .project
            .inventory
            .cases
            .iter()
            .filter(|case| measured.contains(&case.case_id))
            .map(|case| (case.case_id.as_str(), case.suite.as_deref())),
    )
}

/// What a pass's producers wrote, as observations and hash controls.
fn read_pass(directory: &Path, producers: &[&ProducerSpec], manifest: &Value) -> Result<Measured> {
    let windows = criterion_windows(&directory.join("criterion"));
    let protocol = |name: &str| -> String {
        match windows.get(name) {
            Some(seconds) if *seconds <= SHORT_WINDOW => observe::CRITERION_SHORT.into(),
            _ => observe::CRITERION_SUITE.into(),
        }
    };
    let mut measured = Measured {
        observations: Vec::new(),
        controls: BTreeMap::new(),
    };
    for producer in producers {
        let path = directory.join(producer.artifact);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let artifact: Value = serde_json::from_slice(&bytes)?;
        let rows = observe::artifact(producer.artifact, &artifact, manifest, &protocol);
        let unit = producer.tool.to_owned();
        measured
            .observations
            .extend(rows.into_iter().map(|o| (unit.clone(), o)));
        measured.controls.insert(unit, control(&path));
    }
    Ok(measured)
}

/// A case whose samples measured at most this long used the requested 2 s
/// window (within half again of it); longer, the group's own.
const SHORT_WINDOW: f64 = 3.0;

/// Measured seconds per Criterion case of a pass.
fn criterion_windows(home: &Path) -> BTreeMap<String, f64> {
    crate::frames::results::read(home, &home.join("no-frame-report.json"))
        .map(|cases| {
            cases
                .into_iter()
                .map(|(id, case)| (id, case.measured_seconds()))
                .collect()
        })
        .unwrap_or_default()
}

/// The hash control around a producer, from its sidecar.
fn control(artifact: &Path) -> (String, Option<f64>) {
    #[cfg(test)]
    if let Some(forced) = crate::frames::testing::next("SPLENS_TEST_FAST_CONTROL") {
        return (
            forced[0].as_str().unwrap_or("stable").to_owned(),
            forced[1].as_f64(),
        );
    }
    let sidecar = crate::provenance::sidecar(artifact);
    let quality = std::fs::read(sidecar)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|value| value["measurement_quality"].clone())
        .unwrap_or_default();
    (
        quality["status"].as_str().unwrap_or("unknown").to_owned(),
        quality["control_median_ratio"].as_f64(),
    )
}
