//! `splens measure frames --fast`: every selected development frame case
//! once (one launch per suite, asking for 1 s + 2 s), compared with its
//! frozen reference on this machine; only unexpected cases again; then a
//! normal `measure frames` of what is left, as a linked child run.
use super::develop::{self, Measure, Measured};
use super::observe::Observation;
use super::outcome::{self, Meta, Outcome};
use super::reference::{self, Reference, Source};
use super::Flags;
use crate::ab::schedule::Block;
use crate::artifacts::fast_screen::FullCheck;
use crate::config::LensConfig;
use crate::frames::launch::{self, Launched};
use crate::frames::measure::FramesArgs;
use crate::frames::store::{self as frame_store, FrameRunRow, LaunchRow, Position};
use crate::frames::{listing, DevCase, Executable, Listings, Windows};
use crate::machine_lock::MeasureLock;
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use turso::Value as Sql;

/// The windows a fast frames launch asks for.
const WINDOWS: Windows = Windows::Given {
    warm_up: 1.0,
    measurement: 2.0,
};

/// The full check's run and its observations by coordinate.
type Child = (String, BTreeMap<String, Observation>);

/// The definition every development case's references carry.
pub(crate) const DEFINITION: &str = "development";

/// `splens measure frames --fast`.
pub(crate) fn measure(args: &FramesArgs, flags: &Flags, arguments: Vec<String>) -> Result<()> {
    if args.require_full {
        return Err(crate::fast::refuse_full());
    }
    let config = LensConfig::load(args.config.as_deref())?;
    let manifest = crate::outcomes::load(&config.project_root).unwrap_or_default();
    let floors = super::band::Floors::read(&manifest, &flags.band_floors)?;
    let mut lock = MeasureLock::new()?;
    let (executables, listings, selection) =
        crate::frames::measure::prepare(&config, &args.request, &mut lock)?;
    let cases = selection.selected();
    let started_at = crate::provenance::timestamp();
    let run_id = crate::store::writer::new_run_id(started_at);
    println!(
        "{}",
        super::report::headline("frames", cases.len(), flags.screen_only)
    );
    let database = crate::store::resolve(
        args.database.as_deref(),
        crate::config::database(args.config.as_deref())?.as_deref(),
    )?;
    let machine = frame_store::machine_identity(&config.project_root);
    let opening = frame_store::Opening {
        run_id: &run_id,
        project_root: &config.project_root,
        project_name: &config.project_name,
        arguments,
        selection: "frames",
        kind: "partial",
        started_at,
        frame_run: FrameRunRow {
            run_id: run_id.clone(),
            purpose: "frames",
            listing_digest: listing::digest(&listings),
            windows: WINDOWS.describe(),
            statistic: crate::frames::results::STATISTIC,
            machine_identity: machine.clone(),
            seed: None,
            rounds_cap: None,
            block_seconds: None,
            threshold_floor: None,
            sides: None,
            blocks: None,
            resumed_from: None,
        },
        items: &selection.items,
        parent_run_id: None,
    };
    let store = frame_store::open(&database, &opening)?;
    let fast_row = super::store::FastRunRow {
        run_id: run_id.clone(),
        tool: "frames".into(),
        selected: cases.len() as i64,
        floors: floors.record(),
        seed: None,
        screen_only: flags.screen_only,
    };
    store.transaction(|store| super::store::begin(store, &fast_row))?;
    let screen = Screen {
        config: &config,
        executables: &executables,
        listings: &listings,
        directory: config.output_dir.join("runs").join(&run_id),
        store: &store,
        run_id: &run_id,
        machine: &machine,
        floors,
        flags,
        cases: &cases,
    };
    screen.run(&mut lock, args)
}

/// One fast frames run.
struct Screen<'a> {
    config: &'a LensConfig,
    executables: &'a [Executable],
    listings: &'a Listings,
    directory: PathBuf,
    store: &'a Store,
    run_id: &'a str,
    machine: &'a str,
    floors: super::band::Floors,
    flags: &'a Flags,
    cases: &'a [DevCase],
}

impl Screen<'_> {
    fn run(&self, lock: &mut MeasureLock, args: &FramesArgs) -> Result<()> {
        let project_id = crate::store::project::identify(&self.config.project_root).project_id;
        let definitions: BTreeMap<String, String> = self
            .cases
            .iter()
            .map(|case| (case.case_id(), DEFINITION.to_owned()))
            .collect();
        let mut outcome = Outcome::default();
        let references = self.references(&project_id, &mut outcome)?;
        let blocks = suite_blocks(self.cases);
        let mut measurer = Launcher {
            screen: self,
            lock,
            next_launch: 0,
            cooled: false,
        };
        if let Err(error) = develop::screen(
            &mut measurer,
            &blocks,
            &references,
            &definitions,
            &mut outcome,
        ) {
            outcome
                .problems
                .push(format!("the screen stopped: {error:#}"));
        }
        self.provisional(&project_id, &mut outcome)?;
        let (full_check, child) = self.full_check(args, &outcome);
        self.finish(outcome, full_check, child)
    }

    /// Current references, and for a case with none, its newest normal
    /// frames run on this machine (provisional: a frames run records no
    /// machine conditions in the store).
    fn references(
        &self,
        project_id: &str,
        outcome: &mut Outcome,
    ) -> Result<BTreeMap<String, Reference>> {
        let mut references = reference::current(self.store, project_id, self.machine)?;
        let mut new = Vec::new();
        for case in self.cases {
            let case_id = case.case_id();
            if references.values().any(|r| r.case_id == case_id) {
                continue;
            }
            match newest(self.store, self.machine, &case_id)? {
                Some((run, at, observation)) => {
                    let band = super::band::Band::new(
                        observation.value.unwrap_or(1.0),
                        observation.kind.floor(&self.floors),
                        &[],
                    );
                    let source = Source {
                        project_id,
                        definition: DEFINITION,
                        machine: self.machine,
                        run_id: Some(&run),
                        origin: "history",
                        provisional: true,
                        observed_at: at,
                        reason: "the newest frames run measuring the case (a frames run records no machine conditions in the store)".into(),
                    };
                    let reference = Reference::new(&observation, &band, &source);
                    references.insert(
                        reference::key(&reference.coordinate, DEFINITION, &reference.protocol),
                        reference.clone(),
                    );
                    new.push(reference);
                }
                None => outcome
                    .notes
                    .push(format!("{case_id}: no earlier frames run on this machine")),
            }
        }
        outcome.pinned += new.len();
        self.store
            .transaction(|store| reference::pin(store, &new).map(drop))?;
        Ok(references)
    }

    /// Provisional references for first-pass coordinates that had none.
    fn provisional(&self, project_id: &str, outcome: &mut Outcome) -> Result<()> {
        let scope = super::resolve::Scope {
            project_id,
            machine: self.machine,
            manifest: &serde_json::Value::Null,
            floors: self.floors,
        };
        let new = super::resolve::provisional_from(
            outcome,
            &scope,
            &|_| Some(DEFINITION.to_owned()),
            self.run_id,
        );
        outcome.pinned += new.len();
        self.store
            .transaction(|store| reference::pin(store, &new).map(drop))
    }

    /// The full check: a normal `measure frames` of the flagged cases, as a
    /// child run; or with `--screen-only` its command.
    fn full_check(
        &self,
        args: &FramesArgs,
        outcome: &Outcome,
    ) -> (Option<FullCheck>, Option<Child>) {
        let flagged = outcome.screen.flagged_cases();
        if flagged.is_empty() {
            return (None, None);
        }
        let ids = develop::flagged_ids(self.cases, &flagged);
        let mut words = vec!["splens measure frames".to_owned()];
        words.extend(ids.iter().map(|id| format!("--case {id}")));
        let mut check = FullCheck {
            command: words.join(" "),
            cases: flagged.iter().cloned().collect(),
            screen_only: self.flags.screen_only,
            ..FullCheck::default()
        };
        if self.flags.screen_only {
            return (Some(check), None);
        }
        let child = FramesArgs {
            config: args.config.clone(),
            database: args.database.clone(),
            request: crate::frames::select::Request {
                benches: Vec::new(),
                cases: ids,
                globs: Vec::new(),
            },
            require_full: false,
            json: false,
            parent_run_id: Some(self.run_id.to_owned()),
            fast: None,
        };
        let result = crate::frames::measure::measure(&child, Vec::new());
        check.exit_code = Some(result.as_ref().map_or_else(super::exit_code, |()| 0));
        let ran = super::store::child_run(self.store, self.run_id);
        check.run_id = ran.clone();
        let observations = ran
            .as_deref()
            .map(|run| child_observations(self.store, run))
            .unwrap_or_default();
        (Some(check), ran.map(|run| (run, observations)))
    }

    fn finish(
        &self,
        mut outcome: Outcome,
        full_check: Option<FullCheck>,
        child: Option<Child>,
    ) -> Result<()> {
        let joined = child
            .as_ref()
            .map(|(run, observations)| super::report::Child {
                run_id: run,
                observations,
            });
        let rows = super::report::rows(
            &outcome.screen,
            crate::provenance::timestamp(),
            joined.as_ref(),
        );
        if full_check
            .as_ref()
            .is_some_and(|c| !c.screen_only && c.run_id.is_none())
        {
            outcome.problems.push("the full check could not run".into());
        }
        let meta = Meta {
            tool: "frames",
            run_id: self.run_id,
            selected: self.cases.len(),
            screen_only: self.flags.screen_only,
            floors: self.floors,
            rates: Some(super::rates::for_machine(
                Some(self.store),
                self.machine,
                self.floors.criterion,
            )),
            factor_failures: None,
        };
        outcome::end_development(
            self.store,
            &self.directory,
            outcome::Screened {
                meta,
                outcome: &outcome,
                rows,
                full_check,
            },
        )
    }
}

/// One block per suite, the cases in listing order.
fn suite_blocks(cases: &[DevCase]) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    for case in cases {
        match blocks.last_mut() {
            Some(block) if block.suite == case.suite => block.cases.push(case.clone()),
            _ => blocks.push(Block {
                index: blocks.len(),
                suite: case.suite.clone(),
                cases: vec![case.clone()],
            }),
        }
    }
    blocks
}

/// Launches a block's cases under the fast protocol.
struct Launcher<'a, 'b> {
    screen: &'b Screen<'a>,
    lock: &'b mut MeasureLock,
    next_launch: i64,
    /// The first launch has cooled down after the build.
    cooled: bool,
}

impl Measure for Launcher<'_, '_> {
    fn measure(&mut self, block: &Block, pass: u32, attempt: u32) -> Result<Measured> {
        let screen = self.screen;
        let Some(executable) = screen.executables.iter().find(|e| e.suite == block.suite) else {
            anyhow::bail!("no {} executable", block.suite);
        };
        let wait = (Duration::from_secs(screen.flags.quiet_wait), None);
        crate::quiet::hold_quiet(self.lock, "measure frames --fast", wait, !self.cooled)?;
        self.cooled = true;
        let before = crate::environment::control();
        let ids = block.ids();
        let suffix = if attempt == 0 { "" } else { "-replacement" };
        let launched = launch::run(&launch::Spec {
            executable,
            ids: &ids,
            listed: screen.listings.get(&block.suite).map_or(0, Vec::len),
            windows: WINDOWS,
            directory: screen
                .directory
                .join(format!("pass-{pass}{suffix}"))
                .join(format!("{}-{}", block.suite, block.index)),
            root: &screen.config.project_root,
            timeout: Duration::from_secs_f64(
                ids.len() as f64 * WINDOWS.expected_case_seconds(&block.suite) * 5.0 + 120.0,
            ),
        });
        let after = crate::environment::control();
        self.lock.release();
        let launched = launched?;
        let control = crate::frames::control_quality(&before, &after);
        self.store(executable, &launched, block, (pass, attempt))?;
        let protocol = develop::protocol("frames", &launched);
        let unit = develop::unit(block);
        let observations = block
            .cases
            .iter()
            .flat_map(|case| {
                develop::development(case, launched.results.get(&case.id), &launched, &protocol)
            })
            .map(|observation| (unit.clone(), observation))
            .collect();
        Ok(Measured::new(observations, &control, launched.seconds))
    }
}

impl Launcher<'_, '_> {
    fn store(
        &mut self,
        executable: &Executable,
        launched: &Launched,
        block: &Block,
        (pass, attempt): (u32, u32),
    ) -> Result<()> {
        let screen = self.screen;
        let row = LaunchRow::of(
            screen.run_id,
            self.next_launch,
            Position {
                block: block.index as i64,
                round: i64::from(pass) - 1,
                attempt: i64::from(attempt),
                half: 0,
                position: 0,
                side: "measured",
            },
            executable,
            launched,
        );
        screen
            .store
            .transaction(|store| frame_store::launch(store, &row, executable, launched))?;
        self.next_launch += 1;
        Ok(())
    }
}

/// The newest normal frames run's observation of `case_id` on `machine`:
/// its run, start and the observation (median, frame budget, protocol).
fn newest(
    store: &Store,
    machine: &str,
    case_id: &str,
) -> Result<Option<(String, f64, Observation)>> {
    let rows = store.rows(
        "SELECT x.run_id, x.started_at, r.median_ns, r.over_budget, l.windows_honoured \
         FROM frame_result r JOIN frame_launch l ON l.run_id = r.run_id AND l.ordinal = r.launch \
         JOIN frame_run f ON f.run_id = r.run_id JOIN run x ON x.run_id = r.run_id \
         WHERE f.purpose = 'frames' AND f.machine_identity = ?1 AND r.case_id = ?2 \
         AND x.status = 'completed' AND l.exit_code = 0 \
         AND NOT EXISTS (SELECT 1 FROM fast_run z WHERE z.run_id = x.run_id) \
         ORDER BY x.started_at DESC LIMIT 1",
        vec![Sql::Text(machine.into()), Sql::Text(case_id.into())],
    )?;
    Ok(rows.first().and_then(|row| {
        let windows = if as_number(&row[4]) == Some(1.0) {
            "1s+2s"
        } else {
            "suite-windows"
        };
        Some((
            as_text(&row[0])?,
            as_number(&row[1])?,
            stored(case_id, &row[2..4], &format!("frames:{windows}:median")),
        ))
    }))
}

/// The full check's observations by coordinate (its suites' own windows).
fn child_observations(store: &Store, run_id: &str) -> BTreeMap<String, Observation> {
    let rows = store
        .rows(
            "SELECT r.case_id, r.median_ns, r.over_budget FROM frame_result r WHERE r.run_id = ?1",
            vec![Sql::Text(run_id.into())],
        )
        .unwrap_or_default();
    rows.iter()
        .filter_map(|row| {
            let case_id = as_text(&row[0])?;
            let observation = stored(&case_id, &row[1..3], "frames:suite-windows:median");
            Some((observation.coordinate(), observation))
        })
        .collect()
}

/// A development case's observation from a stored `frame_result`'s median
/// and frame budget (`[median_ns, over_budget]`).
fn stored(case_id: &str, row: &[Sql], protocol: &str) -> Observation {
    Observation {
        case_id: case_id.to_owned(),
        workload: None,
        metric: develop::MEDIAN.into(),
        value: as_number(&row[0]),
        limit: None,
        category: as_number(&row[1]).map(|o| if o != 0.0 { "over" } else { "within" }.into()),
        failure: None,
        protocol: protocol.to_owned(),
        kind: super::observe::Kind::Development,
    }
}
