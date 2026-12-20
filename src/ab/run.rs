//! One `splens ab` run: resolve both sides and the selection, plan the
//! blocks, then run rounds of blocks until every case is decided or has
//! had its rounds, committing each block when it ends.
use super::resume::{self, Carry};
use super::samples::{rounds_by_case, undecided};
use super::schedule::{self, Block, Order};
use super::sides::{self, Checkouts, Side};
use super::{history, quiet, report, AbArgs};
use crate::artifacts::measure_run::LockMode;
use crate::cli::scope::ExitStatus;
use crate::config::LensConfig;
use crate::frames::launch::{self, Launched};
use crate::frames::select::{self, Selection};
use crate::frames::store::{self as frame_store, FrameRunRow, LaunchRow, Position};
use crate::frames::{listing, DevCase, Listings, Windows};
use crate::machine_lock::MeasureLock;
use crate::store::Store;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often a wait for a quiet machine reads it again.
const POLL: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(10)
};

/// The default windows of an A/B launch: 1 s warm-up, 2 s measurement.
const WINDOWS: Windows = Windows::Given {
    warm_up: 1.0,
    measurement: 2.0,
};

/// Everything decided before anything is timed.
pub(super) struct Setup {
    pub(super) config: LensConfig,
    pub(super) base: Side,
    pub(super) candidate: Side,
    pub(super) listings: [Listings; 2],
    pub(super) request: select::Request,
    pub(super) selection: Selection,
    /// Selected and listed by both sides, in listing order.
    pub(super) compared: Vec<DevCase>,
    /// Selected but listed by one side only, with that side.
    pub(super) missing: Vec<(DevCase, String)>,
    pub(super) windows: Windows,
    pub(super) seed: u64,
    pub(super) blocks: Vec<Block>,
    pub(super) case_seconds: BTreeMap<String, f64>,
    pub(super) machine_identity: String,
}

impl Setup {
    pub(super) fn sides_record(&self) -> Value {
        json!({"base": self.base.record(), "candidate": self.candidate.record()})
    }

    /// Expected seconds of one round: four launches of every case.
    pub(super) fn round_seconds(&self) -> f64 {
        self.blocks
            .iter()
            .flat_map(|block| &block.cases)
            .map(|case| 4.0 * self.case_seconds.get(&case.suite).copied().unwrap_or(6.5))
            .sum()
    }
}

/// Resolves both sides, lists and selects, and plans the blocks.
fn setup(
    args: &AbArgs,
    database: &Path,
    store: Option<&Store>,
    lock: &mut MeasureLock,
) -> Result<Setup> {
    let config = LensConfig::load(args.config.as_deref())?;
    let checkouts = Checkouts {
        directory: args.checkouts.clone().unwrap_or_else(|| {
            database
                .parent()
                .map_or_else(|| PathBuf::from("checkouts"), |dir| dir.join("checkouts"))
        }),
    };
    let root = config.project_root.clone();
    let base = sides::resolve("base", &args.side(true), &root, &checkouts, lock)?;
    let candidate = sides::resolve("candidate", &args.side(false), &root, &checkouts, lock)?;
    let listings = [
        listing::list_all(&base.executables, &root)?,
        listing::list_all(&candidate.executables, &root)?,
    ];
    let request = args.request();
    let selection = select::resolve(&union(&listings), &request)?;
    let (compared, missing) = split(&selection, &listings);
    let windows = if args.full_windows {
        Windows::Suite
    } else {
        WINDOWS
    };
    let seed = args
        .seed
        .or_else(|| {
            store
                .zip(args.resume.as_deref())
                .and_then(|(s, run)| resume::seed(s, run))
        })
        .unwrap_or_else(schedule::fresh_seed);
    let case_seconds = case_seconds(store, &base, windows);
    let planned = schedule::blocks(&compared, args.block_seconds, &|case| {
        case_seconds.get(&case.suite).copied().unwrap_or(6.5)
    });
    // A resumed run keeps the interrupted run's blocks, so its complete
    // blocks can be carried whatever the history now says.
    let blocks = store
        .zip(args.resume.as_deref())
        .and_then(|(store, run)| resume::blocks(store, run))
        .filter(|old| same_cases(old, &compared))
        .unwrap_or(planned);
    Ok(Setup {
        machine_identity: frame_store::machine_identity(&root),
        config,
        base,
        candidate,
        listings,
        request,
        selection,
        compared,
        missing,
        windows,
        seed,
        blocks,
        case_seconds,
    })
}

/// Every suite's cases as either side lists them: the base's order, then
/// what only the candidate lists.
fn union(listings: &[Listings; 2]) -> Listings {
    let mut union = listings[0].clone();
    for (suite, ids) in &listings[1] {
        let entry = union.entry(suite.clone()).or_default();
        for id in ids {
            if !entry.contains(id) {
                entry.push(id.clone());
            }
        }
    }
    union
}

fn split(
    selection: &Selection,
    listings: &[Listings; 2],
) -> (Vec<DevCase>, Vec<(DevCase, String)>) {
    let lists = |side: usize, case: &DevCase| {
        listings[side]
            .get(&case.suite)
            .is_some_and(|ids| ids.contains(&case.id))
    };
    let mut compared = Vec::new();
    let mut missing = Vec::new();
    for case in selection.selected() {
        match (lists(0, &case), lists(1, &case)) {
            (true, true) => compared.push(case),
            (true, false) => missing.push((case, "base".to_owned())),
            _ => missing.push((case, "candidate".to_owned())),
        }
    }
    (compared, missing)
}

/// Seconds per case and launch, per suite: the base executable's history
/// in the store with these windows, else the windows' estimate.
fn case_seconds(store: Option<&Store>, base: &Side, windows: Windows) -> BTreeMap<String, f64> {
    let arguments = windows.arguments();
    base.executables
        .iter()
        .map(|executable| {
            let recorded =
                store.and_then(|s| history::case_seconds(s, &executable.sha256, &arguments));
            let seconds =
                recorded.unwrap_or_else(|| windows.expected_case_seconds(&executable.suite));
            (executable.suite.clone(), seconds)
        })
        .collect()
}

/// The run store an A/B command uses.
fn database(args: &AbArgs) -> Result<PathBuf> {
    crate::store::resolve(
        args.database.as_deref(),
        crate::config::database(args.config.as_deref())?.as_deref(),
    )
}

/// Whether `blocks` hold exactly `cases`.
fn same_cases(blocks: &[Block], cases: &[DevCase]) -> bool {
    let planned: BTreeSet<&DevCase> = blocks.iter().flat_map(|block| &block.cases).collect();
    planned == cases.iter().collect::<BTreeSet<_>>()
}

/// `splens plan ab`.
pub(super) fn plan(args: &AbArgs) -> Result<()> {
    let mut lock = MeasureLock::new()?;
    let database = database(args)?;
    let store = Store::open_existing(&database).ok();
    let setup = setup(args, &database, store.as_ref(), &mut lock)?;
    print!("{}", report::plan_text(&setup, args.rounds_cap));
    Ok(())
}

/// `splens ab`.
pub(super) fn run(args: &AbArgs, arguments: Vec<String>) -> Result<()> {
    let mut lock = MeasureLock::new()?;
    let database = database(args)?;
    // The store holds every block as it ends: an A/B run needs it.
    let store = Store::open(&database)?;
    let setup = setup(args, &database, Some(&store), &mut lock)?;
    let carry = match &args.resume {
        Some(run) => Some(resume::load(
            &store,
            run,
            &resume::Identity {
                sides: &setup.sides_record(),
                windows: &setup.windows.describe(),
                machine: &setup.machine_identity,
            },
        )?),
        None => None,
    };
    let started_at = crate::provenance::timestamp();
    let run_id = crate::store::writer::new_run_id(started_at);
    begin(
        &store,
        &setup,
        args,
        &run_id,
        carry.as_ref(),
        arguments,
        started_at,
    )?;
    let thresholds = history::thresholds(&store, &setup.machine_identity, &setup.compared)?;
    report::announce(&setup, &run_id, carry.as_ref(), args.rounds_cap);
    let mut runner = Runner {
        directory: setup.config.output_dir.join("runs").join(&run_id),
        setup: &setup,
        store: &store,
        run_id: &run_id,
        lock,
        carry,
        next_launch: 0,
        problems: Vec::new(),
        quiet_wait: Duration::from_secs(args.quiet_wait),
        io_limit: args.io_pressure_limit,
    };
    let clock = Instant::now();
    let ended = runner.rounds(args.rounds_cap as usize, &thresholds);
    let ending = report::Ending {
        run_id: &run_id,
        thresholds: &thresholds,
        wall_seconds: clock.elapsed().as_secs_f64(),
        stopped: ended.err(),
        problems: runner.problems.clone(),
        carry: runner.carry.as_ref(),
        rounds_cap: args.rounds_cap as usize,
        block_seconds: args.block_seconds,
        allow_missing: args.allow_missing,
        json: args.json,
    };
    report::end(&store, &setup, &runner.directory, &ending)
}

fn begin(
    store: &Store,
    setup: &Setup,
    args: &AbArgs,
    run_id: &str,
    carry: Option<&Carry>,
    arguments: Vec<String>,
    started_at: f64,
) -> Result<()> {
    // A case one side does not list gets its own row as `missing`.
    let items: Vec<select::Item> = setup
        .selection
        .items
        .iter()
        .filter(|item| !setup.missing.iter().any(|(case, _)| *case == item.case))
        .cloned()
        .collect();
    let opening = frame_store::Opening {
        run_id,
        project_root: &setup.config.project_root,
        project_name: &setup.config.project_name,
        arguments,
        selection: "ab",
        kind: "partial",
        started_at,
        frame_run: FrameRunRow {
            run_id: run_id.to_owned(),
            purpose: "ab",
            listing_digest: listing::digest(&union(&setup.listings)),
            windows: setup.windows.describe(),
            statistic: crate::frames::results::STATISTIC,
            machine_identity: setup.machine_identity.clone(),
            seed: Some(setup.seed as i64),
            rounds_cap: Some(args.rounds_cap as i64),
            block_seconds: Some(args.block_seconds),
            threshold_floor: Some(history::FLOOR),
            sides: Some(setup.sides_record()),
            blocks: Some(blocks_json(&setup.blocks)),
            resumed_from: carry.map(|carry| carry.from.clone()),
        },
        items: &items,
    };
    frame_store::begin(store, &opening)?;
    store.transaction(|store| frame_store::missing(store, run_id, &setup.missing))
}

/// The plan's blocks as the store records them.
fn blocks_json(blocks: &[Block]) -> Value {
    blocks
        .iter()
        .map(|block| json!({"suite": block.suite, "cases": block.ids()}))
        .collect()
}

/// What a block attempt ended with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attempted {
    Done,
    /// The hash control around it was noisy: repeat it once.
    Noisy,
}

struct Runner<'a> {
    setup: &'a Setup,
    store: &'a Store,
    run_id: &'a str,
    directory: PathBuf,
    lock: MeasureLock,
    carry: Option<Carry>,
    next_launch: i64,
    /// Why the comparison is not usable, as found.
    problems: Vec<String>,
    quiet_wait: Duration,
    /// I/O pressure (`some avg10`, %) above which the machine is not quiet.
    io_limit: Option<f64>,
}

impl<'a> Runner<'a> {
    /// Rounds of blocks: every case once, then the undecided ones again
    /// until each is decided or has had `cap` rounds.
    fn rounds(
        &mut self,
        cap: usize,
        thresholds: &BTreeMap<String, history::Threshold>,
    ) -> Result<()> {
        let mut pending: BTreeSet<DevCase> = self.setup.compared.iter().cloned().collect();
        for round in 0..cap {
            self.round(round, &pending)?;
            pending = undecided(
                &rounds_by_case(self.store, self.run_id)?,
                thresholds,
                self.setup.seed,
            );
            if pending.is_empty() {
                break;
            }
            if round + 1 < cap {
                eprintln!(
                    "ab: {} cases undecided after round {}; another round for them",
                    pending.len(),
                    round + 1
                );
            }
        }
        Ok(())
    }

    /// One round: every block, with only its `pending` cases.
    fn round(&mut self, round: usize, pending: &BTreeSet<DevCase>) -> Result<()> {
        for block in &self.setup.blocks {
            let cases: Vec<DevCase> = block
                .cases
                .iter()
                .filter(|case| pending.contains(*case))
                .cloned()
                .collect();
            if !cases.is_empty() {
                let part = Block {
                    cases,
                    ..block.clone()
                };
                self.block(&part, round)?;
            }
        }
        Ok(())
    }

    /// One block in one round: carried from the interrupted run when it
    /// holds it, else run, and run once more when its control was noisy.
    fn block(&mut self, block: &Block, round: usize) -> Result<()> {
        let first = self.carried(block, round)?;
        let Some(first) = first else {
            return Ok(());
        };
        for attempt in first..2 {
            if self.attempt(block, round, attempt)? == Attempted::Done {
                break;
            }
        }
        Ok(())
    }

    /// Copies the interrupted run's attempts of this block and round, if
    /// any; returns the attempt to run next (`None`: nothing more to run).
    fn carried(&mut self, block: &Block, round: usize) -> Result<Option<usize>> {
        let Some(carry) = &self.carry else {
            return Ok(Some(0));
        };
        let cases = cases_json(block);
        let attempts = carry.attempts(block.index as i64, round as i64, &cases);
        let Some(last) = attempts.last() else {
            return Ok(Some(0));
        };
        let from = carry.from.clone();
        let mut next = self.next_launch;
        self.store.transaction(|store| {
            for attempt in &attempts {
                let key = (block.index as i64, round as i64, attempt.attempt);
                resume::copy(store, self.run_id, &from, key, &mut next)?;
            }
            Ok(())
        })?;
        self.next_launch = next;
        eprintln!(
            "ab: block {} round {} carried from {from}",
            block.index,
            round + 1
        );
        Ok((last.noisy && last.attempt == 0).then_some(1))
    }

    /// Runs one attempt: a quiet machine, the exclusive lock, the hash
    /// control, the four launches in the drawn order, the control again;
    /// then commits it.
    fn attempt(&mut self, block: &Block, round: usize, attempt: usize) -> Result<Attempted> {
        let reading = self.quiet()?;
        self.lock.hold(LockMode::Exclusive, "ab block")?;
        let before = crate::environment::control();
        let order = schedule::order(self.setup.seed, block.index, round);
        let launches = self.launches(block, (round, attempt), order)?;
        let after = crate::environment::control();
        self.lock.release();
        let control = crate::frames::control_quality(&before, &after);
        let noisy = control["status"] == "noisy";
        let complete = launches.iter().all(|(_, _, launched)| launched.complete());
        let used = complete && (!noisy || attempt == 1);
        self.note(block, round, attempt, noisy, &launches);
        let committed = Committed {
            block,
            key: (round, attempt),
            order,
            control: &control,
            reading: &reading,
            used,
            launches: &launches,
        };
        self.commit(&committed)?;
        fault(&format!("after-block:{}:{round}", block.index));
        Ok(if noisy && attempt == 0 {
            Attempted::Noisy
        } else {
            Attempted::Done
        })
    }

    /// The four launches of an attempt, in `order`: (half, side, result).
    fn launches(
        &self,
        block: &Block,
        (round, attempt): (usize, usize),
        order: Order,
    ) -> Result<Vec<(usize, &'a Side, Launched)>> {
        let setup: &'a Setup = self.setup;
        let mut launches = Vec::with_capacity(4);
        for (position, (half, is_base)) in order.launches().into_iter().enumerate() {
            let side = if is_base {
                &setup.base
            } else {
                &setup.candidate
            };
            let label = format!(
                "b{:03}-r{round}-a{attempt}/{position}-{}",
                block.index, side.label
            );
            launches.push((half, side, self.launch(block, side, &label)?));
            if position == 1 {
                fault(&format!("inside-block:{}:{round}", block.index));
            }
        }
        Ok(launches)
    }

    /// Waits for a quiet machine without holding the lock; gives up with
    /// exit status 3.
    fn quiet(&mut self) -> Result<quiet::Reading> {
        let lock = &mut self.lock;
        let reading = quiet::wait(self.quiet_wait, POLL, self.io_limit, &mut || lock.release());
        if reading.quiet() {
            return Ok(reading);
        }
        Err(anyhow::Error::new(ExitStatus {
            code: 3,
            message: format!(
                "the machine did not become quiet within {} s ({}); the blocks finished so far are in the store (--resume)",
                self.quiet_wait.as_secs(),
                reading.reasons.join(", ")
            ),
        }))
    }

    fn launch(&self, block: &Block, side: &Side, label: &str) -> Result<Launched> {
        let Some(executable) = side.executable(&block.suite) else {
            anyhow::bail!("the {} side has no {} executable", side.label, block.suite);
        };
        let listed = self.setup.listings[usize::from(side.label != "base")]
            .get(&block.suite)
            .map_or(0, Vec::len);
        let ids = block.ids();
        let per_case = self
            .setup
            .case_seconds
            .get(&block.suite)
            .copied()
            .unwrap_or(6.5);
        launch::run(&launch::Spec {
            executable,
            ids: &ids,
            listed,
            windows: self.setup.windows,
            directory: self.directory.join("blocks").join(label),
            root: &self.setup.config.project_root,
            timeout: Duration::from_secs_f64(ids.len() as f64 * per_case * 5.0 + 120.0),
        })
    }

    /// Keeps why an attempt makes the comparison less than usable.
    fn note(
        &mut self,
        block: &Block,
        round: usize,
        attempt: usize,
        noisy: bool,
        launches: &[(usize, &Side, Launched)],
    ) {
        for (_, side, launched) in launches {
            if let Some(problem) = launched.problem() {
                self.problems.push(format!(
                    "block {} round {}: the {} launch {problem}",
                    block.index,
                    round + 1,
                    side.label
                ));
            }
        }
        if noisy && attempt == 1 {
            self.problems.push(format!(
                "block {} round {}: the hash control was noisy around the block and its repeat",
                block.index,
                round + 1
            ));
        }
    }

    /// One transaction: the attempt's four launches, their results and its
    /// block row.
    fn commit(&mut self, committed: &Committed<'_>) -> Result<()> {
        let mut next = self.next_launch;
        let (round, attempt) = committed.key;
        self.store.transaction(|store| {
            for (position, (half, side, launched)) in committed.launches.iter().enumerate() {
                let Some(executable) = side.executable(&committed.block.suite) else {
                    continue;
                };
                let row = LaunchRow {
                    run_id: self.run_id,
                    ordinal: next,
                    position: Position {
                        block: committed.block.index as i64,
                        round: round as i64,
                        attempt: attempt as i64,
                        half: *half as i64,
                        position: position as i64,
                        side: if side.label == "base" {
                            "base"
                        } else {
                            "candidate"
                        },
                    },
                    suite: &committed.block.suite,
                    executable_sha256: &executable.sha256,
                    arguments: json!(launched.arguments),
                    started_at: launched.started_at,
                    seconds: launched.seconds,
                    exit_code: launched.exit_code,
                    timed_out: launched.timed_out,
                    windows_honoured: launched.windows_honoured,
                    carried_from: None,
                };
                frame_store::launch(store, &row, executable, launched)?;
                next += 1;
            }
            block_row(store, self.run_id, committed)
        })?;
        self.next_launch = next;
        Ok(())
    }
}

/// An attempt as it is committed.
struct Committed<'a> {
    block: &'a Block,
    key: (usize, usize),
    order: Order,
    control: &'a Value,
    reading: &'a quiet::Reading,
    used: bool,
    launches: &'a [(usize, &'a Side, Launched)],
}

#[derive(serde::Serialize)]
struct BlockRow<'a> {
    run_id: &'a str,
    block: i64,
    round: i64,
    attempt: i64,
    suite: &'a str,
    cases: String,
    schedule: &'static str,
    control_status: &'a str,
    control: &'a Value,
    conditions: Value,
    boot_id: Option<String>,
    used: bool,
    carried_from: Option<&'a str>,
}

fn block_row(store: &Store, run_id: &str, committed: &Committed<'_>) -> Result<()> {
    let row = BlockRow {
        run_id,
        block: committed.block.index as i64,
        round: committed.key.0 as i64,
        attempt: committed.key.1 as i64,
        suite: &committed.block.suite,
        cases: cases_json(committed.block),
        schedule: committed.order.name(),
        control_status: committed.control["status"].as_str().unwrap_or("unknown"),
        control: committed.control,
        conditions: json!({"reading": committed.reading.conditions, "limits": committed.reading.limits}),
        boot_id: crate::store::host::Host::current().boot_id,
        used: committed.used,
        carried_from: None,
    };
    crate::store::rows::insert(store, "ab_block", &row, crate::store::rows::Conflict::Fail)
        .map(drop)
}

/// A block's case ids as its row records them.
fn cases_json(block: &Block) -> String {
    json!(block.ids()).to_string()
}

fn fault(point: &str) {
    crate::store::writer::stop_at("SPLENS_TEST_AB_FAULT", point);
}
