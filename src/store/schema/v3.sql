-- Step 3 of the performance run store's schema: why a launch was stopped.
--
-- `decided_failure` for a probe launch the lens stopped once a finished
-- repetition was over its budget by the factor the project declares
-- (distinct from `timed_out`, which the launch's time limit ended).
-- Launches written before the step leave it NULL.
ALTER TABLE launch ADD COLUMN stopped TEXT;

CREATE TRIGGER launch_stopped_known BEFORE INSERT ON launch WHEN NEW.stopped IS NOT NULL AND NEW.stopped <> 'decided_failure'
    BEGIN SELECT RAISE(ABORT, 'a launch is stopped only for a decided failure'); END;
