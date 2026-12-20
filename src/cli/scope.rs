//! Where a `measure` run writes and what it selected.
//!
//! A full run writes the output directory's root files as before and keeps
//! a copy of everything it wrote in `runs/<run-id>/`. A partial run writes
//! only `runs/<run-id>/`: it never writes or removes a root file, so no
//! reader of the root files can take a subset for the whole.
use super::{plan, selected_producers, MeasureOptions, ProducerSpec};
use crate::artifacts::selection_plan::{RunKind, RunScope, SelectionRequest};
use crate::config::LensConfig;
use crate::selection::active::{Active, ReviewScope};
use crate::selection::{Project, Selected};
use crate::store::writer::Planned;
use anyhow::Result;
use std::path::{Path, PathBuf};

/// The run's directory under the output directory.
pub(super) const RUNS: &str = "runs";

/// A run that must end with a particular exit status (3 or 4), after it
/// has said why.
#[derive(Debug)]
pub(crate) struct ExitStatus {
    pub(crate) code: i32,
    pub(crate) message: String,
}

impl std::fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExitStatus {}

/// Ends the process with the status a usage error (2) or an [`ExitStatus`]
/// asks for; any other error is returned (status 1).
pub(crate) fn exit_on_status(result: Result<()>) -> Result<()> {
    let result = plan::exit_on_usage(result);
    if let Err(error) = &result {
        if let Some(status) = error.downcast_ref::<ExitStatus>() {
            if !status.message.is_empty() {
                eprintln!("error: {}", status.message);
            }
            std::process::exit(status.code);
        }
    }
    result
}

/// A run's id, kind, producers and where it writes.
pub(super) struct Place {
    pub(super) run_id: String,
    pub(super) kind: RunKind,
    pub(super) tool: String,
    /// The configuration producers use: the output directory is the run's
    /// own for a partial run.
    pub(super) config: LensConfig,
    /// The configuration as given: the output directory's root.
    pub(super) root: LensConfig,
    /// The run's own directory.
    pub(super) directory: PathBuf,
    pub(super) producers: Vec<&'static ProducerSpec>,
    pub(super) selected: Option<Selected>,
    pub(super) project: Option<Project>,
    pub(super) request: SelectionRequest,
    /// The fast run whose full check this run is.
    pub(super) parent_run_id: Option<String>,
}

/// Resolves the run's selection before anything is built: usage errors
/// exit 2, and `--require-full` on a partial selection exits 4 here.
pub(super) fn prepare(
    tool: &str,
    config: &LensConfig,
    options: &MeasureOptions,
    request: SelectionRequest,
    require_full: bool,
) -> Result<Place> {
    let (project, selected) = resolved(tool, config, options, &request)?;
    let kind = selected.as_ref().map_or(
        if request.scenarios.is_empty() {
            RunKind::Full
        } else {
            RunKind::Partial
        },
        |selected| selected.plan.kind,
    );
    if require_full && kind == RunKind::Partial {
        return Err(anyhow::Error::new(ExitStatus {
            code: 4,
            message: "--require-full: this selection is a partial run; nothing was measured".into(),
        }));
    }
    let run_id = crate::store::writer::new_run_id(crate::provenance::timestamp());
    let directory = config.output_dir.join(RUNS).join(&run_id);
    let mut run_config = config.clone();
    if kind == RunKind::Partial {
        run_config.output_dir = directory.clone();
    }
    let all = selected_producers(tool);
    let producers = match &selected {
        Some(selected) => selected.running.iter().map(|index| all[*index]).collect(),
        None => all,
    };
    Ok(Place {
        run_id,
        kind,
        tool: tool.to_owned(),
        config: run_config,
        root: config.clone(),
        directory,
        producers,
        selected,
        project,
        request,
        parent_run_id: None,
    })
}

/// The run's selection, resolved from the project's inventory; none for a
/// project without one and no selection flags (it runs as before).
fn resolved(
    tool: &str,
    config: &LensConfig,
    options: &MeasureOptions,
    request: &SelectionRequest,
) -> Result<(Option<Project>, Option<Selected>)> {
    let inventory = config
        .project_root
        .join("benches/measurement_manifest.json")
        .is_file();
    if inventory || crate::selection::resolve::filtered(request) {
        let (project, _, selected) = plan::resolve(tool, config, options, request)?;
        return Ok((Some(project), Some(selected)));
    }
    super::validate_measure_options(&selected_producers(tool), options)
        .map_err(|error| crate::selection::usage(error.to_string()))?;
    Ok((None, None))
}

impl Place {
    pub(super) fn kind_name(&self) -> &'static str {
        match self.kind {
            RunKind::Full => "full",
            RunKind::Partial => "partial",
        }
    }

    /// The scope `measure_run.json` records.
    pub(super) fn scope(&self) -> RunScope {
        let plan = self.selected.as_ref().map(|selected| &selected.plan);
        RunScope {
            run_id: self.run_id.clone(),
            tool: self.tool.clone(),
            kind: self.kind,
            plan_digest: plan.map(|plan| plan.digest.clone()),
            inventory_id: plan.map(|plan| plan.inventory_id.clone()),
            gates_run: plan.map_or(0, |plan| plan.gates_run),
            gates_total: plan.map_or(0, |plan| plan.gates_total),
            carried: 0,
            evaluated_promises: self
                .selected
                .as_ref()
                .map(|selected| selected.resolution.evaluated.iter().cloned().collect())
                .unwrap_or_default(),
            request: self.request.clone(),
            directory: format!("{RUNS}/{}", self.run_id),
        }
    }

    /// What the run's review may claim, when the run resolved a selection.
    pub(super) fn review_scope(&self) -> Option<ReviewScope> {
        let selected = self.selected.as_ref()?;
        Some(ReviewScope {
            scope: self.scope(),
            not_run: selected
                .plan
                .gates
                .iter()
                .filter(|gate| !gate.run)
                .map(|gate| gate.id.clone())
                .collect(),
            baseline: Some(crate::baselines::default_path(&self.root)),
        })
    }

    /// The run's id and resolved selection, for the run store.
    pub(super) fn planned(&self) -> Planned {
        Planned {
            run_id: self.run_id.clone(),
            kind: self.kind_name(),
            digest: self
                .selected
                .as_ref()
                .map(|selected| selected.plan.digest.clone()),
            dispositions: self
                .selected
                .as_ref()
                .map(|selected| selected.resolution.dispositions.clone()),
            parent_run_id: self.parent_run_id.clone(),
        }
    }

    /// What a partial run's producers measure; nothing for a full run.
    pub(super) fn active(&self) -> Option<Active> {
        if self.kind != RunKind::Partial {
            return None;
        }
        let (Some(selected), Some(project)) = (&self.selected, &self.project) else {
            return None;
        };
        let measured = selected.resolution.measured();
        Some(Active::from_cases(
            self.directory.join("criterion"),
            project
                .inventory
                .cases
                .iter()
                .filter(|case| measured.contains(case.case_id.as_str()))
                .map(|case| (case.case_id.as_str(), case.suite.as_deref())),
        ))
    }

    /// Ends a run. A partial run reports why it ends as it does, then its
    /// gate count as its last line of output, and exits with its outcomes'
    /// status (1 when it ended before them); a full run ends as before.
    pub(super) fn finish(
        &self,
        result: Result<()>,
        partial: Option<&crate::artifacts::partial_outcomes::PartialOutcomes>,
    ) -> Result<()> {
        let Some(line) = self.partial_line() else {
            return result;
        };
        if let Err(error) = &result {
            eprintln!("error: {error:#}");
        }
        let code = match partial {
            Some(outcomes) => {
                for reason in &outcomes.status.reasons {
                    eprintln!("{reason}");
                }
                outcomes.status.exit_code
            }
            None => i32::from(result.is_err()),
        };
        println!("Run directory: {}", self.directory.display());
        println!("{line}");
        if code == 0 {
            return Ok(());
        }
        Err(anyhow::Error::new(ExitStatus {
            code,
            message: String::new(),
        }))
    }

    /// `PARTIAL: n of m gates run`, a partial run's last line of output.
    pub(super) fn partial_line(&self) -> Option<String> {
        (self.kind == RunKind::Partial).then(|| {
            let scope = self.scope();
            format!(
                "PARTIAL: {} of {} gates run",
                scope.gates_run, scope.gates_total
            )
        })
    }

    /// Copies what a full run wrote into its own directory: every
    /// producer's artifact and sidecar, the review's Markdown outcomes and
    /// the run record.
    pub(super) fn keep_full_run(&self) -> Result<()> {
        if self.kind != RunKind::Full {
            return Ok(());
        }
        std::fs::create_dir_all(&self.directory)?;
        let output = &self.config.output_dir;
        let mut names = vec!["measure_run.json".to_owned()];
        for producer in &self.producers {
            if producer.tool == "performance-review" {
                names.push("promise-outcomes.md".to_owned());
            }
            names.push(producer.artifact.to_owned());
            names.push(format!("{}.provenance.json", producer.artifact));
        }
        for name in names {
            copy_if_present(&output.join(&name), &self.directory.join(&name))?;
        }
        Ok(())
    }
}

fn copy_if_present(from: &Path, to: &Path) -> Result<()> {
    match std::fs::copy(from, to) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
