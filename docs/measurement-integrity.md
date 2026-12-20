# Measurement integrity and migration

This change set addresses the eight measurement-review findings and five
additional reporting defects. Implementations are split between this lens
(reporting, validation, execution) and Scratchpad (production-dependent probes).
Each primary finding and each additional reporting improvement has a separate
local Git commit; probe changes are committed in Scratchpad too.

## Evidence is not the same as a passing promise

The review distinguishes available measurements, valid measurements, required
operations, and successful demonstration at scale. A failure can be real even
when coverage is incomplete. A catalog entry or synthetic row is not proof.

The registry in `src/producers/review/registry.rs` declares required operation
IDs. A sibling operation or broad family match can associate evidence with a
promise, but cannot satisfy a different required operation. Profiles are optional
diagnostics, counted as available only when the profile artifact is available.

Scale checks require within-budget, successful capacity samples for every
capacity operation associated with the target. Resource-only targets require
explicit timing budgets and successful samples for each required resource
operation. Workload sizes from arbitrary results (for example nanoseconds per
frame) are not successful scale evidence. An observed failure above a target
with the last success below it leaves the target unproven. Headroom is based on
demonstrated success, not the first failed workload.

`covered` is coverage of the declared matrix, not proof of every possible
workload, hardware configuration, or population tail. Missing required probes or
budgets intentionally keep current results thin/unmeasured rather than green.

## Freshness and validity

Producer sidecars (`<artifact>.provenance.json`) record a run ID, start/end time,
artifact content fingerprint, checkout revision and dirty/source fingerprint,
host/toolchain/environment, and lens executable fingerprint. The fingerprint is
a deterministic change detector, not a security signature. Artifacts must match
the current context and be no older than 24 hours to contribute evidence.

Within one `measure` invocation the context is computed once, after the run's
builds and before its first producer, and every producer's artifact, sidecar and
Criterion run manifest is bound to it (the hash controls and condition readings
still run before and after each producer). At the end of the run the context is
computed again. If it differs, the sources or measurement identity changed while
the run measured: `measure_run.json` records `source_check` with the fields that
changed, every sidecar bound to the run's context is marked `source_changed`
(so `validity` reports it failed), and the run exits nonzero. Artifacts written
inside the project count as sources unless Git ignores them.

A producer returning nonzero for a measured budget failure does not turn valid
measurements into missing data. Partial capacity artifacts retain real samples;
completeness and status are evaluated per sample. Execution/configuration errors,
corrupted JSON, or unverified cached results are not passing measurements.

Scratchpad's `benches/measurement_manifest.json` enumerates expected Criterion
suite/group/parameter combinations. Fresh executions invalidate old suite
manifests, validate every newly written estimate, and require the declared rows.
`--skip-bench` reuses only matching, unexpired, content-bound suite manifests.
Standalone probes are not skipped by that option.

NDJSON must consist of valid measurement objects with scenario, step, workload,
positive elapsed time, and status. Invalid/truncated lines cause a failure rather
than silent sample deletion. Probe stdout/stderr is archived beneath the actual
Cargo target directory in `splens-probes`, including failed NDJSON executions.
Cargo-reported executable paths are used; guessed `target/release` executables
are never launched after a build.

A `measure` invocation builds once, before its first producer: one
`cargo build --release` for every probe the selected producers launch and one
`cargo bench --no-run` for every Criterion suite they run, both with
`--message-format`. Cargo remains the judge of freshness; there is no
"binaries are current" shortcut. A failed batch is retried target by target so
that one broken target fails only the producers that need it. Bench executables
are then run directly with `--bench`, `--noplot` and the same filter arguments
`cargo bench` passed, in Cargo's order (by target name), from the project root, with
`CRITERION_HOME` set to the Criterion directory the lens reads. The SHA-256
and length of every executable the run launches are recorded in
`measure_run.json` under `executables`. `--noplot` turns off only
Criterion's HTML and SVG reporter (Criterion 0.8.2 `lib.rs` `without_plots`): the
`sample.json`, `tukey.json`, `estimates.json` and `benchmark.json` it writes, the
comparison with the previous run (`change/estimates.json`) and the copy to `base/`
do not depend on it (`analysis/mod.rs`, `analysis/compare.rs`). HTML reports left
by earlier plotting runs stay on disk and go stale; the lens never reads them.

## Partial runs

A run declares its selection before it measures. `measure` (and `splens plan`,
which stops there) resolves the request to one disposition per case of the
run's inventory, read at its start: `selected`, `control` (a case the project
declares a control, measured beside a partial selection) or `not_selected`, each
with its reason, and writes them to the run store before anything is built
(`run_item`, with role `control`). "Not run" is stored data, not an absence.

- **Kind.** A run is `full` when every inventory case its tool measures in a
  full run is selected and none is carried from another run (no run carries
  any yet); otherwise `partial`. The kind is derived, never typed; a request
  that happens to select everything is full. `--scenario` runs are partial.
- **Selection.** A promise selects its whole dependency closure
  (`src/producers/review/dependencies.rs`): the cases the registry requires and
  the latency cases its review reads by family or frame mark. Members of a
  probe fixture group run whole and in their declared order, and a producer
  that cannot run part of its cases runs all of them, so a selected case is
  measured exactly as in a full run. A gate or case selected on its own
  completes no promise. Unknown ids, values matching nothing, duplicates, empty
  or impossible selections fail with status 2 before any build or launch.
- **No stale evidence.** A partial run's Criterion suites run with one
  anchored alternation of exact ids (never a bare pattern) and write to a
  Criterion directory the run owns (`runs/<run-id>/criterion`); the run's
  Criterion manifest must list exactly the selected ids, none missing and none
  extra. A case file of an earlier run can therefore never be read as this
  run's. Its probe producers run only the selected scenarios.
- **Where it writes.** A partial run writes only `runs/<run-id>/` and never
  writes or removes a root artifact (`performance_review.json`,
  `promise-outcomes.md`, the producers' JSON files and sidecars, `measure_run.json`).
  A full run writes the root artifacts as before (removing a producer's old
  artifact and sidecar before the producer runs) and copies everything it
  wrote to `runs/<run-id>/`. Root artifacts are therefore always those of the
  latest full run of their producer.
- **Recorded.** `measure_run.json` `run_scope` and the store's `run.kind` and
  `run.plan_digest` record the kind, the digest of the resolved selection
  (the one `splens plan` prints), the gate count and the request as typed. A
  partial run's last line of output is `PARTIAL: n of m gates run`.
- **`--require-full`** refuses a partial selection with status 4 before
  anything is built; final checks pass it.
- **Verdicts.** A gate a partial run did not run is `not_run`, distinct from
  `unmeasured` (attempted, evidence missing or unusable). A promise is
  evaluated only when it was requested and every case of its closure the tool
  measures ran; any other promise is `not_evaluated` (typed: `promise_health`,
  `outcome_matrix[].verdict`, `summary.promise_health.not_evaluated`). Selected
  promises are reviewed by the same code on the same kind of evidence as in a
  full run: a test replays every nonempty subset of the seven promises against
  stored full runs and requires, for each evaluated promise, the very review
  the full evaluation gives it (health, coverage, scale checks, missing ids,
  evidence) and for each gate it ran the full verdict (both imported runs: 127
  subsets, no difference). A real failure the run measured is reported even
  for a case selected on its own.
- **Outcomes.** A partial run writes `runs/<run-id>/partial-outcomes.json`
  (schema `partial_outcomes`) and `.md`, whose first line states the count
  ("12 of 60 gates run; 48 not run") and which list every gate not run beside
  the latest full run's verdict, that run's id and start, in a separate column.
  They are stored with the run. If the review cannot be evaluated the files say
  why.
- **Comparison.** A partial run compares with the output directory's accepted
  baseline (it writes elsewhere but compares with the root's): an evaluated
  promise as a full run does; any other over the observations both measured
  (equal promise, axis, case, workload, contract and scope), under the same
  rule (more than 20% and non-overlapping ranges), naming the reference gates
  it did not compare (`baseline_comparison.not_compared`).
- **Controls.** A partial run also measures the cases the project declares
  controls (`control`, `control_parameters`; none is invented when none is
  declared, and the plan and outcomes say so). Each is compared with the latest
  finished full run in the run store with the same machine identity
  (`env_id`) and the same definition of the case: a Criterion control by its
  mean and mean interval, a probe control by the median and range of its
  repetitions at each workload. It has drifted when it differs by more than
  20% either way and the ranges do not overlap (the regression rule, both
  ways); a control that measured nothing counts as drifted. A drifted control
  means the machine differs or the change reaches further than the selection
  claims: the run's comparisons are unusable (status 3). A control without a
  reference is reported `unchecked` and decides nothing, as is a probe
  measurement declared a control (frame and workflow artifacts keep no
  repetitions to compare: declare Criterion or probe-scenario controls).
- **Exit status of a partial run:**

  | Status | Meaning |
  |---|---|
  | 0 | Every selected gate passed, none regressed against the accepted baseline, controls quiet. It says nothing about the gates not run. |
  | 1 | A gate failed (its evidence in this run), a gate regressed, or a producer failed. A failure is reported even when the measurement is also unusable. |
  | 2 | Usage or configuration error, before anything is built. |
  | 3 | The measurement cannot decide: a run gate `unmeasured` or `uncertain` (an incomplete or timed-out launch among them), noisy controls, a drifted control, sources changed under the run, or no review. |
  | 4 | `--require-full` and the selection is partial, before anything is built. |

  A full run keeps today's meanings: 0 success, 1 a producer failed (as
  before), 2 usage; and 4 is never possible for it. What changes for callers:
  a `--scenario` run is now partial (its last line is `PARTIAL: …` and it ends
  with the table above, so a scenario rerun whose gate is unmeasured or
  uncertain ends with 3, not 0 or 1); `--scenario` misuse and the new
  selection errors exit 2 (`--scenario` misuse exited 1). Scripts that read a
  focused rerun's artifact at the root must read `runs/<run-id>/` (the
  `run_scope.directory` of its `measure_run.json`, also printed in its output).

## Decided failures

Any failed repetition fails a gate, whatever the median. So once a probe launch
has reported a finished repetition over its budget by a large factor, no later
repetition can make the gate pass, and waiting out the launch's time limit only
turns a real failing sample into a timeout. The project may declare that
factor (`decided_failure_factor`, above 1: top-level in the measurement
manifest for every capacity and resource budget, or on one budget entry, which
wins). Without one the lens behaves exactly as before; Scratchpad declares none.

With a factor, the lens reads the launch's output while it runs. When a
finished repetition's budget metric (a capacity budget's `elapsed_ns` against
`threshold_ms`, a resource budget's `metric` against `max`) exceeds factor times
the limit, it stops the launch and its process group. The repetition that
decided it stays a real sample (the gate fails on it, verified as any other
observation); the step it interrupted is not a sample; larger workloads are not
attempted, so their scale check stays unproven, never passed. The launch counts
as a failure (the producer fails, as for a timeout), and it is told apart from a
timeout everywhere: its rows carry `launch_stopped` (reason `decided_failure`,
scenario, workload, metric, value, limit, factor), the scenario's row
`decided_failure` (typed in the capacity report), its span outcome is
`stopped_decided_failure`, and its store row `launch.stopped =
'decided_failure'` with `timed_out` false. Wrong-answer path: a larger workload
that would pass although a smaller one failed by the factor; it is reported
unproven, the safe side.

**Highlighted.** With a factor declared, every gate measured at factor times
its budget or more stands out, whether the lens stopped its launch or could
not stop it but measured it: a capacity or resource scenario's largest value
per workload in any launch (and the deciding repetition of a stopped one), a
Criterion case's mean against `threshold_ms`, a search workflow's median, a
frame probe's p95 and p99 against their budgets (the top-level factor applies
to the last three; a budget entry's own factor wins for its scenario). Equal to
factor times the budget counts (the stop itself needs strictly more). Each entry
gives the promises resting on the gate, the gate, the workload, the measured
value, the budget, the multiple, whether the launch was stopped and the larger
workloads not attempted. It is a section before the per-promise detail of
`promise-outcomes.md` and of a partial run's `partial-outcomes.md`, and near
the top of `fast-screen.md`; a block at the end of the run's output (stderr);
a typed list `factor_failures` in `performance_review.json`,
`partial-outcomes.json` and `fast-screen.json`; and rows of the store's
`factor_failure` table, listed across runs by the view `factor_failures`. When
none fails by the factor, one line says so and names the factor; when the
project declares none, nothing is highlighted and the outputs say the project
declares no factor. Highlighting changes no verdict.

## Statistical contracts

### Criterion

- `mean_confidence_interval_ns` preserves the Criterion mean interval.
- `budget_probe_label` is `mean_confidence_interval_upper_bound`.
- `budget_status` is `pass`, `fail`, `uncertain`, or `unmeasured`.
- The whole interval must lie at/below the budget to pass, or above it to fail.
  Overlap is uncertainty, not proof of a tail violation.
- `dispersion_upper_ns` / `dispersion_lower_ns` are mean ± 2 standard deviations,
  clipped at zero for the lower diagnostic. They are **not** p95/p05.
- `tail_latency_measured: false` prevents microbenchmark estimates from implying
  individual user-request latency percentiles.

### Capacity

At least three complete repetitions are required. Repetition identities,
workload, units and scopes must agree. Duplicate, missing or inconsistent
repetitions produce incomplete evidence. Failed repetitions are never hidden by
a successful median. The median/min/max describe successful trials; if none
succeeded, those fields are null. Even-sized medians average the middle values.

Top-level RSS/handle peaks consider all repetitions. `raw_repetitions` preserves
all timing, failure, application-counter, memory-budget, and process-counter
evidence, including failed trials. The median is coarse observed-run screening,
not a population p95/p99 guarantee.

### Frames and production search workflows

The CPU frame histogram reports its bucket resolution and a conservative
percentile upper bound. An overflowing last bucket uses the observed maximum,
not the nominal last bucket edge. The realistic frame probe retains 2,000 raw
chronological frame durations after warmup and reports nearest-rank percentiles.
These samples are not 2,000 independent executions or a confidence guarantee.

Search workflow samples time query command through dispatch, first result
applied to app state, first result rendered/tessellated, and observed completion.
Fixtures are independently constructed outside the operation interval and match
counts are checked before reporting success. Thirty repetitions are the default;
a passing budget requires all observed trials within budget. A median over budget
fails; otherwise insufficient count or mixed outcomes are uncertain. A reduced
smoke run is for validation, not performance certification.

The prepared Criterion scanner's historical `*_first_response` names are retained
for identity compatibility, but their scope/description now says first-target
**full-scan completion**. Throughput uses only bytes actually scanned, not all
prepared targets. Real dispatch/current-workspace/all-tabs behavior comes from
the separate `search-workflows` producer.

## Resource boundaries

Process snapshots preserve CPU time, RSS, I/O bytes, and open-file counts where
supported; Linux adds peak RSS and minor/major page faults. Counter deltas are
between boundaries outside the operation timer and include background activity
and sampling overhead. Unsupported or reset counters are null. Process-lifetime
RSS high-water must not be read as a resettable per-operation peak.

The tracking allocator never resets absolute live bytes while prepared objects
remain alive. Interval allocation traffic, baseline live bytes, absolute live
bytes, live growth and absolute heap peak are separate values. Retained provenance
heap is additionally sampled before document teardown. Reallocation traffic does
not increment the count of allocation/deallocation calls.

Application capacity counters and memory-budget objects are preserved rather than
discarded. Increased memory usage or absent OS counters do not establish a CPU
bottleneck: without instrumented saturation evidence the limiting resource is
`unknown`.

Gap closure requires successful scoped samples, the declared minimum workload,
and required metrics. Shared persistence/restore gaps require every contributing
scenario. Numeric snapshot, serialization, write, reconstruction and initial
paint phase timings are preserved in resource events. Cache compliance requires
observed retained chunks and the actual limit, not just low heap use.

## Reporting and consumer migration

- Repeated Criterion rows from search and slowspots are deduplicated by benchmark
  identity, not presentation labels; newer valid measurements are preferred.
  Frame and workflow scopes remain distinct evidence.
- Unknown/synthetic capacity ceilings remain null. Unknown latency budgets are
  not `over_budget: false`. Triage has a separate `unknown` count.
- Probe failure produces an empty failed artifact rather than fabricated timing
  numbers. Diagnostic source statuses remain available to explain missing data.
- Code history counts each revision's blobs with the same nonblank-line and
  embedded-test classification as the current snapshot. Content/category caching
  handles blank edits, root commits, renames and first-parent merges. The selected
  snapshot remains the upstream tracking ref (or HEAD), not the working tree;
  historical `latest_push.date` means commit time, not actual push time.
- Re-export the capacity/review schemas. Consumers must tolerate nullable timing
  values and ceiling booleans and render unknown/uncertain/invalid explicitly.

## Remaining scope limits

No headless result proves GPU submission, compositor latency, vsync, dropped
presented frames, or input-to-photon latency. First-visible probes end at
headless tessellation; resource-only first-paint phases are layout/paint
preparation, not display presentation. Files created immediately before reads
are warm-cache workloads, not cold-disk performance.

The matrix does not yet cover all combinations of cold/warm storage, hardware,
regex/Unicode query semantics, cancellation, mixed long-session workflows,
autosave pressure, durable filesystem sync, or low-memory recovery. Add those as
separately scoped workload contracts, not inferred passes from existing rows.
No automatic claim of a statistically significant revision-to-revision speedup is
made without a controlled baseline experiment.

## Validation

The lens tests cover the reproduced false scale pass, corrupt Criterion inputs,
missing profiles/budgets, failed/missing/duplicate repetitions, percentile budget
semantics, frame budget propagation, deduplication, gap closure, unknown triage,
relocated Cargo targets, and exact Git history classification. Scratchpad tests
cover histogram overflow, process-counter units, allocator baselines and actual
search dispatch/delivery/render preparation. A reduced-size workflow smoke run
checks the standalone probe protocol; it is not a full performance sweep.

## Probe failure isolation

Capacity sweeps run in separate processes selected by `capacity_probe --scenario ID`.
Successful rows survive crashes and malformed trailing output. Probes emit a
`step_started` record before timing; a process failure is attached to that workload
as an error, never a successful latency. Missing repetitions remain incomplete.
All probe executions have a 180-second limit, configurable with
`SPLENS_PROBE_TIMEOUT_SECS`. Raw stdout and stderr remain in `target/splens-probes`.

## Production-path evidence

Storage-sensitive capacity samples and editor-scroll frames carry a
`measurement_contract` with `text_backing`, `production_path`, and `code_path`.
Frames also declare `document_bytes`. A large workload label cannot substitute
for store backing; scroll evidence must exceed the 16 MiB storage threshold.
Owned-text component rows remain diagnostics. Search uses snapshot chunk windows;
paste measures the app input/preparation/publication workflow without an injected
writer pause. GPU submission and presentation remain outside frame scope.

## Fixture identity and deduplication

Store workloads use deterministic non-repeating UTF-8 fixtures (revision 2).
The fixture kind and revision travel with the measurement contract. Setting
`SCRATCHPAD_FIXTURE_KIND=dedup` selects a repeating fixture for diagnostics;
such samples cannot prove a storage-sensitive promise. Fresh load probes use
an isolated store and report logical bytes and database growth. Growth below
half the logical body flags the fixture as invalid, independently of latency.

## Resource scale budgets

A completed resource workload proves scale only when its exact operation also
passes a project-owned `resource_budgets` entry in the measurement manifest.
Entries name a JSON-pointer metric, a maximum and its unit. Missing or invalid
budgets cannot prove scale. Budget misses feed promise health, including the
initial save; an unchanged steady save has its own scenario. Initial limits reuse
existing interaction, capacity and storage-plan targets rather than fitting the
observed runtime. New limits should be calibrated through accepted baselines.

## Store workflows in promise health

The default resource suite includes store search, random-window reads, paired
no-save/save typing, import, and UI frames during writes against a 3 GiB store.
Each resource scenario runs in a separate bounded process. The heavy-write probe
reports its injected writer pause separately and verifies that queued typing
survives. Metrics are mapped to Large Files, Search and Session Persistence;
unrelated missing scenarios do not erase their evidence.

## Registry preflight

`splens validate --config CONFIG` checks required measurement inventory and budgets.
The same preflight runs before `measure all` and `performance-review`. Required
Criterion names must be in the project manifest with authoritative metadata;
probe measurements must name an existing probe target and a positive limit.
Capacity and resource scenarios must be declared and budgeted. Removed split/tile
benchmarks and unbudgeted component diagnostics no longer gate promises. Capacity
limits now come from the project manifest; Rust fallback values classify rows only.

## Cold reads and aged storage

The resource suite builds a disposable 3 GiB store with 128 persisted revisions
and 128 archived tabs, then measures save, restore, close and forget operations.
A separate scenario evicts the app cache and requests Linux page-cache eviction
with `fadvise` before 128 reads during concurrent saves. Only reads with positive
physical `read_bytes` enter its cold p99; at least 100 verified reads and a real
concurrent save are required for proof. Unsupported eviction or cached reads stay
unverified. Counters cover the process, including concurrent saves, and do not
attribute device I/O to a particular thread. The 4 ms target comes from the
storage plan. Resource samples report write amplification when logical write
bytes and process write counters are available; unavailable counters stay null.

## Accepted promise baselines

After reviewing a complete, fresh run, use:

```console
splens accept-baseline --config splens.toml
splens compare-baseline --config splens.toml
```

Both commands accept `--baseline PATH`; the default is
`OUTPUT/baselines/accepted.json`. Both refuse a review whose run they cannot
establish as a full run of the promises: the review must record its run's scope
(`meta.run_scope`, written by `measure` since partial runs exist; older reviews
record none and are refused), the run must be `full`, of `promises`, `all` or
`all-with-flamegraphs`, carry no rows from other runs, have run every gate and
evaluated every promise, its plan digest must be that of a full run of the
project as it is now, and the run store (`--database`, else as `measure`) must
record that run as a finished full run with the same digest. So a subset edited
to claim "1 of 1 gates" fails the digest, and a review assembled from
complementary partial runs fails the store. `compare-session-baseline` judges
both archives on their own record (full, nothing carried, every gate run, every
promise evaluated): archives written before runs recorded their scope are
refused. Acceptance archives the previous snapshot and
requires complete real coverage. A measured budget failure can be accepted as an
observation without waiving its limit. Snapshots bind their contents and preserve
revision, environment, workload, fixture, backing and scope. Comparisons refuse
mismatched inventories or environments. By default a slowdown must exceed 20%
and have non-overlapping observed ranges to be called a regression. Regular
reviews compare against the default accepted snapshot automatically. A passing
promise with such a regression becomes `passing_but_regressed`; failing promises
remain failing. `baseline_comparison.json` contains explicit comparison results.

## Environment and measurement noise

Provenance records project, target and temporary-store filesystems, backing device,
I/O scheduler, CPU governors, AC/battery state and power profile. Stable identity
participates in freshness and baseline compatibility. Load, pressure and thermal
readings are separate before/after observations, so changing load cannot make
an otherwise fresh artifact stale. Unsupported OS counters remain null.

A fixed 256 KiB hash control runs before and after each producer. More than 25%
median drift or 1.5x within-control spread flags noise. Reviews preserve measured
failures but withhold a passing verdict for noisy evidence; baseline acceptance
and comparison reject noisy runs. Near-budget capacity and resource scenarios
(within 10%) get three independent launches. Search workflows combine repeated
raw trials, and near-budget Criterion rows get a targeted 50-sample repeat with
the first estimate archived. The repeat names the case by the exact id Criterion
recorded in `benchmark.json` (`--exact`): a bare id is a regular expression to
Criterion, and `tab_reorder_latency/1000` also selected `tab_reorder_latency/10000`.
A group-level `sample_size` in the bench source wins over `--sample-size` in
Criterion 0.8.2, so the samples the repeat took are read back from
`sample.json`. The row's `near_budget_repeat` says what happened: `confirmed`
(50 samples), `sample_size_not_honoured` (another count, such as the 10 that
`frame_budget` and `promise_latency` groups force today) or `not_rerun`; only a
confirmed repeat is a confirmed result. The run's Criterion manifest keeps the
same record under `near_budget_repeats`. Resource trials that straddle a limit are uncertain,
and scale proof cannot select only their fastest sample.

## Development frame cases

The editor frame suites (`editor_frames`, `frame_budget`) are also measured as
development cases: to compare builds while Scratchpad is developed, never as
promise evidence. They are not part of `measure promises` or `measure all`,
never a gate, never a baseline, and nothing a promise review reads.

- **Inventory.** Their cases are what each bench executable lists itself
  (Criterion's `--list`, which times nothing and builds no fixture), not the
  manifest's partial list. Each case is `development/SUITE/GROUP/PARAMETER`.
  A launch must produce exactly the ids it was asked for (`benchmark.json`
  `full_id` in its own Criterion directory), none missing and none extra.
- **Selection.** `--bench`, `--case` (exact ids) and `--case-glob` (a pattern
  over the listed ids, for development cases only), resolved against the
  lists before anything is timed, with the rules of partial runs (unions
  within a flag, intersections across, every value must match, status 2
  otherwise). A run that selects every listed case is `full`; any other is
  `partial` and writes only `runs/<run-id>/`; `--require-full` refuses a
  partial selection with status 4 after the build, before any launch.
- **Launch.** One build (`cargo bench --no-run`), the executables run
  directly with `--noplot`, each launch into a Criterion directory of its own
  (no earlier result is compared with or read), with
  `SCRATCHPAD_EDITOR_FRAMES_REPORT` always set to the launch's own file (by
  default the bench writes its report into the target directory of the
  checkout that built it), under the exclusive machine lock, between two
  readings of the hash control.
- **Recorded.** Per case: Criterion's samples (iterations and total time per
  sample), the statistic (the median over samples of the time per
  iteration, computed by the lens), Criterion's mean and interval, and the
  bench's own report (frame count, p50/p95/p99/max, over budget, Markdown on,
  the Markdown work counters, which the bench asserts stay zero for
  Markdown-off cases). `frame_cases.json` (schema `frame_cases`) and the
  store's step 4 tables, keyed by the executable's SHA-256; a frames run has
  no `run_item`, `case_result`, gate or promise rows, and the store refuses
  gate outcomes, promise outcomes and baselines for it (triggers).
- **Exit status.** 0; 1 a launch failed; 3 what a launch produced differs
  from the selection, or the hash control around the launches was noisy;
  2 and 4 as above.

## Interleaved A/B comparisons

`splens ab` compares two builds on development frame cases. It replaces
running one build's whole suite, then the other's, then both again in the
reverse order: there, drift between two 15-minute passes is most of what
the comparison reports. A/B results are development comparisons with the
same standing as development cases: never promise evidence, a gate or a
baseline (`run.kind` is always `partial`; the store refuses gate and
promise outcomes and baselines for the run).

- **Sides.** A checkout directory (built there through Cargo), a revision of
  the project (built in a detached checkout the lens makes under
  `--checkouts`, default `checkouts/` beside the store, and reuses; all such
  checkouts build into one shared target directory; the lens prints what
  they use on disk and never deletes a checkout), or prebuilt executables
  (`--base-exe`/`--candidate-exe [SUITE=]PATH`). Executables are identified
  by their SHA-256. A selected case one side does not list is reported, kept
  out of the comparison and stored as `missing`; the run then exits 3 unless
  `--allow-missing`.
- **Blocks and order.** The compared cases are split, suite by suite in
  listing order (the order Criterion runs them, the same on both sides),
  into blocks of about `--block-seconds` (60) of measurement per launch,
  sized from the store's history of the base executable, else from the
  windows. Each block runs as one process per side per half round, serially:
  base and candidate in an order drawn from the recorded seed for that block
  and round alone (so a resumed run draws the same), then the mirror order:
  ABBA or BAAB. Fixtures are built inside each process, outside any timed
  interval, as in every Criterion run.
- **Windows.** 1 s warm-up and 2 s measurement per case and launch are asked
  for on the command line; `--full-windows` asks for none (each suite's
  own). Criterion prefers windows a benchmark group sets itself, and
  `editor_frames` sets 1 s + 4 s per group, so it is measured at its own
  windows until Scratchpad moves them to its `criterion_group!` config. The
  lens checks each launch (`windows_honoured`: the samples' measured time is
  within half again of the window asked for) and says so; the windows are
  the same on both sides either way.
- **Statistic.** Per launch and case, the median over its samples of the time
  per iteration (robust to one sample a background burst hit, the same on
  both sides). A half round gives `ln(candidate / base)`; an ABBA round the
  mean of its two halves, which cancels a drift linear in launch order;
  rounds combine by the mean of their log ratios. The ratio candidate/base is
  reported, never a negated percentage. The halves where the base ran first
  and where the candidate ran first are also reported apart: an order effect
  shows there, and a case whose two orders differ by more than twice its
  threshold is listed.
- **Interval.** Paired over launch pairs, as the generic lens pairs launches:
  each half round's base and candidate launch is one pair, and the interval
  is Student's t (95%) over the pairs' log ratios, two per round. The
  variation that matters is between processes: on the editor frame suites
  one executable's launch medians differ by up to 30% from one process to
  the next while a launch's own samples agree within a percent, and an
  interval from within-launch samples decided 8 of 25 cases of an
  A-against-A run falsely. With one round there is one degree of freedom,
  so only a large, consistent difference is decided; when the machine has
  A-against-A history for the case (A/B runs computed the same way, same
  machine identity, both sides one executable), the pair variance of those
  launches is pooled with the run's, so a case whose noise is known can be
  decided after one round.
- **Verdict.** `same` when the interval lies inside ±T, `slower` or `faster`
  when it lies wholly outside, `undecided` otherwise; `failed` for a case
  without a complete round. T is the larger of 1% and the case's A-against-A
  spread on this machine (the largest deviation from 1 of its ratio in any
  finished A-against-A run of the same machine identity computed the same
  way); without such a run, 2%, and the output says so.
- **Rounds.** Every case gets one round; only `undecided` cases get another,
  up to `--rounds` (3). The rule reads the interval and the cap, never the
  point estimate; every round is kept and none is dropped for its result.
- **Quiet machine.** Before each block attempt the lens reads the machine
  (`environment::conditions`): CPU pressure `some avg10` above 5%, a
  one-minute load above half the logical CPUs, a machine with a battery off
  external power, or a thermal zone above 90 °C is not quiet. I/O pressure
  is read and recorded with every block but judged only with
  `--io-pressure-limit PERCENT`: on the laptop this was built on, kernel
  workers waiting on I/O held it at 50-95% while the disk was about 2% busy,
  so a default limit would have held every run. It then waits, without the machine lock, saying why once a
  minute, up to `--quiet-wait` (900 s), and otherwise stops with status 3; the
  blocks finished so far stay in the store. The reading and limits are kept
  with each block.
- **Noise during a block.** The hash control is read before and after each
  block attempt, under the exclusive lock, which is taken per block and
  released between blocks. A block whose control was noisy is repeated once;
  both attempts are kept, the repeat is used. The trigger is the control,
  never the result. Noisy twice: the repeat is used and the run exits 3.
- **Store and resume.** A block attempt's four launches, their cases and its
  row are committed in one transaction when it ends. A run whose process is
  gone or whose boot differs is marked abandoned on the next open.
  `--resume RUN` starts a new run with the old run's seed and blocks that
  copies the old run's committed blocks (marked `carried_from`, keeping the
  boot they ran in) when both sides' executables, the windows and the machine
  identity are equal, and runs the rest; otherwise it carries nothing and
  says why. A block interrupted inside ran again whole. A comparison with a
  carried block from another boot says that it spans a restart.
- **Exit status.** 0 no case `slower`; 1 a case `slower` (with any other
  reason printed); 2 usage; 3 not usable: a side lists a selected case the
  other does not, a launch failed or produced other cases than asked, a case
  has no complete round, the control was noisy twice, or the machine did not
  become quiet.
- **Recorded.** `runs/<run-id>/ab_comparison.json` (schema `ab_comparison`,
  printed with `--json`) and the store's `frame_run`, `frame_item`,
  `frame_launch`, `frame_result`, `ab_block` and `ab_verdict` rows.

## Fast screens

`splens measure promises --fast` (or one measuring producer: `slowspots`,
`frame-metrics`, `search-workflows`, `capacity`, `resources`) assumes
everything is fine: it measures every selected case once, compares each with
a frozen reference, and measures again only what it did not expect. A fast
screen is never promise evidence: it has no gate or promise outcome, no
baseline, no control reference, and nothing that reads history for a promise
run, a reference or an A/B threshold reads it.

- **Once.** One process per independent scenario or declared fixture group
  (whole, in declared order, every workload and correctness check kept), one
  Criterion estimate per exact id asking for 1 s warm-up and 2 s measurement,
  one trial per search workflow endpoint (`SCRATCHPAD_WORKFLOW_REPETITIONS=1`
  on that child only), each frame probe once. The fast protocol explicitly does
  not meet a manifest's `min_independent_launches`, the near-budget relaunch or
  the 50-sample near-budget repeat; the normal protocol keeps them all
  (`launches_wanted` in `producers/common/probe.rs`). Counts are never
  manufactured: a capacity launch's three internal repetitions stay three.
- **Observations.** Per coordinate (case, workload, metric): Criterion
  `mean_ns`; capacity, the median of the first launch's repetitions per
  workload; resources, the first launch's value at the budget's metric
  pointer per workload; workflows, the first trial (`first_trial_ms`), never a
  thirty-trial median; frame probes, `mean_ms`; and per case a `status`
  coordinate with its failure (kind, last completed and stalled workload).
  History is read with the same code from the store's artifacts, first launch
  only, so a near-budget relaunch never moves a reference.
- **Protocol.** A Criterion case's protocol is `criterion:1s+2s:mean` when its
  samples measured at most 3 s (the requested window was used) and
  `criterion:suite-windows:mean` otherwise; a normal run's are always the
  latter. Observations are compared only with a reference of the same
  protocol, so a case whose suite honours the short windows has no normal-run
  reference: it is unreferenced until a fast reference exists. (A group that
  fixes 1 s + 2 s itself, such as `promise_latency`'s, is indistinguishable and
  treated the same way.)
- **Frozen references.** Per coordinate, case definition (`case_def_id`),
  protocol and machine (`env_id`): `fast_reference` rows, pinned once and kept
  until a person pins another (`splens pin --run RUN [--case ...]`), which
  supersedes it; superseded references are kept. A fast observation never
  moves a reference. Without a pinned reference, the case's newest eligible
  normal-protocol run is pinned at first use. Eligible: on the same
  environment, finished and sealed, not asserted by an import, sources
  unchanged, the case selected under the same definition, and the producer
  that timed it quiet: hash control `stable` and within 1.10 between before
  and after, the machine quiet at both ends by the quiet-machine limits
  (load, CPU pressure, power, temperature). A failed run holds usable cases;
  the first artifact reporting a case decides (`slowspots` before the `search`
  reader). A verified import gives provisional references. A reference whose
  observation is older than 30 days is shown as stale and still compared. With
  no eligible history a case is `unreferenced`: judged on its budget only, and
  its first clean first-pass observation (no failure, its block not
  quarantined) becomes a provisional reference, marked so until pinned from a
  normal run.
- **Band.** In log space around the reference, inclusive. Floors 1.15 for
  Criterion (and development frames, A/B pairs) and 1.20 for probe scenarios;
  the manifest's `fast_band_floors` (`{"criterion": ..., "probe": ...}`) and
  `--band-floor KIND=FACTOR` set them. With eight or more eligible
  observations of one build (one source revision on the environment) in the
  latest twenty eligible runs, the larger of the floor and 2.5 robust standard
  deviations (1.4826 MAD) of their logs, frozen at pin time; above 1.5 the
  case is `unstable` and the band is held at 1.5.
- **Unexpected.** Outside the band, slower or faster; a budget category other
  than the reference's, either way, even inside the band; a workload the
  reference measured missing; a failure the reference did not have, a failure
  at another step, or a recovery. Being near a budget triggers nothing. A
  failure equal to the reference's (same kind, last completed and stalled
  workload) is `known`: shown every time, not repeated, and by itself not a
  reason for a nonzero exit.
- **Again.** After the first sweep, only the cases with an unexpected
  coordinate run again (with their fixture groups and indivisible producers,
  whose other cases are rerun but not scored). The same coordinate on the same
  side twice is `changed`; a second that disagrees asks for a third (two of
  three; `transient` when the two after the first are inside, `unresolved`
  when an opposite side is among them). Never more than three observations;
  every observation is kept (`fast_observation`); the decision is the vote. A
  new failure is not voted on: it goes to the full check.
- **Quarantine.** A producer whose first pass's hash control moved more than
  1.10 (or was noisy), or whose referenced cases fell outside on one side for
  more than a quarter of them (and at least two), is repeated once after a
  quiet machine. Only the replacement is scored; if it shows the same, those
  cases have been seen twice (the vote decides them). A scenario whose failure is
  already known is left out of the replacement: repeating it only waits out its
  time limit again.
- **Then the full check.** The cases left `changed`, `unresolved` or
  `new_failure` run once more as a normal partial run (exact-case selection,
  normal minima, windows and near-budget repeats, with their required
  companions; `--escalate-promises` takes every promise resting on one of them
  instead), a child run linked by `run.parent_run_id`, in its own directory.
  `--screen-only` prints its exact command instead. A fast observation is never
  a sample of the full check. Per coordinate the child's normal observation
  `confirms` (same side or category), `clears` (inside) or is `incomparable`
  (another protocol, opposite side, not measured).
- **Exit status.** 0: nothing new and adverse remains (known failures and
  unreferenced cases listed; a confirmed speedup reported). 1: a worsening the
  screen confirmed (unless its full check cleared it), a new failure (confirmed
  by its full check when one ran), or an unresolved case the full check
  confirmed. 3: unresolved, a failure seen once and not again, the machine not
  quiet, a producer that failed, the sources changed. 2 usage; 4
  `--require-full` (a fast screen is never full), before anything is built.
- **Written.** `runs/<run-id>/` only (each pass in `pass-N/`, a replacement in
  `pass-1-replacement/`), `fast-screen.json` (schema `fast_screen`) and
  `fast-screen.md`; the first and last lines of output say `FAST SCREEN`; the
  store's `run` row is always `partial` with a `fast_run` row, its
  observations and words in `fast_observation` and `fast_decision`, its new
  references in `fast_reference`. Its launches are not stored as `launch` rows,
  so no history read for a promise run, a plan's expected minutes or a control
  sees them.
- **Development frame cases and A/B.** `measure frames --fast` launches each
  suite's selected cases once asking for 1 s + 2 s, one block per suite, and
  compares each case's median per iteration with its frozen reference
  (machine identity, protocol `frames:<windows>:median`; a normal frames run
  gives a provisional one, since frames runs record no machine conditions in
  the store); unexpected cases run again alone (one launch of their suite);
  what stays changed runs as a normal `measure frames --case …` child.
  `ab --fast` runs one seeded AB or BA pair per block (two launches, not
  four) and compares each case's ratio candidate/base with a band centred on
  1 (1.15, wider from eight first A-against-A pairs of the case); flagged
  cases get their pair again in the mirrored order, then an independently
  drawn one; what stays changed or unresolved gets a fresh full-window ABBA
  round (`--rounds 1`) as a child A/B run, whose paired verdict confirms
  (same side), clears (`same`) or is incomparable. If one side used the
  requested windows and the other did not, the block is rerun with both at
  the suite's own windows. A fast A/B run is never resumed and never
  A-against-A history.
- **How wrong it can be.** For one coordinate with a correct reference, normal
  log errors of spread s and a band of factor k: an unchanged case is repeated
  with probability 2p, p = 1 - Φ(ln k / s), and still called changed with
  2p²(2 - p); a real ratio r is caught (called changed slower) with
  q²(2 - q), q = Φ((ln r - ln k) / s). `plan --fast` and `fast-screen.json`
  print these for the store's first A-against-A launch pairs on this machine
  (else stage L4's 25 recorded pairs, s = 0.0771): at 1.15 an unchanged case is
  repeated 7.0% of the time and persists 0.48%; +5%, +10% and +20% are caught
  3%, 14% and 65% of the time. **A quiet screen is not proof**: a 5% change is
  almost always missed and 10% usually is. Instruction counts (a later stage)
  can take the same reference, band, vote and full check with a band near 1.02.

## A quiet machine for every run

Every measuring command (`measure` and its fast screen, `measure frames`,
`ab`) checks the machine before each timed producer, launch or block, with the
machine lock released while it waits: CPU pressure (`some avg10`) at most 5%,
one-minute load at most half the logical CPUs, external power on a machine with
a battery, every thermal zone at most 90 °C (I/O pressure is recorded and judged
only with `ab --io-pressure-limit`: kernel workers hold it high on this laptop
with the disk idle). It says once a minute what it waits for and gives up after
`--quiet-wait` seconds (default 900) with exit status 3, timing nothing more.
After the lens's own builds (the first timed producer or block), after any busy
reading, and after waiting for the machine lock (another process just ran), it
cools down: the machine must read quiet twice, ten seconds apart. Under an
inherited shared lock a run refuses to time at once, before any wait.
`SPLENS_QUIET_CHECK=off` turns the check off for the lens's own integration
tests (stand-in probes on a machine that is building); every wait then says the
check is off and the readings record `quiet_check: off`.

The hash control around each timed producer (its median before and after) is
reported with its size even under the 1.25 that makes a producer noisy: at the
end of every run ("Hash control around each producer", marking those that moved
more than 1.10), in each gate row of the review (`control_drift`, and beside the
verdict in `promise-outcomes.md` from 1.05), and in `partial-outcomes.json` /
`.md`. A reader of a flipped verdict sees it beside the verdict. Neither the
1.25 invalidation limit nor any verdict rule changed.

## Machine lock

Timing needs the machine to itself. `splens measure` takes the machine lock
`${XDG_RUNTIME_DIR:-/tmp}/splens/machine.lock` (an `flock` the kernel frees when
the holder exits): shared while it builds and while a producer only reads and
reports, exclusive while a producer runs a bench executable, probe or its hash
controls, and released between producers so a waiting timing run of another
process can go. Builds and tests elsewhere take the same file shared (the
`heavy` script, `splens lock --shared -- CMD`); other timing takes it exclusively
(the `timing` script, `splens lock -- CMD`). A waiting run says on stderr which
processes hold the lock and gives up after `SPLENS_LOCK_WAIT_SECS` (default
7,200 s). A run started under the lock does not take it again: `splens lock`
sets `SPLENS_MACHINE_LOCK` for its command, and a lock an ancestor process holds
(plain `flock` in the scripts) is found in `/proc/locks`. Under an inherited
exclusive lock measure takes nothing; under an inherited shared lock it refuses
to time rather than wait for itself. `measure_run.json` records the lock under
`machine_lock` and every wait as a `lock_wait` span.

## Run store

Every `measure` run also writes its rows to the run store
([Run store](run-store.md)). The store is not evidence yet: the JSON files
and their sidecars decide every verdict, as before, and are written exactly as
before. The store never changes a verdict and never runs inside a timed
interval: it is opened, and the run's row inserted, before anything is
measured, and each producer's rows are written in one transaction after the
producer ends and the machine lock is released (`store_write` spans). A store
that cannot be opened or written stops the store writes, not the run: the run
writes its JSON, records the failure under `store` in `measure_run.json`, and
exits nonzero.

## Evolving project contracts

Maintenance diagnostics read scenario IDs and save requirements from the project
manifest. Dirty-save diagnostics and promise evidence share its exact revision,
retention and minimum full-history requirements; the archive preserves the
selected contract and its fingerprint. A copied probe can select its declaration
with `--manifest`. Cache proof compares owner-resident bytes with the per-owner
byte limit. Chunk counts remain diagnostics and never establish byte compliance.

The final path audit also removes the prepared buffer-construction stand-in for
many-file hydration, routes target-count search through the app query pipeline,
and makes production paste resource evidence replace direct-insert diagnostics.
Session fixtures seed different content for each document so an entire workspace
cannot deduplicate to a single tab body.

The implementation was checked with the lens test suite, all-target checks and
Clippy, plus release-probe smoke runs for unique store imports, production paste,
target-count search, store-backed frames, byte-cache accounting, dirty saves,
maintenance and physically verified cold reads. Smoke artifacts are in Scratchpad's
`target/splens-final-smoke`. These checks validate measurement behavior; they do
not replace a complete new `measure all` run or accept a performance baseline.
