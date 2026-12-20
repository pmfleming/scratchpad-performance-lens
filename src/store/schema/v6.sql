-- Step 6 of the performance run store's schema: failures by the declared
-- factor.
--
-- Every gate a run measured at the project's `decided_failure_factor` times
-- its budget or more, whether the lens stopped its launch (probe
-- scenarios) or only measured it (Criterion, workflows, frame probes).
-- Written once per run from what it measured; immutable as every run row.
CREATE TABLE factor_failure(
    run_id TEXT NOT NULL REFERENCES run(run_id),
    ordinal INTEGER NOT NULL,
    gate TEXT NOT NULL,
    promises TEXT NOT NULL,
    workload REAL,
    metric TEXT NOT NULL,
    value REAL NOT NULL,
    budget REAL NOT NULL,
    unit TEXT NOT NULL,
    multiple REAL NOT NULL,
    factor REAL NOT NULL,
    stopped INTEGER NOT NULL,
    timed_out INTEGER NOT NULL,
    not_attempted TEXT,
    PRIMARY KEY(run_id, ordinal)
) STRICT;

CREATE TRIGGER factor_failure_insert BEFORE INSERT ON factor_failure WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running' BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER factor_failure_update BEFORE UPDATE ON factor_failure BEGIN SELECT RAISE(ABORT, 'factor_failure rows are immutable'); END;
CREATE TRIGGER factor_failure_delete BEFORE DELETE ON factor_failure BEGIN SELECT RAISE(ABORT, 'run rows are never deleted'); END;

-- Failures by the declared factor across runs, worst first.
CREATE VIEW factor_failures AS
SELECT f.run_id, datetime(r.started_at, 'unixepoch') AS started, r.selection, r.kind,
       (SELECT 1 FROM fast_run x WHERE x.run_id = f.run_id) AS fast,
       f.gate, f.promises, f.workload, f.metric, f.value, f.budget, f.unit, f.multiple, f.factor,
       f.stopped, f.timed_out, f.not_attempted
FROM factor_failure f JOIN run r ON r.run_id = f.run_id
ORDER BY r.started_at DESC, f.multiple DESC;
