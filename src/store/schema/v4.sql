-- Step 4 of the performance run store's schema: development frame cases
-- (`measure frames`) and interleaved comparisons of two builds (`splens ab`).
--
-- These are development measurements, never promise evidence: a run that
-- writes them has a `frame_run` row, `run.kind = 'partial'` for every A/B
-- run, no `run_item`, `case_result`, `gate_outcome` or `promise_outcome`
-- rows, and nothing here is read by a promise review, a baseline or a
-- comparison of promise runs. Case rows are keyed by the SHA-256 of the
-- executable that measured them, so other per-executable data (instruction
-- counts) can join them later.

-- What a frames or A/B run measured with: its listing, windows, statistic,
-- machine identity and, for A/B, its sides, seed, rounds and threshold.
CREATE TABLE frame_run(
    run_id TEXT PRIMARY KEY REFERENCES run(run_id),
    purpose TEXT NOT NULL CHECK(purpose IN ('frames', 'ab')),
    listing_digest TEXT NOT NULL,
    windows TEXT NOT NULL,
    statistic TEXT NOT NULL,
    machine_identity TEXT NOT NULL,
    seed INTEGER,
    rounds_cap INTEGER,
    block_seconds REAL,
    threshold_floor REAL,
    sides TEXT,
    blocks TEXT,
    resumed_from TEXT REFERENCES run(run_id)
) STRICT;

-- Every case the executables listed, selected or not, and why.
CREATE TABLE frame_item(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    case_id TEXT NOT NULL,
    suite TEXT NOT NULL,
    criterion_id TEXT NOT NULL,
    disposition TEXT NOT NULL CHECK(disposition IN ('selected', 'not_selected', 'missing')),
    reason TEXT NOT NULL,
    PRIMARY KEY(run_id, case_id)
) STRICT;

-- One launch of a bench executable: which side, block, round and half it
-- was, and whether it was carried from an interrupted run.
CREATE TABLE frame_launch(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    ordinal INTEGER NOT NULL,
    block INTEGER NOT NULL,
    round INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    half INTEGER NOT NULL,
    position INTEGER NOT NULL,
    side TEXT NOT NULL CHECK(side IN ('measured', 'base', 'candidate')),
    suite TEXT NOT NULL,
    executable_sha256 TEXT NOT NULL,
    arguments TEXT NOT NULL,
    started_at REAL NOT NULL,
    seconds REAL NOT NULL,
    exit_code INTEGER,
    timed_out INTEGER NOT NULL,
    windows_honoured INTEGER,
    carried_from TEXT,
    PRIMARY KEY(run_id, ordinal)
) STRICT;

-- One case as one launch measured it: Criterion's samples and estimates
-- and the bench's own frame report.
CREATE TABLE frame_result(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    launch INTEGER NOT NULL,
    case_id TEXT NOT NULL,
    executable_sha256 TEXT NOT NULL,
    suite TEXT NOT NULL,
    criterion_id TEXT NOT NULL,
    sample_count INTEGER NOT NULL,
    iterations TEXT NOT NULL,
    times_ns TEXT NOT NULL,
    median_ns REAL NOT NULL,
    mean_ns REAL,
    mean_lower_ns REAL,
    mean_upper_ns REAL,
    std_dev_ns REAL,
    frame_count INTEGER,
    p50_ms REAL,
    p95_ms REAL,
    p99_ms REAL,
    max_ms REAL,
    over_budget INTEGER,
    markdown INTEGER,
    markdown_work TEXT,
    markdown_work_zero INTEGER,
    PRIMARY KEY(run_id, launch, case_id),
    FOREIGN KEY(run_id, launch) REFERENCES frame_launch(run_id, ordinal)
) STRICT;

-- One ABBA (or BAAB) round of one block: its order, the hash control and
-- conditions around it, and whether the comparison uses it.
CREATE TABLE ab_block(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    block INTEGER NOT NULL,
    round INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    suite TEXT NOT NULL,
    cases TEXT NOT NULL,
    schedule TEXT NOT NULL CHECK(schedule IN ('ABBA', 'BAAB')),
    control_status TEXT NOT NULL CHECK(control_status IN ('stable', 'noisy', 'unknown')),
    control TEXT NOT NULL,
    conditions TEXT NOT NULL,
    boot_id TEXT,
    used INTEGER NOT NULL,
    carried_from TEXT,
    PRIMARY KEY(run_id, block, round, attempt)
) STRICT;

-- Each compared case's result: ratio candidate/base, its paired interval,
-- the two orders, the threshold and the verdict.
CREATE TABLE ab_verdict(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    case_id TEXT NOT NULL,
    suite TEXT NOT NULL,
    criterion_id TEXT NOT NULL,
    rounds INTEGER NOT NULL,
    ratio REAL,
    lower REAL,
    upper REAL,
    base_first_ratio REAL,
    candidate_first_ratio REAL,
    threshold REAL NOT NULL,
    threshold_source TEXT NOT NULL,
    verdict TEXT NOT NULL CHECK(verdict IN ('same', 'slower', 'faster', 'undecided', 'missing', 'failed')),
    note TEXT,
    PRIMARY KEY(run_id, case_id)
) STRICT;

CREATE INDEX frame_result_case ON frame_result(case_id, executable_sha256);
CREATE INDEX ab_verdict_case ON ab_verdict(case_id, run_id);

CREATE TRIGGER frame_run_insert BEFORE INSERT ON frame_run WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER frame_run_update BEFORE UPDATE ON frame_run BEGIN SELECT RAISE(ABORT, 'frame_run rows are immutable'); END;
CREATE TRIGGER frame_run_delete BEFORE DELETE ON frame_run BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER frame_run_not_promise BEFORE INSERT ON frame_run WHEN NEW.purpose = 'ab' AND (SELECT kind FROM run WHERE run_id = NEW.run_id) IS NOT 'partial'
    BEGIN SELECT RAISE(ABORT, 'an A/B run is never a full run'); END;
CREATE TRIGGER frame_item_insert BEFORE INSERT ON frame_item WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER frame_item_update BEFORE UPDATE ON frame_item BEGIN SELECT RAISE(ABORT, 'frame_item rows are immutable'); END;
CREATE TRIGGER frame_item_delete BEFORE DELETE ON frame_item BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER frame_launch_insert BEFORE INSERT ON frame_launch WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER frame_launch_update BEFORE UPDATE ON frame_launch BEGIN SELECT RAISE(ABORT, 'frame_launch rows are immutable'); END;
CREATE TRIGGER frame_launch_delete BEFORE DELETE ON frame_launch BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER frame_result_insert BEFORE INSERT ON frame_result WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER frame_result_update BEFORE UPDATE ON frame_result BEGIN SELECT RAISE(ABORT, 'frame_result rows are immutable'); END;
CREATE TRIGGER frame_result_delete BEFORE DELETE ON frame_result BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER ab_block_insert BEFORE INSERT ON ab_block WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER ab_block_update BEFORE UPDATE ON ab_block BEGIN SELECT RAISE(ABORT, 'ab_block rows are immutable'); END;
CREATE TRIGGER ab_block_delete BEFORE DELETE ON ab_block BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
CREATE TRIGGER ab_verdict_insert BEFORE INSERT ON ab_verdict WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER ab_verdict_update BEFORE UPDATE ON ab_verdict BEGIN SELECT RAISE(ABORT, 'ab_verdict rows are immutable'); END;
CREATE TRIGGER ab_verdict_delete BEFORE DELETE ON ab_verdict BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;
-- A development run never carries promise evidence.
CREATE TRIGGER gate_outcome_not_frames BEFORE INSERT ON gate_outcome WHEN EXISTS (SELECT 1 FROM frame_run f WHERE f.run_id = NEW.run_id)
    BEGIN SELECT RAISE(ABORT, 'a frames or A/B run has no gate outcomes'); END;
CREATE TRIGGER promise_outcome_not_frames BEFORE INSERT ON promise_outcome WHEN EXISTS (SELECT 1 FROM frame_run f WHERE f.run_id = NEW.run_id)
    BEGIN SELECT RAISE(ABORT, 'a frames or A/B run has no promise outcomes'); END;
CREATE TRIGGER baseline_not_frames BEFORE INSERT ON baseline WHEN EXISTS (SELECT 1 FROM frame_run f WHERE f.run_id = NEW.run_id)
    BEGIN SELECT RAISE(ABORT, 'a frames or A/B run is never a baseline'); END;

CREATE VIEW ab_overview AS
SELECT r.run_id, datetime(r.started_at, 'unixepoch') AS started, r.status, f.purpose, f.seed, f.windows,
       f.resumed_from,
       (SELECT COUNT(*) FROM ab_verdict v WHERE v.run_id = r.run_id) AS cases,
       (SELECT COUNT(*) FROM ab_verdict v WHERE v.run_id = r.run_id AND v.verdict = 'slower') AS slower,
       (SELECT COUNT(*) FROM ab_verdict v WHERE v.run_id = r.run_id AND v.verdict = 'faster') AS faster,
       (SELECT COUNT(*) FROM ab_verdict v WHERE v.run_id = r.run_id AND v.verdict = 'undecided') AS undecided,
       (SELECT COUNT(*) FROM ab_block b WHERE b.run_id = r.run_id AND b.carried_from IS NOT NULL) AS carried_blocks
FROM run r JOIN frame_run f ON f.run_id = r.run_id;
