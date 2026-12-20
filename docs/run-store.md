# Run store

`splens` keeps its results in a Turso database as well as in the JSON files it
has always written: every `measure` run writes its rows there (the dual write,
below), and existing result directories can be imported. The JSON files stay
the source of truth for every verdict; nothing reads the store to pass or fail
a promise yet.

## Decisions

- **Its own file, one per machine**, at `$XDG_STATE_HOME/splens/perf.db`
  (normally `~/.local/state/splens/perf.db`), outside `target/` so
  `cargo clean` cannot remove it. `database = "path"` in the config file
  (relative to `project_root`, like `output_dir`) or `--database PATH`
  names another. It is never the quality lens's `lens.db`, which that lens
  deletes and recreates on any schema change.
- **Projects are keyed as the quality lens keys them**: the repository's
  first root commit plus the project's directory in it (the canonical path
  outside Git), with the same hash, so worktrees and clones share history
  and a project has the same key in both lenses' stores.
- **History is evidence: never recreated, never dropped.** The schema is a
  list of steps in `src/store/schema/`. Each applied step is recorded in
  `store_schema` with its SHA-256. On open:
  - steps the file lacks are applied in place, provided each only adds (a
    table, an index, a view, a trigger, a nullable column);
  - a step whose recorded checksum differs from the lens's is refused: that
    needs a migration, which does not exist yet;
  - a file a newer lens extended is opened for reading only (`db info`,
    `db check`, `db runs`), and writing it is refused;
  - a database that is not a splens store (another `application_id`, or
    tables without one) is refused and left as it is.
- **Rows of a finished run never change.** While a run is `running` the lens
  completes its own rows (status, end time, error, source and environment once
  the run's context exists, its items' state, a Criterion case's sample count, a
  file rewritten before the run ended); once it finishes nothing of it
  changes. Triggers refuse any update of a finished run,
  any delete, and any insert into a finished run; content rows
  (projects, sources, environments, executables, case definitions,
  inventories, bytes, imports) are insert-only. When a run finishes it gets
  a seal, a SHA-256 over every row it owns (NULL columns left out, so a
  nullable column added later keeps old seals valid); `splens db check`
  recomputes it.
- **Opened as the quality lens opens its run history**: `turso = "=0.8.3"`
  with every Turso crate locked at 0.8.3 (the version the quality lens,
  Scratchpad and TursoBench share), multiprocess WAL on Unix, foreign keys
  on per connection, a 10 s busy wait, opens retried for 10 s, its own
  `application_id` (`0x53504c53`, "SPLS").
- **Abandoned runs.** Every writable open marks this host's `running` runs
  `abandoned` when their process is gone, when the process id now belongs to
  a process that started at another time (`/proc/<pid>/stat` start time), or
  when the machine restarted since (`/proc/sys/kernel/random/boot_id`). A run
  whose state cannot be told (no `/proc`) stays `running`. An abandoned run
  is sealed with what it wrote.

## Commands

All take `--database PATH` and `--config FILE`.

| Command | Does |
|---|---|
| `splens db path` | prints the store's path |
| `splens db init` | creates the store, or adds the schema steps it lacks |
| `splens db info` | schema steps with checksums, runs by status, row counts |
| `splens db check` | verifies that every object of the applied steps exists, every finished run's seal, and every stored blob's hash; exits nonzero otherwise |
| `splens db runs [--limit N]` | lists runs, newest first |
| `splens db query SQL` | runs one read-only statement and prints its rows tab-separated |
| `splens db import DIR --purpose P --revision REV [--note TEXT] [--probe-logs DIR] [--probe-pid PID]` | imports a result directory (below); P is `reference`, `baseline` or `history` |
| `splens db export --run ID --out DIR` | writes every file of a run, and each launch's archived output under `launches/`, byte for byte |
| `splens db export --import ID --out DIR` | writes every file an import read (all but skipped database files), byte for byte |

`info`, `check` and `runs` never create a store and never change a schema.
`export` never overwrites a file with other content.

## The dual write

`splens measure` writes to the store named by `--database`, the config file's
`database`, or the default.

- **Before measuring**, the store is opened and the run's row inserted with its
  inventory: every case the project's manifest and benchmark metadata define
  and every promise the lens's registry rests on them, each case `selected`
  (with the producer that measures it) or `not_selected` (and why: no selected
  producer measures it, not among `--scenario`, no promise needs it in a
  promise run). A blocked open therefore costs nothing measured.
- **After each producer**, once it has ended and the machine lock is released,
  one transaction holds its rows: its producer row and spans, its launches
  (executable and its SHA-256, arguments, group, start, duration, exit code,
  timeout, archived output line by line, stderr), the artifact and sidecar it
  wrote (and `promise-outcomes.md` for the review) with their cases,
  summaries and samples, Criterion's batches for Criterion cases, the
  conditions its sidecar recorded, the executables built so far, and each of
  its inventory cases as `reported` or `not_reported`. The run's source and
  environment are filled in at the first producer, once the run's context
  exists (it is computed after the builds). A crash loses at most the
  producer in flight; the run stays `running` until a later open finds its
  process gone and marks it `abandoned`.
- **At the end**, `measure_run.json` (with its `store` object) is stored as
  the run record, files rewritten since they were stored (a sidecar the
  end-of-run source check withdrew) are stored again as they now are, the
  remaining spans and producers are written, and the run is finished and
  sealed. `splens db export --run ID` then reproduces the files the run left.
- **Cost.** Each write is timed as a `store_write` span; the run's total store
  time, including the final write that `measure_run.json` cannot contain, is
  `run.store_seconds`.
- **Failure.** A store that cannot be opened or written stops the store
  writes, not the run: the JSON files are written as always, `measure_run.json`
  records `store.status = failed` with the error, and the run exits nonzero
  with the error. No verdict changes.

## Importing a result directory

`splens db import` stores every file of a directory whole, with its hash, and
binds to one run only what can be shown to belong to one invocation. It never
re-stamps anything: a run's times come from its run record.

- **The run.** The directory's `measure_run.json` defines the invocation. An
  artifact is bound to it when the record lists its producer and, where the
  artifact's provenance sidecar survives, the sidecar agrees: its fingerprint
  matches the file and its start time falls inside that producer's span. The
  run is `verified_by_import` when every bound artifact has such a sidecar,
  `asserted_by_import` otherwise (the directory says so, nothing proves it).
  An imported run is never an accepted baseline.
- **Fragments.** An artifact no listed producer wrote, a sidecar of a file
  the run does not bind, and anything in a directory without a run record
  stay unbound fragments, with the reason (including the invocation and
  revision their sidecar names, and any run that already holds the same
  bytes). Provenance is never borrowed: a byte-identical file in another run
  is noted, not used.
- **Material.** Other files beside the run record (logs, notes, Criterion
  copies) are kept with the run as `attachment`, not evidence.
- **Skipped.** Database files (such as the quality lens's `lens.db`) are not
  performance data; they are listed but not stored.
- **Launches.** With `--probe-logs`, the archived probe output of the run's
  process (the pid its sidecars name, else `--probe-pid`, recorded as
  asserted) becomes launch and event rows when it started inside the run's
  time window; other launches of that process stay fragments.
- **Inventory.** With `--revision`, the inventory is reconstructed from the
  project's Git history at that revision (`origin = reconstructed_at_import`),
  with this lens's registry. A `--revision` or `--probe-pid` that contradicts
  the sidecars is refused.
- **Idempotent.** An import is keyed by the hash of everything it read; the
  same content again adds nothing.

The import's account (what became the run, every fragment and why, what was
skipped) is printed and kept in `import_batch.account`; every file read has an
`import_file` row.

## Tables

| Table | Key | Holds | Changes |
|---|---|---|---|
| `store_schema` | version | applied steps: checksum, when, by which lens | never |
| `project` | `project_id` | root commit, relative root, name, first path seen | never |
| `blob` | SHA-256 | raw bytes of artifacts, sidecars, run records, stderr, imported files | never |
| `environment` | `env_id` = SHA-256 of its identity | host, OS, CPU, toolchain, and the stable measurement identity (governors, power identity, filesystems) as JSON | never |
| `source` | `source_id` = SHA-256 of project, revision, fingerprint, dirty state | revision, source fingerprint, dirty flag and state | never |
| `executable` | SHA-256 of the bytes | length, target, kind (`probe`, `bench`) | never |
| `case_def` | SHA-256 of the definition | case id, kind, tool, suite, group, parameter, budget, metric, unit, contract, policy, the definition as canonical JSON | never |
| `inventory` | SHA-256 of its rows | where it came from (read at run start, or reconstructed at import), manifest and metadata hashes, registry (lens build) | never |
| `inventory_case`, `inventory_promise` | inventory and case; inventory, promise, case, role | every case of the inventory with its definition; which cases each promise rests on, in which role | never |
| `import_batch`, `import_file` | SHA-256 of what was read; batch and path | an import: directory, purpose, revision, note, account; every file read and what became of it | never |
| `run` | `run_id` | project, source, environment, inventory, lens version and build, command and arguments as typed, selection, kind (`full`, `partial`; step 2) and plan digest (step 2), purpose, provenance, parent, import, host, pid, boot id, process start, times, status, error, source check, store time, seal | status, end, error, source check, store time and seal, while `running` |
| `run_item` | run, case | every case of the inventory: definition, disposition (`selected`, `not_selected`) and why, role (`control` for a selected case measured as a declared control; step 2), producer, state | state, while `running` |
| `producer_run` | run, ordinal | each producer as `measure_run.json` records it | while `running` |
| `run_phase` | run, ordinal | every span of the run record, flattened with its parent's ordinal | while `running` |
| `condition` | run, scope, subject, boundary | machine conditions, hash control and quality before and after a producer (and, later, a launch) | while `running` |
| `executable_build` | run, SHA-256 | which executables a run built from which source, and where | while `running` |
| `launch` | run, ordinal | one probe or bench launch: executable, arguments, group, start, duration, exit code, timed out, archived output's path, hash and length, stderr | while `running` |
| `event` | run, launch, ordinal | the archived output, one line per row, verbatim | while `running` |
| `case_result` | run, artifact, case | measurement status, budget status, sample count | while `running` |
| `summary` | run, artifact, case, metric | every number the artifact reports for the case (means, medians, deviations, interval bounds, quantiles, budget probe, peaks) | while `running` |
| `sample` | run, artifact, case, ordinal | probe repetitions and Criterion batches; never single frame times | while `running` |
| `gate_outcome` | run, kind, gate | the review's verdict per gate | while `running` |
| `promise_outcome` | run, promise | the review's health, coverage, misses, ceilings, scale checks, gaps | while `running` |
| `artifact` | run, name | every file the run wrote or the import read: role, blob, schema id and version | while `running` |
| `baseline` | `baseline_id` | an accepted baseline pointing at a run; at most one current per project and name | `superseded_by`, once |
| `comparison`, `comparison_item` | id; id, case, metric | a comparison of two runs and its per-case results | never |

Views: `run_overview` (one line per run, with its kind and its selected and control cases since step 2), `phase_time` (exclusive seconds
per span kind and run), `promise_history` (each promise's outcome over runs).

## What Turso 0.8.3 supports (tests/turso_spike.rs)

| Question | Result |
|---|---|
| STRICT tables, CHECK constraints | work; an integer is converted to TEXT in a TEXT column as SQLite does |
| A TEXT primary key of a STRICT table | refuses NULL, though the declaration (and so TursoBench's `describe`) shows it nullable |
| Foreign keys | enforced once `PRAGMA foreign_keys = ON` on the connection |
| Triggers with `RAISE(ABORT)` and a `WHEN` subquery | work (always on in 0.8.3); a refused statement inside a transaction leaves the transaction usable |
| Unique and partial unique indexes, `ON CONFLICT DO NOTHING` | work |
| `ALTER TABLE … ADD COLUMN` of a nullable column | works; `NOT NULL` without a default is refused |
| A 6 MB blob | stored and read back byte for byte |
| `Builder::read_only` | refuses writes; the store does not use it (see Limits) |
| A second process while one holds a write transaction | reads committed rows only, without blocking; its write is refused after its busy wait |
| `application_id`, `user_version` | round trip |
| `turso = "=0.8.3"` | let Cargo resolve `turso_core` 0.8.4; every Turso crate is now locked at 0.8.3 and a test checks the lock file |

## Limits

- A read-only TursoBench session opened while no splens process has the file
  open reserves it and blocks writers (`tursobench/docs/shared-access.md`).
  Open the store read-write in TursoBench, or after `splens` has it open.
  `splens` itself reads through read-write connections with
  `PRAGMA query_only`, never through a read-only open, for the same reason.
- A busy store names the processes that have it open, from `/proc`; this is
  best effort and never decides anything.

## Schema steps

1. The tables above.
2. What a run selected (`src/store/schema/v2.sql`): `run.kind` (`full` or
   `partial`, derived from the selection, never typed), `run.plan_digest`
   (the SHA-256 of the resolved selection that `splens plan` prints) and
   `run_item.role` (`control`). Triggers refuse any other kind and a control
   role on a case that is not selected; `run_overview` is recreated with the
   new columns. Runs written before the step, and imported runs, leave the
   columns NULL. Additive only: a store at step 1 gains it on its next
   writable open (`measure`, `db init`, `db import`).

3. Why a launch was stopped (`src/store/schema/v3.sql`): `launch.stopped`
   (`decided_failure`, guarded by a trigger), NULL for every other launch.

4. Development frame cases and A/B comparisons (`src/store/schema/v4.sql`),
   never promise evidence:
   - `frame_run`: what a `measure frames` or `splens ab` run is (`purpose`
     `frames` or `ab`), its listing digest, windows, statistic, machine
     identity and, for A/B, its seed, rounds cap, block seconds, threshold
     floor, sides (label, origin, executable SHA-256 per suite), blocks and
     the run it resumed.
   - `frame_item`: every listed case with its disposition (`selected`,
     `not_selected`, or `missing` when one side of an A/B run does not list
     it) and reason.
   - `frame_launch`: one bench launch: block, round, attempt, half, position,
     side (`measured`, `base`, `candidate`), suite, executable SHA-256,
     arguments, start, seconds, exit, timeout, whether the given windows
     were used, and `carried_from` for a block copied by `--resume`.
   - `frame_result`: one case of one launch: Criterion's samples, the median
     time per iteration, Criterion's mean and interval, and the bench's frame
     report; keyed by the executable's SHA-256 (with an index on case and
     executable) so per-executable data such as instruction counts can join
     it later.
   - `ab_block`: one block attempt of an A/B run: its cases, order (`ABBA` or
     `BAAB`), hash control and its status, the quiet-machine reading and
     limits, the boot it ran in, whether the comparison uses it, and
     `carried_from`.
   - `ab_verdict`: each compared case: rounds, ratio candidate/base, interval,
     the two orders' ratios, threshold and its source, verdict.
   - `ab_overview`: a view of A/B runs with their verdict counts.

   Triggers make the rows of a finished run immutable as for every run table,
   keep an A/B run `partial`, and refuse gate outcomes, promise outcomes and
   baselines for any run with a `frame_run` row. A run's seal hashes these
   tables only when it has rows in them, so every seal written before the
   step stays valid.

5. Fast screens (`src/store/schema/v5.sql`), never promise evidence:
   - `fast_run`: what a fast run screened (tool, selected cases, band floors,
     seed, whether it only printed its full check). Its `run` row is always
     `partial` (trigger); a run with a gate outcome, promise outcome or
     baseline cannot become one, and a fast run can have none of them
     (triggers in both orders).
   - `fast_reference`: a frozen reference per coordinate, case definition,
     protocol and machine: value, budget category, failure signature, the
     band's half-width and the observations behind it, whether it is
     unstable, the run it came from, its origin (`history`, `pinned`,
     `fast`), whether it is provisional (one from a fast run must be),
     when it was observed and pinned, and why. One current reference per key
     (a partial unique index); a new pin sets `superseded_by` on the old one,
     once; nothing else changes and nothing is deleted. Not run-scoped: no
     seal covers it.
   - `fast_observation`: every observation of a fast run in order: pass,
     attempt (a quarantined block's replacement is attempt 1), coordinate,
     protocol, value, category, failure, what it showed (`mark`) and whether
     it is scored.
   - `fast_decision`: each coordinate's word (`expected`, `unreferenced`,
     `known`, `changed`, `transient`, `unresolved`, `new_failure`), its
     reference and band, its observations, and the full check's run, value
     and verdict (`confirms`, `clears`, `incomparable`).
   - Views `fast_overview` (fast runs with their word counts and full checks)
     and `fast_reference_current_view`.

   The full check is an ordinary partial run whose `run.parent_run_id` names
   the fast run. A run's seal hashes the fast tables only when it has rows in
   them.

6. Failures by the declared factor (`src/store/schema/v6.sql`): `factor_failure`,
   one row per gate a run measured at the project's `decided_failure_factor`
   times its budget or more (gate, promises, workload, metric, value, budget,
   unit, multiple, factor, whether the launch was stopped, the workloads not
   attempted), immutable as every run row and sealed with the run; the view
   `factor_failures` lists them across runs (with the run's selection, kind and
   whether it was a fast screen), newest run and worst multiple first:
   `splens db query "SELECT * FROM factor_failures"`.

A store that lacks a later additive step is read as it is by the reading
commands (`db query`, `db runs`, `db info`, `db check`, `db export`) and by
`splens plan`'s history, which uses step 1's columns only; it is never
extended by a read.
