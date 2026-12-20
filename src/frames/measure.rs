//! `splens measure frames` and `splens plan frames`: the development frame
//! cases measured once, from one build, executables run directly with
//! `--noplot` into a Criterion directory the run owns.
//!
//! A run that selects every listed case is `full` and also leaves
//! `frame_cases.json` in the output directory's root; any other is
//! `partial` and writes only `runs/<run-id>/`, as partial promise runs do.
use super::launch::{self, Launched};
use super::select::{Request, Selection};
use super::{listing, store, DevCase, Executable, Listings, Windows, NOT_EVIDENCE, SUITES};
use crate::artifacts::frame_cases::{
    ControlRecord, ExecutableRecord, FrameCaseRecord, FrameCasesArtifact, FrameLaunchRecord,
    FrameReportRecord, FrameRequest, GlobMatch, NotSelected, WindowsRecord, SCHEMA_VERSION,
};
use crate::artifacts::measure_run::LockMode;
use crate::artifacts::selection_plan::RunKind;
use crate::cli::scope::ExitStatus;
use crate::config::LensConfig;
use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A frames command as given.
pub(crate) struct FramesArgs {
    pub(crate) config: Option<PathBuf>,
    pub(crate) database: Option<PathBuf>,
    pub(crate) request: Request,
    pub(crate) require_full: bool,
    pub(crate) json: bool,
    /// The fast run whose full check this run is.
    pub(crate) parent_run_id: Option<String>,
}

/// Builds every frame suite of the project once (`cargo bench --no-run`,
/// under the shared machine lock) and hashes the executables; Cargo builds
/// into `target_dir` when one is named.
pub(crate) fn build(
    root: &Path,
    target_dir: Option<&Path>,
    lock: &mut crate::machine_lock::MeasureLock,
) -> Result<Vec<Executable>> {
    lock.hold(LockMode::Shared, "building the frame suites")?;
    let work = || {
        crate::builds::prebuild(root, &[], &SUITES);
        SUITES
            .iter()
            .map(|suite| Executable::identify(suite, crate::builds::bench(root, suite)?))
            .collect::<Result<Vec<_>>>()
    };
    let built = match target_dir {
        Some(dir) => crate::builds::with_run_builds_into(root, dir, work),
        None => crate::builds::with_run_builds(root, work),
    };
    lock.release();
    built
}

/// The project's executables, their lists and the selection.
fn prepare(
    config: &LensConfig,
    request: &Request,
    lock: &mut crate::machine_lock::MeasureLock,
) -> Result<(Vec<Executable>, Listings, Selection)> {
    let executables = build(&config.project_root, None, lock)?;
    let listings = listing::list_all(&executables, &config.project_root)?;
    let selection = super::select::resolve(&listings, request)?;
    Ok((executables, listings, selection))
}

/// `splens plan frames`: builds and lists (nothing is timed), then prints
/// the resolved cases, what each glob matched and the expected minutes.
pub(crate) fn plan(args: &FramesArgs) -> Result<()> {
    let config = LensConfig::load(args.config.as_deref())?;
    let mut lock = crate::machine_lock::MeasureLock::new()?;
    let (_, listings, selection) = prepare(&config, &args.request, &mut lock)?;
    let selected = selection.selected();
    let seconds: f64 = selected
        .iter()
        .map(|case| Windows::Suite.expected_case_seconds(&case.suite))
        .sum();
    if args.json {
        let cases: Vec<String> = selected.iter().map(DevCase::case_id).collect();
        let plan = serde_json::json!({"tool": "frames", "kind": kind_name(&selection),
            "listed": listings.values().map(Vec::len).sum::<usize>(), "selected": cases,
            "globs": selection.globs, "expected_seconds": seconds, "note": NOT_EVIDENCE});
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    print!("{}", plan_text(&listings, &selection, seconds));
    Ok(())
}

fn kind_name(selection: &Selection) -> &'static str {
    if selection.full {
        "full"
    } else {
        "partial"
    }
}

fn plan_text(listings: &Listings, selection: &Selection, seconds: f64) -> String {
    let selected = selection.selected();
    let listed: usize = listings.values().map(Vec::len).sum();
    let mut text = format!(
        "frames: {} run, {} of {listed} listed cases ({})\n",
        kind_name(selection),
        selected.len(),
        NOT_EVIDENCE
    );
    for (pattern, matched) in &selection.globs {
        text.push_str(&format!("--case-glob {pattern}: {} cases\n", matched.len()));
    }
    for case in &selected {
        text.push_str(&format!("  {}\n", case.case_id()));
    }
    text.push_str(&format!(
        "expected: {:.1} min (one launch per suite, its own windows)\n",
        seconds / 60.0
    ));
    text
}

/// `splens measure frames`.
pub(crate) fn measure(args: &FramesArgs, arguments: Vec<String>) -> Result<()> {
    let config = LensConfig::load(args.config.as_deref())?;
    let mut lock = crate::machine_lock::MeasureLock::new()?;
    let (executables, listings, selection) = prepare(&config, &args.request, &mut lock)?;
    if args.require_full && !selection.full {
        return Err(anyhow::Error::new(ExitStatus {
            code: 4,
            message: "--require-full: this selection is a partial run; nothing was measured".into(),
        }));
    }
    let started_at = crate::provenance::timestamp();
    let run_id = crate::store::writer::new_run_id(started_at);
    let directory = config.output_dir.join("runs").join(&run_id);
    let database = crate::store::resolve(
        args.database.as_deref(),
        crate::config::database(args.config.as_deref())?.as_deref(),
    )?;
    let opening = store::Opening {
        run_id: &run_id,
        project_root: &config.project_root,
        project_name: &config.project_name,
        arguments,
        selection: "frames",
        kind: kind_name(&selection),
        started_at,
        frame_run: store::FrameRunRow {
            run_id: run_id.clone(),
            purpose: "frames",
            listing_digest: listing::digest(&listings),
            windows: Windows::Suite.describe(),
            statistic: super::results::STATISTIC,
            machine_identity: store::machine_identity(&config.project_root),
            seed: None,
            rounds_cap: None,
            block_seconds: None,
            threshold_floor: None,
            sides: None,
            blocks: None,
            resumed_from: None,
        },
        items: &selection.items,
        parent_run_id: args.parent_run_id.clone(),
    };
    let opened = store::open(&database, &opening);
    let run = Run {
        config: &config,
        executables: &executables,
        listings: &listings,
        selection: &selection,
        run_id: &run_id,
        directory: &directory,
    };
    let measured = run.measure(&mut lock)?;
    let artifact = run.artifact(&measured, &args.request);
    run.write(&artifact)?;
    let stored = match &opened {
        Ok(store) => run.store(store, &measured, &artifact),
        Err(error) => Err(anyhow::anyhow!("{error:#}")),
    };
    print!("{}", text(&artifact));
    run.end(&measured, opened.as_ref().ok(), stored)
}

/// What the run measured.
struct Measured {
    launches: Vec<(Executable, Launched)>,
    control: Value,
}

struct Run<'a> {
    config: &'a LensConfig,
    executables: &'a [Executable],
    listings: &'a Listings,
    selection: &'a Selection,
    run_id: &'a str,
    directory: &'a Path,
}

impl Run<'_> {
    /// One launch per suite with selected cases, under the exclusive lock,
    /// between two readings of the hash control.
    fn measure(&self, lock: &mut crate::machine_lock::MeasureLock) -> Result<Measured> {
        let selected = self.selection.selected();
        lock.hold(LockMode::Exclusive, "measure frames")?;
        let before = crate::environment::control();
        let mut launches = Vec::new();
        for executable in self.executables {
            let ids: Vec<String> = selected
                .iter()
                .filter(|case| case.suite == executable.suite)
                .map(|case| case.id.clone())
                .collect();
            if ids.is_empty() {
                continue;
            }
            eprintln!(
                "measure frames: {} cases of {}",
                ids.len(),
                executable.suite
            );
            let spec = launch::Spec {
                executable,
                listed: self.listings.get(&executable.suite).map_or(0, Vec::len),
                ids: &ids,
                windows: Windows::Suite,
                directory: self.directory.join("launches").join(&executable.suite),
                root: &self.config.project_root,
                timeout: Duration::from_secs_f64(
                    ids.len() as f64
                        * Windows::Suite.expected_case_seconds(&executable.suite)
                        * 5.0
                        + 120.0,
                ),
            };
            launches.push((executable.clone(), launch::run(&spec)?));
        }
        let after = crate::environment::control();
        lock.release();
        Ok(Measured {
            launches,
            control: super::control_quality(&before, &after),
        })
    }

    fn artifact(&self, measured: &Measured, request: &Request) -> FrameCasesArtifact {
        FrameCasesArtifact {
            schema_version: SCHEMA_VERSION,
            purpose: "development".into(),
            note: NOT_EVIDENCE.into(),
            run_id: self.run_id.to_owned(),
            kind: if self.selection.full {
                RunKind::Full
            } else {
                RunKind::Partial
            },
            request: FrameRequest {
                benches: request.benches.clone(),
                cases: request.cases.clone(),
                case_globs: self
                    .selection
                    .globs
                    .iter()
                    .map(|(pattern, matched)| GlobMatch {
                        pattern: pattern.clone(),
                        matched: matched.clone(),
                    })
                    .collect(),
            },
            statistic: super::results::STATISTIC.into(),
            windows: WindowsRecord {
                mode: "suite".into(),
                ..WindowsRecord::default()
            },
            executables: self.executables.iter().map(executable_record).collect(),
            listed_cases: self.listings.values().map(Vec::len).sum(),
            control: control_record(&measured.control),
            launches: measured
                .launches
                .iter()
                .map(|(executable, launched)| launch_record(&executable.suite, launched))
                .collect(),
            cases: measured
                .launches
                .iter()
                .flat_map(|(executable, launched)| {
                    launched
                        .results
                        .values()
                        .map(|case| case_record(&executable.suite, case))
                })
                .collect(),
            not_selected: self
                .selection
                .items
                .iter()
                .filter(|item| !item.selected)
                .map(|item| NotSelected {
                    case_id: item.case.case_id(),
                    reason: item.reason.clone(),
                })
                .collect(),
        }
    }

    /// Writes `frame_cases.json` into the run's directory, and into the
    /// output directory's root for a full run.
    fn write(&self, artifact: &FrameCasesArtifact) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(artifact)?;
        std::fs::create_dir_all(self.directory)?;
        std::fs::write(self.directory.join("frame_cases.json"), &bytes)?;
        if self.selection.full {
            std::fs::write(self.config.output_dir.join("frame_cases.json"), &bytes)?;
        }
        Ok(())
    }

    fn store(
        &self,
        store: &crate::store::Store,
        measured: &Measured,
        artifact: &FrameCasesArtifact,
    ) -> Result<()> {
        store.transaction(|store| {
            for (ordinal, (executable, launched)) in measured.launches.iter().enumerate() {
                let row = store::LaunchRow {
                    run_id: self.run_id,
                    ordinal: ordinal as i64,
                    position: store::Position {
                        block: 0,
                        round: 0,
                        attempt: 0,
                        half: 0,
                        position: ordinal as i64,
                        side: "measured",
                    },
                    suite: &executable.suite,
                    executable_sha256: &executable.sha256,
                    arguments: serde_json::json!(launched.arguments),
                    started_at: launched.started_at,
                    seconds: launched.seconds,
                    exit_code: launched.exit_code,
                    timed_out: launched.timed_out,
                    windows_honoured: launched.windows_honoured,
                    carried_from: None,
                };
                store::launch(store, &row, executable, launched)?;
            }
            crate::store::record::file(
                store,
                self.run_id,
                "frame_cases.json",
                "artifact",
                &serde_json::to_vec_pretty(artifact)?,
            )
        })
    }

    /// Finishes the run in the store and decides the exit status: 1 when a
    /// launch failed, 3 when what it produced differs from the selection or
    /// the control around it was noisy, 0 otherwise.
    fn end(
        &self,
        measured: &Measured,
        store: Option<&crate::store::Store>,
        stored: Result<()>,
    ) -> Result<()> {
        let failed: Vec<String> = measured
            .launches
            .iter()
            .filter(|(_, launched)| launched.exit_code != Some(0) || launched.timed_out)
            .filter_map(|(executable, launched)| {
                launched
                    .problem()
                    .map(|p| format!("{}: {p}", executable.suite))
            })
            .collect();
        let unusable: Vec<String> = measured
            .launches
            .iter()
            .filter_map(|(executable, launched)| {
                launched
                    .problem()
                    .map(|p| format!("{}: {p}", executable.suite))
            })
            .chain(noisy(&measured.control))
            .collect();
        let status = if failed.is_empty() {
            "completed"
        } else {
            "failed"
        };
        if let Some(store) = store {
            store::finish(store, self.run_id, status, failed.first().cloned());
        }
        println!("Run directory: {}", self.directory.display());
        if !self.selection.full {
            println!(
                "PARTIAL: {} of {} listed cases run",
                self.selection.selected().len(),
                self.selection.items.len()
            );
        }
        finish_status(&failed, &unusable, stored)
    }
}

fn noisy(control: &Value) -> Option<String> {
    (control["status"] == "noisy").then(|| {
        format!(
            "the hash control around the launches was noisy (median ratio {})",
            control["control_median_ratio"]
        )
    })
}

fn finish_status(failed: &[String], unusable: &[String], stored: Result<()>) -> Result<()> {
    if let Err(error) = stored {
        eprintln!("error: the run store was not written: {error:#}");
        if failed.is_empty() && unusable.is_empty() {
            anyhow::bail!("the run store was not written");
        }
    }
    if !failed.is_empty() {
        anyhow::bail!("measure frames failed:\n- {}", failed.join("\n- "));
    }
    if !unusable.is_empty() {
        return Err(anyhow::Error::new(ExitStatus {
            code: 3,
            message: format!(
                "the measurement is not usable:\n- {}",
                unusable.join("\n- ")
            ),
        }));
    }
    Ok(())
}

fn executable_record(executable: &Executable) -> ExecutableRecord {
    ExecutableRecord {
        suite: executable.suite.clone(),
        path: executable.path.display().to_string(),
        sha256: executable.sha256.clone(),
        length_bytes: executable.length,
    }
}

fn control_record(control: &Value) -> ControlRecord {
    ControlRecord {
        status: control["status"].as_str().unwrap_or("unknown").to_owned(),
        median_ratio: control["control_median_ratio"].as_f64(),
    }
}

fn launch_record(suite: &str, launched: &Launched) -> FrameLaunchRecord {
    FrameLaunchRecord {
        suite: suite.to_owned(),
        arguments: launched.arguments.clone(),
        seconds: launched.seconds,
        exit_code: launched.exit_code,
        timed_out: launched.timed_out,
        windows_honoured: launched.windows_honoured,
        problem: launched.problem(),
    }
}

fn case_record(suite: &str, case: &super::results::CaseResult) -> FrameCaseRecord {
    FrameCaseRecord {
        case_id: DevCase::new(suite, &case.id).case_id(),
        suite: suite.to_owned(),
        criterion_id: case.id.clone(),
        sample_count: case.times_ns.len(),
        median_ns: case.statistic(),
        criterion_mean_ns: case.mean_ns,
        frames: case.frames.as_ref().map(|frames| FrameReportRecord {
            frame_count: frames.frame_count,
            p50_ms: frames.p50_ms,
            p95_ms: frames.p95_ms,
            p99_ms: frames.p99_ms,
            max_ms: frames.max_ms,
            over_budget: frames.over_budget,
            markdown: frames.markdown,
            markdown_work_zero: frames.markdown_work_zero,
        }),
    }
}

/// The run's table for people: one line per measured case.
fn text(artifact: &FrameCasesArtifact) -> String {
    let mut text = format!(
        "measure frames ({}): {} cases measured, {} listed; control {}\n",
        NOT_EVIDENCE,
        artifact.cases.len(),
        artifact.listed_cases,
        artifact.control.status
    );
    for case in &artifact.cases {
        let frames = case.frames.as_ref().map_or_else(String::new, |f| {
            format!(
                "  frames {} p50 {:.3} ms p99 {:.3} ms",
                f.frame_count,
                f.p50_ms.unwrap_or(f64::NAN),
                f.p99_ms.unwrap_or(f64::NAN)
            )
        });
        text.push_str(&format!(
            "{:<64} {:>12.1} ns{frames}\n",
            case.case_id, case.median_ns
        ));
    }
    text
}
