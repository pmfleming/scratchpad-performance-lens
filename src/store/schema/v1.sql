-- Step 1 of the performance run store's schema.
--
-- A released step never changes: its SHA-256 is recorded in store_schema
-- when it is applied, and a store whose recorded checksum differs from the
-- lens's is refused. Later steps may only add (a table, an index, a view,
-- a trigger, a nullable column); anything else needs a migration.

-- Identity: one row per project, keyed as the quality lens keys them (the
-- repository's first root commit plus the project's directory in it, or
-- the canonical path outside Git), so clones and worktrees share history.
CREATE TABLE project(
    project_id TEXT PRIMARY KEY,
    root_commit TEXT,
    relative_root TEXT,
    name TEXT NOT NULL,
    first_seen_path TEXT NOT NULL
) STRICT;

-- Raw bytes, content-addressed: artifacts, sidecars, run records, probe
-- stderr and imported attachments, each stored once however often seen.
CREATE TABLE blob(
    sha256 TEXT PRIMARY KEY,
    length INTEGER NOT NULL,
    bytes BLOB NOT NULL
) STRICT;

-- The stable measurement environment: host, CPU, toolchain, governors,
-- power identity, filesystems, as one canonical JSON object.
CREATE TABLE environment(
    env_id TEXT PRIMARY KEY,
    host TEXT,
    os TEXT,
    arch TEXT,
    cpu TEXT,
    logical_cpus INTEGER,
    toolchain TEXT,
    identity TEXT NOT NULL
) STRICT;

-- What was measured: revision, content fingerprint and dirty state.
CREATE TABLE source(
    source_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES project(project_id),
    revision TEXT,
    source_fingerprint TEXT,
    dirty INTEGER,
    dirty_state TEXT
) STRICT;

-- The bytes a run launched, keyed by their SHA-256.
CREATE TABLE executable(
    sha256 TEXT PRIMARY KEY,
    length INTEGER NOT NULL,
    target TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('probe', 'bench'))
) STRICT;

-- One case's full definition, content-addressed: two runs compare a case
-- only where their definitions are equal.
CREATE TABLE case_def(
    case_def_id TEXT PRIMARY KEY,
    case_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('criterion', 'probe_measurements', 'capacity_budgets', 'resource_budgets')),
    tool TEXT NOT NULL,
    suite TEXT,
    group_name TEXT,
    parameter TEXT,
    budget REAL,
    metric TEXT,
    unit TEXT,
    contract TEXT,
    policy TEXT,
    definition TEXT NOT NULL
) STRICT;

-- Every promise and case the lens's registry and the project's manifest
-- defined when a run started; keyed by the hash of its rows.
CREATE TABLE inventory(
    inventory_id TEXT PRIMARY KEY,
    origin TEXT NOT NULL CHECK(origin IN ('read_at_run_start', 'reconstructed_at_import')),
    manifest_sha256 TEXT,
    metadata_sha256 TEXT,
    registry TEXT NOT NULL,
    case_count INTEGER NOT NULL,
    promise_count INTEGER NOT NULL
) STRICT;

CREATE TABLE inventory_case(
    inventory_id TEXT NOT NULL REFERENCES inventory(inventory_id),
    case_id TEXT NOT NULL,
    case_def_id TEXT NOT NULL REFERENCES case_def(case_def_id),
    PRIMARY KEY(inventory_id, case_id)
) STRICT;

-- Which cases a promise rests on, and in which role (benchmark, capacity,
-- resource, or scale:<target>).
CREATE TABLE inventory_promise(
    inventory_id TEXT NOT NULL REFERENCES inventory(inventory_id),
    promise_id TEXT NOT NULL,
    case_id TEXT NOT NULL,
    role TEXT NOT NULL,
    PRIMARY KEY(inventory_id, promise_id, case_id, role),
    FOREIGN KEY(inventory_id, case_id) REFERENCES inventory_case(inventory_id, case_id)
) STRICT;

-- One `splens db import` of a directory, keyed by the hash of what it read.
CREATE TABLE import_batch(
    import_id TEXT PRIMARY KEY,
    directory TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK(purpose IN ('reference', 'baseline', 'history')),
    revision TEXT,
    note TEXT,
    imported_at REAL NOT NULL,
    lens_version TEXT NOT NULL,
    account TEXT NOT NULL
) STRICT;

-- One measure invocation, or one imported run.
CREATE TABLE run(
    run_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES project(project_id),
    source_id TEXT REFERENCES source(source_id),
    env_id TEXT REFERENCES environment(env_id),
    inventory_id TEXT REFERENCES inventory(inventory_id),
    lens_version TEXT NOT NULL,
    lens_build TEXT,
    command TEXT NOT NULL,
    arguments TEXT NOT NULL,
    selection TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK(purpose IN ('measure', 'reference', 'baseline', 'history')),
    provenance TEXT NOT NULL CHECK(provenance IN ('recorded', 'verified_by_import', 'asserted_by_import')),
    parent_run_id TEXT REFERENCES run(run_id),
    import_id TEXT REFERENCES import_batch(import_id),
    host TEXT,
    pid INTEGER,
    boot_id TEXT,
    process_start INTEGER,
    started_at REAL NOT NULL,
    ended_at REAL,
    status TEXT NOT NULL CHECK(status IN ('running', 'completed', 'failed', 'abandoned')),
    error TEXT,
    source_check TEXT,
    store_seconds REAL,
    seal TEXT
) STRICT;

-- Every case of the run's inventory, measured or not.
CREATE TABLE run_item(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    case_id TEXT NOT NULL,
    case_def_id TEXT NOT NULL REFERENCES case_def(case_def_id),
    disposition TEXT NOT NULL CHECK(disposition IN ('selected', 'not_selected')),
    reason TEXT NOT NULL,
    producer TEXT,
    state TEXT NOT NULL CHECK(state IN ('pending', 'reported', 'not_reported', 'not_run')),
    PRIMARY KEY(run_id, case_id)
) STRICT;

-- One producer of a run, as measure_run.json records it.
CREATE TABLE producer_run(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    ordinal INTEGER NOT NULL,
    tool TEXT NOT NULL,
    artifact TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at REAL,
    elapsed_seconds REAL,
    unattributed_seconds REAL,
    error TEXT,
    criterion_cache_requested INTEGER,
    requested_scenarios TEXT,
    PRIMARY KEY(run_id, ordinal)
) STRICT;

-- The lens's own time: every span of the run record, flattened, with the
-- ordinal of its parent span.
CREATE TABLE run_phase(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    ordinal INTEGER NOT NULL,
    parent_ordinal INTEGER,
    producer TEXT,
    kind TEXT NOT NULL,
    label TEXT NOT NULL,
    started_seconds REAL NOT NULL,
    elapsed_seconds REAL NOT NULL,
    exclusive_seconds REAL NOT NULL,
    outcome TEXT,
    group_name TEXT,
    log TEXT,
    detail TEXT,
    PRIMARY KEY(run_id, ordinal)
) STRICT;

-- Machine conditions and the hash control at a boundary of the run, a
-- producer or a launch.
CREATE TABLE condition(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    scope TEXT NOT NULL CHECK(scope IN ('run', 'producer', 'launch')),
    subject TEXT NOT NULL,
    boundary TEXT NOT NULL CHECK(boundary IN ('before', 'after')),
    conditions TEXT,
    control TEXT,
    quality TEXT,
    PRIMARY KEY(run_id, scope, subject, boundary)
) STRICT;

-- Which executable a run built from which source, and where it lay.
CREATE TABLE executable_build(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    sha256 TEXT NOT NULL REFERENCES executable(sha256),
    source_id TEXT REFERENCES source(source_id),
    path TEXT NOT NULL,
    PRIMARY KEY(run_id, sha256)
) STRICT;

-- One launch of a probe or bench executable.
CREATE TABLE launch(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    ordinal INTEGER NOT NULL,
    producer TEXT,
    kind TEXT NOT NULL CHECK(kind IN ('probe', 'bench')),
    executable_path TEXT NOT NULL,
    executable_sha256 TEXT REFERENCES executable(sha256),
    arguments TEXT NOT NULL,
    group_name TEXT,
    started_at REAL,
    elapsed_seconds REAL,
    exit_code INTEGER,
    timed_out INTEGER,
    output_path TEXT,
    output_sha256 TEXT,
    output_length INTEGER,
    output_ends_with_newline INTEGER,
    stderr_path TEXT,
    stderr_sha256 TEXT REFERENCES blob(sha256),
    PRIMARY KEY(run_id, ordinal)
) STRICT;

-- The archived output of a launch, one row per line, verbatim.
CREATE TABLE event(
    run_id TEXT NOT NULL,
    launch INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    event TEXT,
    scenario TEXT,
    line TEXT NOT NULL,
    PRIMARY KEY(run_id, launch, ordinal),
    FOREIGN KEY(run_id, launch) REFERENCES launch(run_id, ordinal)
) STRICT;

-- One case as an artifact reports it.
CREATE TABLE case_result(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    artifact TEXT NOT NULL,
    case_id TEXT NOT NULL,
    inventory_case TEXT,
    measurement_status TEXT,
    budget_status TEXT,
    sample_count INTEGER,
    PRIMARY KEY(run_id, artifact, case_id)
) STRICT;

-- Every numeric statistic an artifact reports for a case: mean, median,
-- deviation, interval bounds, quantiles, budget probe, peaks.
CREATE TABLE summary(
    run_id TEXT NOT NULL,
    artifact TEXT NOT NULL,
    case_id TEXT NOT NULL,
    metric TEXT NOT NULL,
    value REAL NOT NULL,
    unit TEXT,
    PRIMARY KEY(run_id, artifact, case_id, metric),
    FOREIGN KEY(run_id, artifact, case_id) REFERENCES case_result(run_id, artifact, case_id)
) STRICT;

-- The samples behind a case: probe repetitions and Criterion's batches
-- (never single frame times; frame artifacts keep quantiles). `pointer` is a
-- JSON pointer into the stored artifact (or, for Criterion, the sample file
-- and index), where the sample's full object is.
CREATE TABLE sample(
    run_id TEXT NOT NULL,
    artifact TEXT NOT NULL,
    case_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    step INTEGER,
    repetition INTEGER,
    workload REAL,
    workload_unit TEXT,
    elapsed_ns REAL,
    iterations REAL,
    status TEXT,
    pointer TEXT NOT NULL,
    PRIMARY KEY(run_id, artifact, case_id, ordinal),
    FOREIGN KEY(run_id, artifact, case_id) REFERENCES case_result(run_id, artifact, case_id)
) STRICT;

-- Each gate's verdict as the review computed it (outcome_matrix).
CREATE TABLE gate_outcome(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    kind TEXT NOT NULL,
    gate_id TEXT NOT NULL,
    verdict TEXT,
    observation_status TEXT,
    budget TEXT,
    PRIMARY KEY(run_id, kind, gate_id)
) STRICT;

-- Each promise's outcome as the review computed it.
CREATE TABLE promise_outcome(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    promise_id TEXT NOT NULL,
    promise_health TEXT,
    coverage_status TEXT,
    coverage_score REAL,
    budget_misses INTEGER,
    ceilings_reached INTEGER,
    scale_failures INTEGER,
    max_latency_ms REAL,
    peak_working_set_bytes REAL,
    scale_checks TEXT,
    gaps TEXT,
    PRIMARY KEY(run_id, promise_id)
) STRICT;

-- Every file a run wrote or an import read, whole: name, role, hash and
-- schema version, so an export reproduces it byte for byte.
CREATE TABLE artifact(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    name TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('artifact', 'sidecar', 'run_record', 'criterion_manifest', 'attachment')),
    sha256 TEXT NOT NULL REFERENCES blob(sha256),
    schema_id TEXT,
    schema_version INTEGER,
    PRIMARY KEY(run_id, name)
) STRICT;

-- Every file an import read, and what became of it.
CREATE TABLE import_file(
    import_id TEXT NOT NULL REFERENCES import_batch(import_id),
    path TEXT NOT NULL,
    sha256 TEXT,
    length INTEGER NOT NULL,
    disposition TEXT NOT NULL CHECK(disposition IN ('run_file', 'launch_output', 'fragment', 'skipped')),
    run_id TEXT REFERENCES run(run_id),
    reason TEXT NOT NULL,
    PRIMARY KEY(import_id, path)
) STRICT;

-- An accepted baseline: a pointer at a run; superseded, never replaced.
CREATE TABLE baseline(
    baseline_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES project(project_id),
    name TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES run(run_id),
    accepted_at REAL NOT NULL,
    content_fingerprint TEXT,
    note TEXT,
    superseded_by TEXT REFERENCES baseline(baseline_id)
) STRICT;

-- A comparison of two runs and its per-case results.
CREATE TABLE comparison(
    comparison_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    base_run_id TEXT NOT NULL REFERENCES run(run_id),
    candidate_run_id TEXT NOT NULL REFERENCES run(run_id),
    created_at REAL NOT NULL,
    rules TEXT
) STRICT;

CREATE TABLE comparison_item(
    comparison_id TEXT NOT NULL REFERENCES comparison(comparison_id),
    case_id TEXT NOT NULL,
    metric TEXT NOT NULL,
    base REAL,
    candidate REAL,
    difference REAL,
    interval_low REAL,
    interval_high REAL,
    verdict TEXT,
    PRIMARY KEY(comparison_id, case_id, metric)
) STRICT;

CREATE INDEX run_by_project ON run(project_id, started_at);
CREATE INDEX run_by_source ON run(source_id);
CREATE INDEX run_running_by_host ON run(host) WHERE status = 'running';
CREATE INDEX run_item_by_case ON run_item(case_id, run_id);
CREATE INDEX case_result_by_case ON case_result(inventory_case, run_id);
CREATE INDEX summary_by_case ON summary(case_id, metric, run_id);
CREATE INDEX gate_outcome_by_gate ON gate_outcome(gate_id, run_id);
CREATE INDEX promise_outcome_by_promise ON promise_outcome(promise_id, run_id);
CREATE INDEX launch_by_executable ON launch(executable_sha256);
CREATE INDEX artifact_by_blob ON artifact(sha256);
CREATE INDEX import_file_by_blob ON import_file(sha256);
CREATE UNIQUE INDEX baseline_current ON baseline(project_id, name) WHERE superseded_by IS NULL;

-- History is evidence: content rows never change, a finished run never
-- changes, and nothing is deleted.
CREATE TRIGGER project_frozen BEFORE UPDATE ON project BEGIN SELECT RAISE(ABORT, 'project rows are immutable'); END;
CREATE TRIGGER project_kept BEFORE DELETE ON project BEGIN SELECT RAISE(ABORT, 'project rows are never deleted'); END;
CREATE TRIGGER blob_frozen BEFORE UPDATE ON blob BEGIN SELECT RAISE(ABORT, 'blob rows are immutable'); END;
CREATE TRIGGER blob_kept BEFORE DELETE ON blob BEGIN SELECT RAISE(ABORT, 'blob rows are never deleted'); END;
CREATE TRIGGER environment_frozen BEFORE UPDATE ON environment BEGIN SELECT RAISE(ABORT, 'environment rows are immutable'); END;
CREATE TRIGGER environment_kept BEFORE DELETE ON environment BEGIN SELECT RAISE(ABORT, 'environment rows are never deleted'); END;
CREATE TRIGGER source_frozen BEFORE UPDATE ON source BEGIN SELECT RAISE(ABORT, 'source rows are immutable'); END;
CREATE TRIGGER source_kept BEFORE DELETE ON source BEGIN SELECT RAISE(ABORT, 'source rows are never deleted'); END;
CREATE TRIGGER executable_frozen BEFORE UPDATE ON executable BEGIN SELECT RAISE(ABORT, 'executable rows are immutable'); END;
CREATE TRIGGER executable_kept BEFORE DELETE ON executable BEGIN SELECT RAISE(ABORT, 'executable rows are never deleted'); END;
CREATE TRIGGER case_def_frozen BEFORE UPDATE ON case_def BEGIN SELECT RAISE(ABORT, 'case_def rows are immutable'); END;
CREATE TRIGGER case_def_kept BEFORE DELETE ON case_def BEGIN SELECT RAISE(ABORT, 'case_def rows are never deleted'); END;
CREATE TRIGGER inventory_frozen BEFORE UPDATE ON inventory BEGIN SELECT RAISE(ABORT, 'inventory rows are immutable'); END;
CREATE TRIGGER inventory_kept BEFORE DELETE ON inventory BEGIN SELECT RAISE(ABORT, 'inventory rows are never deleted'); END;
CREATE TRIGGER inventory_case_frozen BEFORE UPDATE ON inventory_case BEGIN SELECT RAISE(ABORT, 'inventory_case rows are immutable'); END;
CREATE TRIGGER inventory_case_kept BEFORE DELETE ON inventory_case BEGIN SELECT RAISE(ABORT, 'inventory_case rows are never deleted'); END;
CREATE TRIGGER inventory_promise_frozen BEFORE UPDATE ON inventory_promise BEGIN SELECT RAISE(ABORT, 'inventory_promise rows are immutable'); END;
CREATE TRIGGER inventory_promise_kept BEFORE DELETE ON inventory_promise BEGIN SELECT RAISE(ABORT, 'inventory_promise rows are never deleted'); END;
CREATE TRIGGER import_batch_frozen BEFORE UPDATE ON import_batch BEGIN SELECT RAISE(ABORT, 'import_batch rows are immutable'); END;
CREATE TRIGGER import_batch_kept BEFORE DELETE ON import_batch BEGIN SELECT RAISE(ABORT, 'import_batch rows are never deleted'); END;
CREATE TRIGGER import_file_frozen BEFORE UPDATE ON import_file BEGIN SELECT RAISE(ABORT, 'import_file rows are immutable'); END;
CREATE TRIGGER import_file_kept BEFORE DELETE ON import_file BEGIN SELECT RAISE(ABORT, 'import_file rows are never deleted'); END;
CREATE TRIGGER comparison_frozen BEFORE UPDATE ON comparison BEGIN SELECT RAISE(ABORT, 'comparison rows are immutable'); END;
CREATE TRIGGER comparison_kept BEFORE DELETE ON comparison BEGIN SELECT RAISE(ABORT, 'comparison rows are never deleted'); END;
CREATE TRIGGER comparison_item_frozen BEFORE UPDATE ON comparison_item BEGIN SELECT RAISE(ABORT, 'comparison_item rows are immutable'); END;
CREATE TRIGGER comparison_item_kept BEFORE DELETE ON comparison_item BEGIN SELECT RAISE(ABORT, 'comparison_item rows are never deleted'); END;

CREATE TRIGGER baseline_kept BEFORE DELETE ON baseline BEGIN SELECT RAISE(ABORT, 'baseline rows are never deleted'); END;
CREATE TRIGGER baseline_frozen BEFORE UPDATE ON baseline
    WHEN OLD.superseded_by IS NOT NULL OR NEW.baseline_id IS NOT OLD.baseline_id OR NEW.project_id IS NOT OLD.project_id
        OR NEW.name IS NOT OLD.name OR NEW.run_id IS NOT OLD.run_id OR NEW.accepted_at IS NOT OLD.accepted_at
        OR NEW.content_fingerprint IS NOT OLD.content_fingerprint OR NEW.note IS NOT OLD.note
    BEGIN SELECT RAISE(ABORT, 'a baseline is only ever superseded, once'); END;

CREATE TRIGGER run_finished BEFORE UPDATE ON run WHEN OLD.status <> 'running'
    BEGIN SELECT RAISE(ABORT, 'a finished run is immutable'); END;
CREATE TRIGGER run_kept BEFORE DELETE ON run BEGIN SELECT RAISE(ABORT, 'runs are never deleted'); END;

CREATE TRIGGER run_item_insert BEFORE INSERT ON run_item WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER run_item_update BEFORE UPDATE ON run_item WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER run_item_delete BEFORE DELETE ON run_item BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER producer_run_insert BEFORE INSERT ON producer_run WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER producer_run_update BEFORE UPDATE ON producer_run WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER producer_run_delete BEFORE DELETE ON producer_run BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER run_phase_insert BEFORE INSERT ON run_phase WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER run_phase_update BEFORE UPDATE ON run_phase WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER run_phase_delete BEFORE DELETE ON run_phase BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER condition_insert BEFORE INSERT ON condition WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER condition_update BEFORE UPDATE ON condition WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER condition_delete BEFORE DELETE ON condition BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER executable_build_insert BEFORE INSERT ON executable_build WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER executable_build_update BEFORE UPDATE ON executable_build WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER executable_build_delete BEFORE DELETE ON executable_build BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER launch_insert BEFORE INSERT ON launch WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER launch_update BEFORE UPDATE ON launch WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER launch_delete BEFORE DELETE ON launch BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER event_insert BEFORE INSERT ON event WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER event_update BEFORE UPDATE ON event WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER event_delete BEFORE DELETE ON event BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER case_result_insert BEFORE INSERT ON case_result WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER case_result_update BEFORE UPDATE ON case_result WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER case_result_delete BEFORE DELETE ON case_result BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER summary_insert BEFORE INSERT ON summary WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER summary_update BEFORE UPDATE ON summary WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER summary_delete BEFORE DELETE ON summary BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER sample_insert BEFORE INSERT ON sample WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER sample_update BEFORE UPDATE ON sample WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER sample_delete BEFORE DELETE ON sample BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER gate_outcome_insert BEFORE INSERT ON gate_outcome WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER gate_outcome_update BEFORE UPDATE ON gate_outcome WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER gate_outcome_delete BEFORE DELETE ON gate_outcome BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER promise_outcome_insert BEFORE INSERT ON promise_outcome WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER promise_outcome_update BEFORE UPDATE ON promise_outcome WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER promise_outcome_delete BEFORE DELETE ON promise_outcome BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER artifact_insert BEFORE INSERT ON artifact WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER artifact_update BEFORE UPDATE ON artifact WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER artifact_delete BEFORE DELETE ON artifact BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;

-- Views for the questions people ask most.
CREATE VIEW run_overview AS
SELECT r.run_id, r.project_id, p.name AS project, r.selection, r.purpose, r.provenance, r.status,
       datetime(r.started_at, 'unixepoch') AS started, r.ended_at - r.started_at AS elapsed_seconds,
       s.revision, r.host, r.store_seconds,
       (SELECT COUNT(*) FROM run_item i WHERE i.run_id = r.run_id AND i.disposition = 'selected') AS selected_cases,
       (SELECT COUNT(*) FROM run_item i WHERE i.run_id = r.run_id) AS inventory_cases
FROM run r JOIN project p ON p.project_id = r.project_id LEFT JOIN source s ON s.source_id = r.source_id;

CREATE VIEW phase_time AS
SELECT run_id, kind, COUNT(*) AS spans, SUM(exclusive_seconds) AS exclusive_seconds
FROM run_phase GROUP BY run_id, kind;

CREATE VIEW promise_history AS
SELECT o.promise_id, r.project_id, o.run_id, datetime(r.started_at, 'unixepoch') AS started, r.purpose, r.provenance,
       s.revision, o.promise_health, o.coverage_status, o.budget_misses, o.ceilings_reached, o.scale_failures, o.max_latency_ms
FROM promise_outcome o JOIN run r ON r.run_id = o.run_id LEFT JOIN source s ON s.source_id = r.source_id;
