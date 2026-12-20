# scratchpad-performance-lens

Scratchpad-specific measurement JSON producers for the Overview, Telemetry, and
Performance dashboard tabs.

This repository owns producer logic only. It runs against a configured
Scratchpad checkout and writes JSON artifacts into that checkout's
`target/analysis` directory.

The lens is implemented entirely in Rust. There is no Python package, module
runner, or Python test harness in this repository.

The public dashboard contract is JSON. The highest-risk
`performance_review.json` contract and its scale-critical
`capacity_report.json` input are backed by Rust artifact structs and generated
JSON Schemas. The review still embeds raw evidence rows from other artifacts,
but branch-on fields such as promise health, scale-check status, capacity
ceilings, and capacity workloads are typed in Rust before serialization.

The dashboard is no longer owned by Scratchpad or by this lens. The sibling
`project-management-board` repository owns the React/TypeScript dashboard, task
catalog, local run API, and UI workflow that calls this lens. Scratchpad is now
only the Rust editor project under measurement: it provides app source, Cargo
targets, probe binaries, benches, and the artifact output directory.

## Quick Start

Create a config:

```toml
project_name = "scratchpad"
project_root = "../scratchpad"
output_dir = "target/analysis"
```

Run one producer:

```console
cargo run --bin splens -- measure search --config splens.toml
cargo run --bin splens -- measure search-workflows --config splens.toml
cargo run --bin splens -- measure performance-review --config splens.toml
cargo run --bin splens -- measure project-code --config splens.toml
```

Run the standard producer set:

```console
cargo run --bin splens -- measure all --config splens.toml
```

For development cycles focused on the seven promises, use `measure promises`.
It runs the same Criterion suites, frames, production search workflows, and
reports, with capacity/resource scenarios selected from the union of the promise
coverage and scale requirements. All required workload sizes and repetitions
remain unchanged. It omits unrelated capacity/resource diagnostics and code
history analysis. `measure all` retains the complete diagnostic suite. Each full
run replaces its producers' artifacts at the root of the output directory and keeps
a copy of everything it wrote in `runs/<run-id>/`.

For a targeted resource or capacity cycle, keep the full workload sweep and select scenarios:

```console
splens measure resources --scenario session_persist_cost --scenario session_restore_cost --config cycle.toml
splens measure capacity --scenario search_file_size_ceiling --config cycle.toml
```

This preserves budgets, validation, adaptive repetitions and provenance, and
records a `focused` selection in the artifact and requested scenarios in
`measure_run.json`. Unknown scenario IDs fail before launching a probe. It is a
partial run (below): it writes only `runs/<run-id>/` and leaves the root artifacts
as the last full run left them. `--scenario` is also supported by the opt-in
`residency` diagnostic; it is rejected for `promises` and other producers.

## Selecting part of a run

`splens plan` shows what a `measure` run would measure, build and launch, and how
long the run store's history says it takes; it builds, launches and writes
nothing. `--json` emits the plan (schema `selection_plan`).
`splens measure` takes the same flags and runs exactly what the plan shows:

```console
splens measure promises --promise many_tabs --promise search --config splens.toml
splens measure slowspots --bench promise_latency --case tab_reorder_latency/10000
splens measure promises --full --require-full    # a final check: refuses any partial selection
```

A run is `full` when it selects every case its tool measures in a full run,
otherwise `partial`; the kind is derived from the selection, never typed. A
partial run writes only `runs/<run-id>/` under the output directory (its
artifacts, sidecars, `measure_run.json` and its Criterion directory) and never
writes or removes a root artifact; it measures its selected cases exactly as a
full run does (Criterion by an exact-id filter into its own Criterion directory,
whose produced set must equal the selection; probe scenarios by `--scenario`,
fixture groups whole), and its last line of output is `PARTIAL: n of m gates
run`. `measure_run.json` records the run's `run_scope` (kind, plan digest, gate
count, the request). `--require-full` refuses a partial selection with status 4
before anything is built.

A partial run's review reports every promise it did not evaluate as
`not_evaluated` and every gate it did not run as `not_run` (distinct from
`unmeasured`). It writes `partial-outcomes.json` and `partial-outcomes.md` to its
directory: the count first, its verdicts, every gate not run beside the latest
full run's verdict, the comparison with the accepted baseline over what both
measured, and its exit status with the reasons: 0 every selected gate passed and
none regressed; 1 a gate failed or regressed or a producer failed; 2 usage; 3 the
measurement cannot decide (unmeasured or uncertain gates, noise, drifted
controls, changed sources); 4 `--require-full` on a partial selection. Full runs
keep their exit statuses. See [Measurement integrity](docs/measurement-integrity.md#partial-runs).


```console
splens plan promises --promise many_tabs --config splens.toml
splens plan promises --gate capacity_budgets/tab_count_ceiling --gate criterion/tab_reorder_latency
splens plan promises --tool capacity --tool resources
splens plan promises --tag frames                  # tags the project declares
splens plan slowspots --bench promise_latency --case tab_reorder_latency/10000
splens plan promises --promise search --exclude-gate capacity_budgets/search_file_size_ceiling
splens plan promises --full --json
```

- Every flag resolves to cases of the run's inventory (the project's manifest
  and benchmark metadata, and the lens's promise registry). Several values of
  one flag are a union; different flags intersect; the result is limited to
  what the tool measures in a full run; `--exclude-gate` removes. `--full`
  states the default and conflicts with every filter.
- `--promise` selects the promise's whole dependency closure: the cases the
  registry requires (benchmark keys, capacity and resource scenarios, those of
  its scale targets) and the latency cases associated with it by workload
  family or by frame mark, which its review also reads
  (`src/producers/review/dependencies.rs`). A run of only that closure gives
  the promise the review a full run gives it.
- Cases that run together come together: every member of a probe fixture
  group, in its declared order (shared state such as the aged store); every
  case of a producer that cannot run part of its cases (`frame-metrics`,
  `search-workflows`). A gate or case selected on its own is a diagnostic and
  completes no promise.
- `--gate` takes a gate id (`capacity_budgets/ID`, `resource_budgets/ID`,
  `probe_measurements/ID`, or `criterion/GROUP` for a Criterion group a promise
  requires); `--case` one exact case (an inventory id, a Criterion id
  `GROUP/PARAMETER`, or a probe scenario id); `--bench` a Criterion suite;
  `--tool` a producer of the run. There are no patterns.
- An unknown id, a value that matches nothing, a duplicate, an empty or
  impossible selection, or `--scenario` with a selection flag exits with status
  2 before anything is built.
- The plan's expected time is launch time from the store (this host's runs,
  else runs whose host was not recorded): a probe launch's time shared by its
  scenarios, a Criterion suite's time shared by its cases, a whole producer's
  time. Builds are not included. Without history it says so.

### What the project declares

None of these is part of a case's definition, and a project that declares
none works as before.

- `tags`: a list of names on an entry of `capacity_budgets`,
  `resource_budgets` or `probe_measurements` in
  `benches/measurement_manifest.json`, or on a Criterion group in
  `benches/benchmark_targets.json` or `benches/search_benchmark_targets.json`
  (every parameter of the group).
- `control`: `true` on such a manifest entry, or `control_parameters` (a list
  of declared parameters) on a Criterion group. A partial run also measures
  the declared controls, marked `control`.
- `criterion_marks`: a top-level manifest object marking, by group, Criterion
  groups whose metadata the project does not own (the lens's built-in fallback,
  which a project metadata entry would replace): `{"GROUP": {"tags": [..],
  "control_parameters": [..]}}`.
- `decided_failure_factor`: a number above 1, top-level in the manifest or on a
  `capacity_budgets` or `resource_budgets` entry (which wins). A probe launch
  stops once a finished repetition is over its budget by that factor; see
  [Decided failures](docs/measurement-integrity.md#decided-failures). Off when
  absent. Unlike the marks above, it is part of a case's definition (it changes
  what a run measures).
  Every gate measured at that factor times its budget or more (stopped or not,
  Criterion and workflow cases included) is highlighted at the top of
  `promise-outcomes.md`, `partial-outcomes.md` and `fast-screen.md`, at the end
  of the run's output, in the review's `factor_failures` and in the store's
  `factor_failures` view.

## A quiet machine for every run

Every measuring command waits for a quiet machine before each timed producer,
launch or block (CPU pressure, load, power, temperature; a cool-down of two quiet
readings ten seconds apart after builds and after waiting for the machine lock),
at most `--quiet-wait` seconds (default 900; then exit 3), and ends by printing
how the hash control moved around each timed producer. See
[A quiet machine for every run](docs/measurement-integrity.md#a-quiet-machine-for-every-run).

## Fast screens

Day to day, when everything is probably fine:

```console
splens plan promises --fast            # what it would run, each case's reference and band, minutes, error rates
splens measure promises --fast         # every case once; only the unexpected again; then a focused full check
splens measure promises --fast --screen-only   # the same, printing the full check instead of running it
splens pin --run RUN                   # make a clean normal run's first observations the references
splens measure frames --fast           # the editor frame suites once, then only the unexpected cases
splens ab --fast --base-exe … --candidate-exe …   # one AB or BA pair per block instead of ABBA rounds
```

A fast screen measures every selected case once (one process per scenario or
fixture group, Criterion at 1 s + 2 s, one workflow trial), compares each
coordinate with a frozen reference on this machine (1.15 either way for
Criterion, 1.20 for probes), repeats only what is outside its band, in another
budget category, missing or newly failing (two agreeing observations decide, a
third breaks a tie), and sends what stays changed or unresolved to a normal
partial run of just those cases. Its first and last lines say `FAST SCREEN`;
it writes only `runs/<run-id>/` (`fast-screen.json`, `fast-screen.md`) and is
never promise evidence. Exit 0 nothing new and adverse; 1 a confirmed
worsening or new failure; 3 unresolved or not usable; 4 with `--require-full`.
It will miss small changes: at 1.15 a +5% change is almost always missed and
+10% usually is; use a full run (or instruction counts) when a few percent
matter. See [Fast screens](docs/measurement-integrity.md#fast-screens).

## Development frame cases

The editor frame suites (`editor_frames`, `frame_budget`) can be measured as
development cases: every case each bench executable lists itself (Criterion's
`--list`), never part of a promise run, never a gate or a baseline.

```console
splens plan frames --case-glob 'editor_frame_table_*'     # builds and lists; times nothing
splens measure frames                                     # every listed case, once
splens measure frames --bench editor_frames --case editor_frame_scroll/prose
```

`--bench`, `--case` (exact ids) and `--case-glob` (`*` any run of characters,
`?` one; development cases only) select as for promise runs. One build, the
executables run directly with `--noplot` into Criterion directories the run
owns, `SCRATCHPAD_EDITOR_FRAMES_REPORT` always set to the run's own file. A
full run also leaves `frame_cases.json` (schema `frame_cases`) in the output
directory's root; a partial one writes only `runs/<run-id>/` and ends with
`PARTIAL: n of m listed cases run`. See
[Development frame cases](docs/measurement-integrity.md#development-frame-cases).

### Comparing two builds: `splens ab`

```console
# a stage: the commit before it against the working checkout, on the cases it touches
splens plan ab --base HEAD~1 --candidate . --case-glob 'editor_frame_table_*'
splens ab --base HEAD~1 --candidate . --case-glob 'editor_frame_table_*'
# prebuilt executables ([SUITE=]PATH; Cargo's editor_frames-<hash> names its suite)
splens ab --base-exe old/editor_frames --base-exe old/frame_budget \
          --candidate-exe new/editor_frames --candidate-exe new/frame_budget
splens ab … --resume RUN                # after an interruption: carries the complete blocks
```

The cases are split into blocks of about a minute of measurement; each block
runs as one process per side per half round, ABBA or BAAB from a recorded
seed, serially, each side's launch asking for 1 s + 2 s windows
(`--full-windows`: the suites' own). Per case it reports the ratio
candidate/base (the mean of the rounds' log ratios), a paired t interval over launch pairs, the
two orders apart, and a verdict against a threshold T (the larger of 1% and
the case's A-against-A spread on this machine, else 2%): `same`, `slower`,
`faster`, or `undecided`, which gets another round up to `--rounds` (3). It
waits for a quiet machine before each block (CPU pressure, load, power,
temperature; I/O pressure only with `--io-pressure-limit`) and takes the
machine lock per block. Exit status: 0 no case slower; 1 a case slower; 2 usage; 3 not usable
(a case listed by one side only without `--allow-missing`, a failed launch, a
noisy control twice, a machine that stayed busy). The comparison is in
`runs/<run-id>/ab_comparison.json` (schema `ab_comparison`; `--json` prints it)
and the run store. Run an A-against-A comparison (the same build on both
sides) once on a machine to give it a threshold history. See
[Interleaved A/B comparisons](docs/measurement-integrity.md#interleaved-ab-comparisons).

## Precise outcomes and residency diagnostics

The versioned project outcome contract names what finishes, what blocks the user,
the observed cache state, and the durability endpoint for every resource,
capacity, and workflow/frame probe gate. `store_uncontrolled` means the probe
does not establish cold, warm, or resident conditions. The original budgets,
workloads, repetition minima, and code-path requirements remain frozen.

```console
splens validate --config splens.toml
splens describe-promises --config splens.toml --output docs/promise-outcomes.md
splens measure residency --scenario search_file_size_ceiling --config diagnostic.toml
splens import-residency --input trials.json --config diagnostic.toml
splens measure-instructions --probe resource_probe --scenario session_persist_cost --config diagnostic.toml
```

`describe-promises` writes declarations with **unmeasured** verdicts. A review
writes `promise-outcomes.md` beside `performance_review.json`, with observed
endpoints, measured-sweep budget verdicts, and memory-observation coverage.
The JSON matrix has one row per gate with `shared_with` membership. Its unique
failure count deduplicates required gates across promises; legacy per-promise
counts remain available. A capacity failure above promised scale can contribute
to this measured-sweep count without proving a promise failed at its scale.

Residency and instruction measurements are opt-in diagnostics and cannot satisfy
promise gates. `measure all` and `measure promises` do not run them.
The residency runner/importer, result checks, memory-policy assessment and
classification are implemented. **Scratchpad has not yet implemented the full
`residency_probe` target.** Until it does, a residency run writes explicit missing
rungs and exits unsuccessfully; it does not substitute owned benchmarks or
invent memory/exposure data. Callgrind currently records whole-process counts,
including setup and teardown; per-phase counts require probe instrumentation.

See [the diagnostic protocol](docs/residency-diagnostics.md),
[generated promise declarations](docs/promise-outcomes.md), and
[implementation status](docs/promise-plan-implementation.md).

Project capacity/resource budgets may declare `min_independent_launches` (1–16).
The runner honors that floor even away from the adaptive repetition band, and
resource verdicts reject missing or inconsistent launch coverage. Each launch
still runs the complete selected workload sweep.

Projects can declare `probe_fixture_groups` by probe executable, with an ID and
an ordered list of scenario IDs per group. Only those explicit, disjoint families
share a process; focused selection still runs only requested members. The runner
uses the greatest launch minimum in the group and repeats the entire group when
any member is near its own budget. Samples retain `shared_fixture_group` and
`launch_scenarios`; raw stdout remains archived if output is incomplete. Shared
fixtures retain state across their declared sequence, so their provenance differs
from isolated launches. Scratchpad declares session-cost and aged-store families.

Capacity and resource samples retain controls before and after each independent
probe launch (including fixture setup). The review uses complete local controls
for each dependency; older artifacts fall back to the producer-wide interval.
Missing or noisy local controls cannot establish a stable promise. Whole-run
baseline acceptance retains its producer-wide checks. Control revision 3 warms
the fixed hash workload for 100 ms before seven batches of 16 hashes; noise
thresholds and application budgets are unchanged. Hash controls assess CPU
and timer variation. Disk-commit variability still needs phase-level inspection
and repeated runs, including a comparison against the previous code.

Resource artifacts include `scaling_diagnostics`: observed median time per unit
and adjacent workload multipliers, separated by unit and measurement scope.
Incomplete observed trials leave comparisons unknown. The CLI shows the last
step's change in time per unit when it is available. These diagnostics help
locate growth in work; they do not extrapolate capacity or override budgets.

Resource `storage_diagnostics` groups explicitly observed store settings, including
page size and the writer's cache pragma. Missing settings remain missing; invalid
or assumed defaults cannot become observations. Multiple formats stay distinct,
which matters when new-store tuning leaves existing databases unchanged.

Export artifact schemas:

```console
cargo run --bin splens -- schema export --output schemas
```

Telemetry payloads are generated on demand:

```console
cargo run --bin splens -- telemetry --config splens.toml
```

After installation, the same CLI is exposed as both `splens` and
`scratchpad-performance-lens`.

```console
cargo install --path .
splens catalog --config splens.toml
```

## Session diagnostics

The Rust CLI also owns the session migration helpers formerly kept as Python
scripts in Scratchpad:

```console
splens compare-session-baseline BASELINE_RUN CURRENT_RUN --require-all-promises
splens measure-large-dirty-save --binary /absolute/path/to/resource_probe --output NEW_RUN_DIR --launches 3
splens measure-session-maintenance --binary /absolute/path/to/resource_probe --output NEW_RUN_DIR --launches 3
```

These are opt-in diagnostics, not part of `measure all`. They compare archived
reports or run an explicitly selected, already-built Scratchpad probe. See
[Session diagnostics](docs/session-diagnostics.md) for archive formats, failure
semantics, and migration examples.

## Artifact Contracts

Generated schemas are written with:

```console
splens schema export --output schemas
```

Current schema output:

- `schemas/performance_review.schema.json`
- `schemas/capacity_report.schema.json`
- `schemas/index.json`

`capacity_report.json` separates synthetic workload setup from the measured
operation. `samples[].setup_elapsed_ms` reports fixture construction, while
`samples[].elapsed_ms` is the value compared with the capacity threshold;
`samples[].measurement_scope` identifies prepared operations versus end-to-end
workloads. Capacity thresholds use the successful-trial median, with at least
three complete, uniquely identified repetitions required to demonstrate success.
Each sample also reports `elapsed_min_ms`, `elapsed_max_ms`, `repetition_count`,
`expected_repetition_count`, `successful_repetition_count`, `failure_count`,
`complete`, and `raw_repetitions`. Timing fields are nullable when no successful
trial exists. Any failed repetition remains a failure regardless of the median;
resource peaks include all repetitions. Staged
workflows can additionally report `background_completion_ms`, keeping the
first-visible threshold separate from eventual hydration or shell installation.
Such samples require `completed_workload_value` to match the requested workload;
a timed-out wait is not background completion.

`performance_review.json` carries a typed contract for the dashboard-facing
scenario matrix:

- `promise_health`: `pass`, `at_risk`, `fail`, or `unmeasured`
- `coverage_status`: `covered`, `thin`, or `missing`
- `scale_checks[].status`: `met`, `missing`, `unmeasured`, or
  `failed_before_promise`
- `scale_checks[].ceiling_status`: `not_reached`, `failed_after_promise`,
  `failed_before_promise`, or `unmeasured`
- `synthetic_evidence`: whether fallback/synthetic evidence contributed to the
  scenario health decision

Criterion budget thresholds are treated as authoritative only when they come
from Scratchpad-owned benchmark metadata JSON. Built-in metadata can still
classify older or missing benchmark rows, but built-in thresholds are marked
`stale_budget_risk: true` and do not drive budget pass/fail judgment. Criterion
budgets use the mean confidence interval: wholly below the budget is `pass`,
wholly above is `fail`, overlap is `uncertain`, and missing authority/intervals
is `unmeasured`. `dispersion_upper_ns` and `dispersion_lower_ns` are explicitly
mean ± two standard deviations, not latency percentiles.

`resource_profiles.json` separates prepared setup from measured work where a
scenario requires expensive fixture construction or indexing. Cache-oriented
rows expose `retained_file_chunks`, `file_chunk_cache_limit`, and
`cache_bound_held` per sample, plus scenario-level `cache_bound_violations`, so
a low peak heap is not the only evidence that eviction is working. Explicit
resource-contract violations and failed resource samples count as review budget
misses instead of remaining passive diagnostics.

`frame_metrics.json` separates two frame concepts:

- Existing `frame_metrics` rows are annotated as `measurement_scope:
  measured_frame_path_cpu` and `metric_role:
  theoretical_frame_production_capacity`. Their `theoretical_fps_p99` value is
  `1000 / p99_ms`, useful for saying how much isolated frame-path work fits in
  a frame budget.
- If Scratchpad defines a `realistic_frame_metrics` binary target, `splens
  measure frame-metrics` also runs it and preserves its explicit scope. The
  current Scratchpad probe reports `end_to_end_event_to_tessellation`: wheel
  event construction, app update, layout, paint generation, and egui
  tessellation. It explicitly reports `present_included: false`; GPU upload,
  render submission, compositor, present, and vsync must not be inferred from
  that result. A future real-window probe should set `present_included: true`
  only when the stop point is an actual present/frame callback.

## Measurement Integrity

See [Measurement integrity and migration](docs/measurement-integrity.md) for the
full contracts, validation rules, and remaining measurement boundaries.

## Run store

Every `measure` run also writes its rows to a Turso database, one per machine
(`$XDG_STATE_HOME/splens/perf.db`, or `--database PATH`, or `database = "path"`
in the config file); the JSON files stay the source of truth.
`splens db path | init | info | check | runs | query | import | export` work with
it.
See [Run store](docs/run-store.md) for its schema, the rules that keep history
intact, and what Turso 0.8.3 supports.
The [end-to-end Scratchpad investigation](docs/scratchpad-performance-investigation.md)
records actual full runs, measured improvements, discovered probe failures, and
remaining budget violations.

- Every producer writes a `.json.provenance.json` sidecar binding its artifact
  contents to the measured checkout, toolchain, host, relevant environment,
  lens executable, and run time. Evidence expires after 24 hours. Missing,
  changed, failed, or stale evidence does not prove a promise. The selected
  producer's previous artifact and sidecar are removed before invocation in a full
  run, so an early failure cannot refresh old partial evidence; a partial run
  never writes or removes a root file. Each producer run shares a
  lazy context snapshot, captured after any build/benchmark work; the next producer
  gets a fresh snapshot because builds can change inputs such as `Cargo.lock`.
- Scratchpad owns `benches/measurement_manifest.json`, listing expected Criterion
  suites and workload parameters. A fresh run must produce every declared row.
  `--skip-bench` requires matching, unexpired lens-generated Criterion manifests;
  arbitrary pre-existing Criterion caches are unverified, not zero-latency data.
  Only manifest-listed entries are collected. Unlisted leftovers are ignored;
  missing, modified or corrupt listed entries still fail validation.
- Required operation IDs are evaluated individually. `available_count`,
  `valid_count`, `expected_count`, and `missing_evidence` explain coverage.
  Diagnostic profiles are optional and must actually be available to count.
- Scale checks use successful, within-budget samples for **every required
  capacity operation**, never failed attempts or an unrelated resource row.
  `headroom_workload` is demonstrated success minus the promised minimum.
- `search-workflows` measures production query dispatch, first result delivered,
  first result tessellated, and completion using independent prepared fixtures.
  It defaults to 30 repetitions, with all-tabs coverage up to 10,000 targets.
  `SCRATCHPAD_WORKFLOW_REPETITIONS` and `SCRATCHPAD_WORKFLOW_MAX_TARGETS` can
  reduce a smoke run; fewer than 30 repetitions cannot produce a passing budget.
  Budgets and minimum fixture sizes come from Scratchpad's measurement manifest.
  Reduced fixtures remain diagnostic, with an `unmeasured` promise budget even
  when their observed timings pass. The lens checks raw match counts, byte counts,
  operation timings, and summaries against that contract before reporting.
  First-render rows also summarize per-trial delivery-to-tessellation intervals,
  editor layout time/input bytes, and rendered/skipped search-result groups when
  supplied by the probe. Missing counters remain unknown; these diagnostics do
  not alter budgets. The render interval is calculated within each trial before
  aggregation, rather than subtracting unrelated percentile or median values.
- Process CPU, RSS, I/O, faults, and open-file counters are preserved where
  supported. Unsupported counters remain null. RSS high-water is explicitly
  process-lifetime; allocator live bytes are absolute with an interval baseline.
  Missing saturation evidence produces `unknown`, never an assumed CPU bottleneck.
- Resource probe IDs are declared by Scratchpad in
  `benches/measurement_manifest.json` under `probes.resource_probe`. Missing
  scenarios fail the run but preserve valid samples in a partial artifact.
  Resource gaps close only with successful, correctly scoped measurements at
  the required workload and with all required metrics. Session phase timings
  are numeric data, not just formatted labels. Resource-backed scale targets use
  contract-complete successful workloads, not an invented resource latency budget.
  Resource rows expose `demonstrated_workload` and `scale_evidence_basis`; separate
  authoritative latency measurements still gate the session promise. A fresh
  capacity artifact with an incompatible schema fails review explicitly rather
  than being silently interpreted as an empty report.
- Frame p95 and p99 budgets both affect promise health. Histogram resolution,
  overflow and percentile method remain visible; headless work never implies
  display presentation. Speed-report triage counts unknown evidence separately.
- Probe executables come from Cargo compiler-artifact messages, respecting
  workspace, `.cargo/config.toml`, and `CARGO_TARGET_DIR` configuration.

**Migration:** regenerate measurements and export schemas after upgrading. Old
artifacts without provenance are intentionally unverified. Dashboard consumers
must support nullable timing/ceiling fields and explicit unknown/uncertain
statuses; they must not coerce those states to zero or passing.

## Boundary

Included here:

- performance and capacity report producers
- archived session comparisons and independent dirty-save probe orchestration
- overview code metrics producer
- flamegraph index producer
- telemetry payload helpers
- shared performance metadata
- generated schema export for typed artifact contracts
- Rust integration tests for the CLI contract

Owned by `project-management-board`:

- dashboard UI and local web server
- task catalog and run orchestration
- calls into `scratchpad-performance-lens` and `rust-quality-lens`

Still in Scratchpad:

- Rust probe binaries and Criterion benches that compile against the Scratchpad crate
- packaging and app runtime code
- `target/analysis` as the local artifact destination

## Development

```console
cargo fmt
cargo check --all-targets
cargo clippy --all-targets
cargo test
```

A Nix development shell is also available through `nix develop`; with direnv
installed, `direnv allow` loads the checked-in flake automatically.

Measure producers write their artifact before returning a probe failure. A
single-tool run exits nonzero when its probe fails. Multi-producer runs continue
through all selected tools, including `speed-report` and `performance-review`,
then return one combined nonzero result. `--fail-on-slow` also makes slowspots
or search threshold violations nonzero. Artifact write/configuration failures
remain nonzero as usual.

`measure slowspots` runs Scratchpad's `search_speed`, `frame_budget`, and
`promise_latency` Criterion suites; `measure search` runs `search_speed`.
`measure all` reuses suites already run by an earlier producer instead of
running `search_speed` twice after a successful producer. Pass `--skip-bench`
to read existing, provenance-validated Criterion output only. It does not skip
standalone probes such as `search-workflows`, capacity, resources, or frames.
Before its first producer, `measure` builds every probe it will launch with one
`cargo build --release` and every bench target with one `cargo bench --no-run`,
takes the executables from Cargo's messages, records their SHA-256 and length
in `measure_run.json`, and runs the bench executables directly with `--noplot`
(Criterion's HTML and SVG plots are not drawn; its JSON output is unchanged).
The provenance context (the hash of every tracked source and the measurement
identity) is computed once per run and again at its end; a run whose sources
changed in between says so in `measure_run.json` (`source_check`), withdraws its
artifacts as evidence and exits nonzero.
`--fail-on-slow` applies only to slowspots/search, and `--index-only` applies
only to flamegraphs; the CLI rejects either flag when no selected producer can
use it.

Each measurement invocation writes `measure_run.json` with per-producer wall
time, execution status, errors, and whether Criterion cache reuse was requested.
The report is updated between producers, so an interrupted run retains its
completed costs and identifies the active producer. These costs include build,
fixture setup, probes, and reporting; they are diagnostics for improving the
lens, not application latency or promise evidence. A completed execution still
does not imply that performance budgets passed.

Below the producers, `measure_run.json` (schema `measure_run`, version 2)
records monotonic spans of the lens's own work: each Cargo build with Cargo's
`fresh` flag per project target, each bench executable run and near-budget
repeat, each probe launch with its fixture group and archived log, the hash
controls and condition readings, source hashing, analysis, artifact and
provenance writes, and `cargo metadata` calls. Spans nest: `elapsed_seconds`
includes children, `exclusive_seconds` does not. `phase_totals` sums exclusive
seconds per kind; with each producer's `unattributed_seconds` (its in-process
analysis and bookkeeping) and the run's own `unattributed_seconds` it adds up to
the run's `elapsed_seconds`.

```console
cargo run --bin splens -- measure search --skip-bench --config examples/scratchpad.toml
```

Timing runs alone on the machine. `splens lock [--shared] [--wait-secs N] -- CMD…`
runs a command under the machine lock `${XDG_RUNTIME_DIR:-/tmp}/splens/machine.lock`:
exclusive for timing, `--shared` for builds and tests. `measure` takes the same
lock itself (shared while building, exclusive while a producer launches bench
executables or probes, released between producers) and does not take it again
when it runs under one: `splens lock` sets `SPLENS_MACHINE_LOCK`, and a lock held
by an ancestor `flock` is found in `/proc/locks`. See
`docs/measurement-integrity.md` (Machine lock).

For repository-quality metrics, run a sibling `rust-quality-lens` checkout
from this workspace (adjust the relative path if needed):

```console
cargo run --manifest-path ../rust-quality-lens/Cargo.toml --bin rqlens -- catalog
cargo run --manifest-path ../rust-quality-lens/Cargo.toml --bin rqlens -- measure all
```

RQL writes quality, correctness, locality, leverage, and architecture-map
artifacts into this repository's `target/analysis` directory. The architecture
map treats `slowspots.json` as optional; if this Scratchpad-specific performance
artifact has not been produced, map-level `performance_risk` and `total_score`
remain unknown rather than being scored as zero.

For before/after resource or capacity comparisons, set
`SPLENS_MIN_INDEPENDENT_LAUNCHES=3` (1–16). This raises the manifest's
minimum; every launch, including failures and noisy controls, remains in the
artifact. The sampling policy is part of measurement identity. Controls use
100 ms warm-up and seven batches of 16 hashes to reduce timer and scheduler
noise; operation timings and budget thresholds are unchanged.
