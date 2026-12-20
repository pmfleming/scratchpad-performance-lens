-- Step 5 of the performance run store's schema: fast screens.
--
-- A fast run (`measure promises --fast`, `measure frames --fast`,
-- `ab --fast`) takes every selected case once, compares it with a frozen
-- reference, and repeats only what comes out unexpected. It is never
-- promise evidence: its run row is always `partial` (whatever it
-- selected), it has a `fast_run` row, and it can have no gate outcome,
-- promise outcome, baseline or control reference. Ordinary history,
-- controls, A-against-A priors and resumes leave fast runs out.

-- What a fast run is: the tool screened, how many cases, the floors of its
-- bands, and whether it only printed its full check.
CREATE TABLE fast_run(
    run_id TEXT PRIMARY KEY REFERENCES run(run_id),
    tool TEXT NOT NULL,
    selected INTEGER NOT NULL,
    floors TEXT NOT NULL,
    seed INTEGER,
    screen_only INTEGER NOT NULL
) STRICT;

-- A frozen reference: the value a coordinate (case, workload, metric) of a
-- case definition is compared with under one protocol on one machine,
-- pinned once (from a clean normal run, by a person, or provisionally from
-- a first fast observation) and kept until a person pins another, which
-- supersedes it; superseded references are kept.
CREATE TABLE fast_reference(
    reference_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES project(project_id),
    coordinate TEXT NOT NULL,
    case_id TEXT NOT NULL,
    definition TEXT NOT NULL,
    protocol TEXT NOT NULL,
    machine TEXT NOT NULL,
    value REAL,
    category TEXT,
    failure TEXT,
    half_width REAL NOT NULL,
    spread_observations INTEGER NOT NULL,
    unstable INTEGER NOT NULL,
    source_run_id TEXT REFERENCES run(run_id),
    origin TEXT NOT NULL CHECK(origin IN ('history', 'pinned', 'fast')),
    provisional INTEGER NOT NULL,
    observed_at REAL NOT NULL,
    pinned_at REAL NOT NULL,
    reason TEXT NOT NULL,
    -- The reference that replaced it; set in the same transaction that
    -- inserts that one (so not a foreign key, which would be checked before
    -- the successor exists).
    superseded_by TEXT
) STRICT;

-- Every observation a fast run took, in order: its pass (1 the sweep, 2
-- and 3 the repeats), its attempt (1 for a block repeated after it was
-- quarantined), what it showed, and whether it is scored (a sibling rerun
-- only because it shares a fixture, or a quarantined attempt, is not).
CREATE TABLE fast_observation(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    ordinal INTEGER NOT NULL,
    pass INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    coordinate TEXT NOT NULL,
    case_id TEXT NOT NULL,
    protocol TEXT NOT NULL,
    value REAL,
    category TEXT,
    failure TEXT,
    mark TEXT NOT NULL,
    scored INTEGER NOT NULL,
    detail TEXT,
    PRIMARY KEY(run_id, ordinal)
) STRICT;

-- The screen's word per coordinate, with its reference and band, every
-- observation it took, and the linked full check's result when one ran.
CREATE TABLE fast_decision(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    coordinate TEXT NOT NULL,
    case_id TEXT NOT NULL,
    reference_id TEXT REFERENCES fast_reference(reference_id),
    lower REAL,
    upper REAL,
    reason TEXT,
    word TEXT NOT NULL CHECK(word IN ('expected', 'unreferenced', 'known', 'changed', 'transient',
        'unresolved', 'new_failure', 'quarantined')),
    side TEXT,
    observations TEXT NOT NULL,
    child_run_id TEXT REFERENCES run(run_id),
    child_value REAL,
    child_verdict TEXT,
    agrees INTEGER,
    PRIMARY KEY(run_id, coordinate)
) STRICT;

CREATE UNIQUE INDEX fast_reference_current ON fast_reference(project_id, coordinate, definition, protocol, machine)
    WHERE superseded_by IS NULL;
CREATE INDEX fast_reference_by_case ON fast_reference(project_id, case_id, machine);

CREATE TRIGGER fast_run_insert BEFORE INSERT ON fast_run WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER fast_run_partial BEFORE INSERT ON fast_run WHEN (SELECT kind FROM run WHERE run_id = NEW.run_id) IS NOT 'partial'
    BEGIN SELECT RAISE(ABORT, 'a fast run is always partial'); END;
CREATE TRIGGER fast_run_update BEFORE UPDATE ON fast_run BEGIN SELECT RAISE(ABORT, 'fast_run rows are immutable'); END;
CREATE TRIGGER fast_run_delete BEFORE DELETE ON fast_run BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER fast_observation_insert BEFORE INSERT ON fast_observation WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER fast_observation_update BEFORE UPDATE ON fast_observation BEGIN SELECT RAISE(ABORT, 'fast_observation rows are immutable'); END;
CREATE TRIGGER fast_observation_delete BEFORE DELETE ON fast_observation BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER fast_decision_insert BEFORE INSERT ON fast_decision WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER fast_decision_update BEFORE UPDATE ON fast_decision BEGIN SELECT RAISE(ABORT, 'fast_decision rows are immutable'); END;
CREATE TRIGGER fast_decision_delete BEFORE DELETE ON fast_decision BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER fast_reference_kept BEFORE DELETE ON fast_reference BEGIN SELECT RAISE(ABORT, 'references are never deleted'); END;
CREATE TRIGGER fast_reference_frozen BEFORE UPDATE ON fast_reference
    WHEN OLD.superseded_by IS NOT NULL OR NEW.superseded_by IS NULL
        OR NEW.reference_id IS NOT OLD.reference_id OR NEW.project_id IS NOT OLD.project_id
        OR NEW.coordinate IS NOT OLD.coordinate OR NEW.definition IS NOT OLD.definition
        OR NEW.protocol IS NOT OLD.protocol OR NEW.machine IS NOT OLD.machine
        OR NEW.value IS NOT OLD.value OR NEW.category IS NOT OLD.category OR NEW.failure IS NOT OLD.failure
        OR NEW.half_width IS NOT OLD.half_width OR NEW.source_run_id IS NOT OLD.source_run_id
        OR NEW.origin IS NOT OLD.origin OR NEW.provisional IS NOT OLD.provisional
        OR NEW.pinned_at IS NOT OLD.pinned_at OR NEW.reason IS NOT OLD.reason
        OR NEW.case_id IS NOT OLD.case_id OR NEW.observed_at IS NOT OLD.observed_at
        OR NEW.spread_observations IS NOT OLD.spread_observations OR NEW.unstable IS NOT OLD.unstable
    BEGIN SELECT RAISE(ABORT, 'a reference is only ever superseded, once'); END;
-- A reference never comes from a fast run unless it says so (provisional).
CREATE TRIGGER fast_reference_from_fast BEFORE INSERT ON fast_reference
    WHEN EXISTS (SELECT 1 FROM fast_run f WHERE f.run_id = NEW.source_run_id) AND NEW.provisional = 0
    BEGIN SELECT RAISE(ABORT, 'a reference from a fast run is provisional'); END;

-- A fast run is never promise evidence.
CREATE TRIGGER gate_outcome_not_fast BEFORE INSERT ON gate_outcome WHEN EXISTS (SELECT 1 FROM fast_run f WHERE f.run_id = NEW.run_id)
    BEGIN SELECT RAISE(ABORT, 'a fast run has no gate outcomes'); END;
CREATE TRIGGER promise_outcome_not_fast BEFORE INSERT ON promise_outcome WHEN EXISTS (SELECT 1 FROM fast_run f WHERE f.run_id = NEW.run_id)
    BEGIN SELECT RAISE(ABORT, 'a fast run has no promise outcomes'); END;
CREATE TRIGGER baseline_not_fast BEFORE INSERT ON baseline WHEN EXISTS (SELECT 1 FROM fast_run f WHERE f.run_id = NEW.run_id)
    BEGIN SELECT RAISE(ABORT, 'a fast run is never a baseline'); END;
-- The other order: a run with promise evidence cannot become a fast run.
CREATE TRIGGER fast_run_no_evidence BEFORE INSERT ON fast_run
    WHEN EXISTS (SELECT 1 FROM gate_outcome g WHERE g.run_id = NEW.run_id)
        OR EXISTS (SELECT 1 FROM promise_outcome p WHERE p.run_id = NEW.run_id)
        OR EXISTS (SELECT 1 FROM baseline b WHERE b.run_id = NEW.run_id)
    BEGIN SELECT RAISE(ABORT, 'a run with promise evidence is not a fast run'); END;

-- Fast runs and what each screened.
CREATE VIEW fast_overview AS
SELECT r.run_id, datetime(r.started_at, 'unixepoch') AS started, r.status, f.tool, f.selected, f.screen_only,
       (SELECT COUNT(*) FROM fast_decision d WHERE d.run_id = r.run_id AND d.word = 'unreferenced') AS unreferenced,
       (SELECT COUNT(*) FROM fast_decision d WHERE d.run_id = r.run_id AND d.word = 'known') AS known,
       (SELECT COUNT(*) FROM fast_decision d WHERE d.run_id = r.run_id AND d.word IN ('changed', 'unresolved', 'new_failure')) AS flagged,
       (SELECT COUNT(*) FROM fast_decision d WHERE d.run_id = r.run_id AND d.word = 'changed' AND d.side = 'slower') AS changed_slower,
       (SELECT COUNT(*) FROM run c WHERE c.parent_run_id = r.run_id) AS full_checks
FROM run r JOIN fast_run f ON f.run_id = r.run_id;

-- The references fast screens compare with now.
CREATE VIEW fast_reference_current_view AS
SELECT x.reference_id, x.case_id, x.coordinate, x.protocol, x.value, x.category, x.half_width, x.origin, x.provisional,
       datetime(x.observed_at, 'unixepoch') AS observed, datetime(x.pinned_at, 'unixepoch') AS pinned, x.source_run_id, x.reason
FROM fast_reference x WHERE x.superseded_by IS NULL;
