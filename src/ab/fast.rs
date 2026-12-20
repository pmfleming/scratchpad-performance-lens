//! `splens ab --fast`: per block one seeded AB or BA pair (two launches,
//! not four), the log ratio candidate/base of each case against a band
//! centred on 1; a block whose control moved or whose cases crowd one side
//! repeated once; the unexpected cases again, their order mirrored, then a
//! third in an independently drawn order; what stays changed or unresolved
//! gets a fresh full-window ABBA round (`--rounds 1`) as a linked child run.
use super::run::Setup;
use super::schedule::{self, Block, Order};
use super::sides::Side;
use super::AbArgs;
use crate::artifacts::fast_screen::{ChildResult, FastRow, FullCheck};
use crate::fast::band::{Band, Floors};
use crate::fast::develop::{self, Measure, Measured};
use crate::fast::observe::{Failure, Kind, Observation, STATUS};
use crate::fast::outcome::{self, Meta, Outcome};
use crate::fast::reference::{self, Reference, Source};
use crate::frames::launch::{self, Launched};
use crate::frames::store::{self as frame_store, LaunchRow, Position};
use crate::frames::{DevCase, Windows};
use crate::machine_lock::MeasureLock;
use crate::store::{as_text, Store};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use turso::Value as Sql;

/// The protocol of every A/B pair: candidate over base under one window
/// setting for both sides.
const PROTOCOL: &str = "ab:pair:median";

/// `splens ab --fast`.
pub(super) fn run(args: &AbArgs, arguments: Vec<String>) -> Result<()> {
    if args.resume.is_some() {
        return Err(crate::selection::usage(
            "--fast cannot resume: a fast screen is short; run it again",
        ));
    }
    let mut lock = MeasureLock::new()?;
    let database = super::run::database(args)?;
    let store = Store::open(&database)?;
    let setup = super::run::setup(args, &database, Some(&store), &mut lock)?;
    let manifest = crate::outcomes::load(&setup.config.project_root).unwrap_or_default();
    let floors = Floors::read(&manifest, &args.band_floors)?;
    let started_at = crate::provenance::timestamp();
    let run_id = crate::store::writer::new_run_id(started_at);
    println!(
        "{}",
        crate::fast::report::headline("ab", setup.compared.len(), args.screen_only)
    );
    super::run::begin(
        &store,
        &setup,
        args,
        &run_id,
        None,
        arguments.clone(),
        started_at,
    )?;
    let row = crate::fast::store::FastRunRow {
        run_id: run_id.clone(),
        tool: "ab".into(),
        selected: setup.compared.len() as i64,
        floors: floors.record(),
        seed: Some(setup.seed as i64),
        screen_only: args.screen_only,
    };
    store.transaction(|store| crate::fast::store::begin(store, &row))?;
    let screen = Screen {
        directory: setup.config.output_dir.join("runs").join(&run_id),
        setup: &setup,
        store: &store,
        run_id: &run_id,
        floors,
        args,
    };
    screen.run(&mut lock, arguments)
}

struct Screen<'a> {
    setup: &'a Setup,
    store: &'a Store,
    run_id: &'a str,
    directory: PathBuf,
    floors: Floors,
    args: &'a AbArgs,
}

impl Screen<'_> {
    fn run(&self, lock: &mut MeasureLock, arguments: Vec<String>) -> Result<()> {
        let definitions: BTreeMap<String, String> = self
            .setup
            .compared
            .iter()
            .map(|case| (case.case_id(), crate::fast::frames::DEFINITION.to_owned()))
            .collect();
        let references = self.references()?;
        let mut outcome = Outcome::default();
        let mut pairs = Pairs {
            screen: self,
            lock,
            next_launch: 0,
            windows: BTreeMap::new(),
            cooled: false,
        };
        if let Err(error) = develop::screen(
            &mut pairs,
            &self.setup.blocks,
            &references,
            &definitions,
            &mut outcome,
        ) {
            outcome
                .problems
                .push(format!("the screen stopped: {error:#}"));
        }
        outcome.notes.extend(pairs.window_notes());
        let (full_check, verdicts) = self.full_check(&outcome, arguments);
        self.finish(outcome, full_check, &verdicts)
    }

    /// Every compared case's references: its pair centred on 1, with a band
    /// widened by its first A-against-A pairs on this machine when there
    /// are at least eight, and a status without failure. Not stored: an
    /// A/B pair needs no history.
    fn references(&self) -> Result<BTreeMap<String, Reference>> {
        let logs = crate::fast::rates::aa_first_pairs(self.store, &self.setup.machine_identity);
        let mut references = BTreeMap::new();
        for case in &self.setup.compared {
            for observation in [pair(case, Some(1.0)), status(case, None)] {
                let empty = Vec::new();
                let band = Band::new(
                    1.0,
                    Kind::Pair.floor(&self.floors),
                    logs.get(&case.case_id()).unwrap_or(&empty),
                );
                let source = Source {
                    project_id: "",
                    definition: crate::fast::frames::DEFINITION,
                    machine: &self.setup.machine_identity,
                    run_id: None,
                    origin: "history",
                    provisional: false,
                    observed_at: crate::provenance::timestamp(),
                    reason: "an A/B pair is centred on 1".into(),
                };
                let mut reference = Reference::new(&observation, &band, &source);
                reference.origin = "centre".into();
                reference.reference_id = String::new();
                references.insert(
                    reference::key(
                        &reference.coordinate,
                        crate::fast::frames::DEFINITION,
                        PROTOCOL,
                    ),
                    reference,
                );
            }
        }
        Ok(references)
    }

    /// A fresh full-window ABBA round of the flagged cases, as a child run;
    /// or with `--screen-only` its command. Its verdicts by case.
    fn full_check(
        &self,
        outcome: &Outcome,
        arguments: Vec<String>,
    ) -> (Option<FullCheck>, BTreeMap<String, String>) {
        let flagged = outcome.screen.flagged_cases();
        if flagged.is_empty() {
            return (None, BTreeMap::new());
        }
        let ids = develop::flagged_ids(&self.setup.compared, &flagged);
        let mut words = vec!["splens ab".to_owned()];
        words.extend(ids.iter().map(|id| format!("--case {id}")));
        words.push("--full-windows --rounds 1 (and the same sides)".into());
        let mut check = FullCheck {
            command: words.join(" "),
            cases: flagged.iter().cloned().collect(),
            screen_only: self.args.screen_only,
            ..FullCheck::default()
        };
        if self.args.screen_only {
            return (Some(check), BTreeMap::new());
        }
        let child = AbArgs {
            cases: ids,
            benches: Vec::new(),
            case_globs: Vec::new(),
            seed: None,
            rounds_cap: 1,
            full_windows: true,
            resume: None,
            json: false,
            fast: false,
            screen_only: false,
            parent_run_id: Some(self.run_id.to_owned()),
            ..self.args.clone()
        };
        let result = super::run::run(&child, arguments);
        check.exit_code = Some(result.as_ref().map_or_else(crate::fast::exit_code, |()| 0));
        let ran = crate::fast::store::child_run(self.store, self.run_id);
        let verdicts = ran
            .as_deref()
            .map(|run| child_verdicts(self.store, run))
            .unwrap_or_default();
        check.run_id = ran;
        (Some(check), verdicts)
    }

    fn finish(
        &self,
        mut outcome: Outcome,
        full_check: Option<FullCheck>,
        verdicts: &BTreeMap<String, String>,
    ) -> Result<()> {
        let mut rows =
            crate::fast::report::rows(&outcome.screen, crate::provenance::timestamp(), None);
        if let Some(run) = full_check.as_ref().and_then(|c| c.run_id.as_deref()) {
            for row in rows.iter_mut().filter(|row| row.word != "expected") {
                join(row, verdicts.get(&row.case_id), run);
            }
        } else if full_check.as_ref().is_some_and(|c| !c.screen_only) {
            outcome.problems.push("the full check could not run".into());
        }
        let meta = Meta {
            tool: "ab",
            run_id: self.run_id,
            selected: self.setup.compared.len(),
            screen_only: self.args.screen_only,
            floors: self.floors,
            rates: Some(crate::fast::rates::for_machine(
                Some(self.store),
                &self.setup.machine_identity,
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

/// What the full check's paired verdict says about a flagged row: the same
/// side confirms, `same` clears, anything else is incomparable; a failure
/// is confirmed by a `failed` verdict.
fn join(row: &mut FastRow, verdict: Option<&String>, run_id: &str) {
    let verdict = verdict.map_or("missing", String::as_str);
    let says = match (row.word.as_str(), row.side.as_deref(), verdict) {
        ("new_failure", _, "failed") => "confirms",
        ("new_failure", _, _) => "clears",
        (_, Some(side), seen) if side == seen => "confirms",
        (_, _, "same") => "clears",
        _ => "incomparable",
    };
    row.child = Some(ChildResult {
        run_id: run_id.to_owned(),
        value: None,
        category: None,
        verdict: says.into(),
        detail: format!("paired verdict {verdict}"),
    });
}

/// The pair observation of `case`.
fn pair(case: &DevCase, ratio: Option<f64>) -> Observation {
    Observation {
        case_id: case.case_id(),
        workload: None,
        metric: develop::RATIO.into(),
        value: ratio,
        limit: None,
        category: None,
        failure: None,
        protocol: PROTOCOL.into(),
        kind: Kind::Pair,
    }
}

fn status(case: &DevCase, failure: Option<Failure>) -> Observation {
    Observation {
        metric: STATUS.into(),
        value: None,
        failure,
        ..pair(case, None)
    }
}

/// Measures a block as one AB or BA pair.
struct Pairs<'a, 'b> {
    screen: &'b Screen<'a>,
    lock: &'b mut MeasureLock,
    next_launch: i64,
    /// Suites switched to their own windows because one side did not use
    /// the requested ones.
    windows: BTreeMap<String, Windows>,
    /// The first pair has cooled down after the builds.
    cooled: bool,
}

impl Pairs<'_, '_> {
    /// Base first in this pass: pass 1 from the seed, pass 2 its mirror,
    /// pass 3 drawn independently.
    fn base_first(&self, block: &Block, pass: u32) -> bool {
        let seed = self.screen.setup.seed;
        match pass {
            2 => schedule::order(seed, block.index, 0) != Order::Abba,
            3 => schedule::order(seed, block.index, 2) == Order::Abba,
            _ => schedule::order(seed, block.index, 0) == Order::Abba,
        }
    }

    fn windows(&self, suite: &str) -> Windows {
        self.windows
            .get(suite)
            .copied()
            .unwrap_or(self.screen.setup.windows)
    }

    fn window_notes(&self) -> Vec<String> {
        self.windows
            .keys()
            .map(|suite| format!("{suite}: one side did not use the requested windows; both ran at the suite's own"))
            .collect()
    }

    fn launch(&self, block: &Block, side: &Side, label: &str) -> Result<Launched> {
        let setup = self.screen.setup;
        let Some(executable) = side.executable(&block.suite) else {
            anyhow::bail!("the {} side has no {} executable", side.label, block.suite);
        };
        let windows = self.windows(&block.suite);
        let ids = block.ids();
        launch::run(&launch::Spec {
            executable,
            ids: &ids,
            listed: setup.listings[usize::from(side.label != "base")]
                .get(&block.suite)
                .map_or(0, Vec::len),
            windows,
            directory: self.screen.directory.join("pairs").join(label),
            root: &setup.config.project_root,
            timeout: Duration::from_secs_f64(
                ids.len() as f64 * windows.expected_case_seconds(&block.suite) * 5.0 + 120.0,
            ),
        })
    }

    /// The two launches of a pair, in order, with the control around them.
    fn two(
        &mut self,
        block: &Block,
        pass: u32,
        attempt: u32,
    ) -> Result<([(bool, Launched); 2], serde_json::Value)> {
        let setup = self.screen.setup;
        let base_first = self.base_first(block, pass);
        let wait = (
            Duration::from_secs(self.screen.args.quiet_wait),
            self.screen.args.io_pressure_limit,
        );
        crate::quiet::hold_quiet(self.lock, "ab --fast pair", wait, !self.cooled)?;
        self.cooled = true;
        let before = crate::environment::control();
        let mut launched = Vec::new();
        for (position, is_base) in [base_first, !base_first].into_iter().enumerate() {
            let side = setup.side(is_base);
            let label = block.label(&format!("p{pass}-a{attempt}"), position, &side.label);
            launched.push((is_base, self.launch(block, side, &label)?));
        }
        let after = crate::environment::control();
        self.lock.release();
        let control = crate::frames::control_quality(&before, &after);
        let second = launched.pop().unwrap_or_else(|| unreachable!());
        let first = launched.pop().unwrap_or_else(|| unreachable!());
        Ok(([first, second], control))
    }

    fn store(
        &mut self,
        block: &Block,
        (pass, attempt): (u32, u32),
        pair: &[(bool, Launched); 2],
    ) -> Result<()> {
        let screen = self.screen;
        let mut next = self.next_launch;
        screen.store.transaction(|store| {
            for (position, (is_base, launched)) in pair.iter().enumerate() {
                let side = screen.setup.side(*is_base);
                let Some(executable) = side.executable(&block.suite) else {
                    continue;
                };
                let row = LaunchRow::of(
                    screen.run_id,
                    next,
                    Position {
                        block: block.index as i64,
                        round: i64::from(pass) - 1,
                        attempt: i64::from(attempt),
                        half: 0,
                        position: position as i64,
                        side: if *is_base { "base" } else { "candidate" },
                    },
                    executable,
                    launched,
                );
                frame_store::launch(store, &row, executable, launched)?;
                next += 1;
            }
            Ok(())
        })?;
        self.next_launch = next;
        Ok(())
    }
}

impl Measure for Pairs<'_, '_> {
    fn measure(&mut self, block: &Block, pass: u32, attempt: u32) -> Result<Measured> {
        let (mut pair_launches, mut control) = self.two(block, pass, attempt)?;
        let honoured = |l: &Launched| l.windows_honoured.unwrap_or(false);
        if honoured(&pair_launches[0].1) != honoured(&pair_launches[1].1) {
            // One side used the short windows, the other its own: not a
            // comparison. Both run at the suite's own from now on.
            self.store(block, (pass, attempt), &pair_launches)?;
            self.windows.insert(block.suite.clone(), Windows::Suite);
            (pair_launches, control) = self.two(block, pass, attempt)?;
        }
        self.store(block, (pass, attempt), &pair_launches)?;
        let seconds = pair_launches.iter().map(|(_, l)| l.seconds).sum();
        let (base, candidate) = if pair_launches[0].0 {
            (&pair_launches[0].1, &pair_launches[1].1)
        } else {
            (&pair_launches[1].1, &pair_launches[0].1)
        };
        let unit = develop::unit(block);
        let observations = block
            .cases
            .iter()
            .flat_map(|case| pair_observations(case, base, candidate))
            .map(|observation| (unit.clone(), observation))
            .collect();
        Ok(Measured::new(observations, &control, seconds))
    }
}

/// A case's pair ratio and status from its two launches.
fn pair_observations(case: &DevCase, base: &Launched, candidate: &Launched) -> Vec<Observation> {
    let sides = [base, candidate].map(|launched| {
        develop::development(case, launched.results.get(&case.id), launched, PROTOCOL)
    });
    let value = |side: &[Observation]| side.first().and_then(|o| o.value);
    let ratio = value(&sides[0])
        .zip(value(&sides[1]))
        .map(|(b, c)| c / b)
        .filter(|r| r.is_finite());
    let failure = sides
        .iter()
        .find_map(|side| side.get(1).and_then(|status| status.failure.clone()));
    vec![pair(case, ratio), status(case, failure)]
}

/// The child's paired verdict per case.
fn child_verdicts(store: &Store, run_id: &str) -> BTreeMap<String, String> {
    store
        .rows(
            "SELECT case_id, verdict FROM ab_verdict WHERE run_id = ?1",
            vec![Sql::Text(run_id.into())],
        )
        .unwrap_or_default()
        .iter()
        .filter_map(|row| Some((as_text(&row[0])?, as_text(&row[1])?)))
        .collect()
}
