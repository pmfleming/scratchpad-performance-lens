-- Step 2 of the performance run store's schema: what a run selected.
--
-- A run's kind is derived from its selection: `full` when every inventory
-- case its tool measures is selected, `partial` otherwise. A case a partial
-- run measures as a project-declared control keeps disposition `selected`
-- and has role `control`. Runs and items written before this step (and
-- imported runs) leave the new columns NULL.
ALTER TABLE run ADD COLUMN kind TEXT;
ALTER TABLE run ADD COLUMN plan_digest TEXT;
ALTER TABLE run_item ADD COLUMN role TEXT;

CREATE TRIGGER run_kind_known BEFORE INSERT ON run WHEN NEW.kind IS NOT NULL AND NEW.kind NOT IN ('full', 'partial')
    BEGIN SELECT RAISE(ABORT, 'a run is full or partial'); END;
CREATE TRIGGER run_item_role_known BEFORE INSERT ON run_item WHEN NEW.role IS NOT NULL AND (NEW.role <> 'control' OR NEW.disposition <> 'selected')
    BEGIN SELECT RAISE(ABORT, 'only a selected case can be a control'); END;

DROP VIEW run_overview;
CREATE VIEW run_overview AS
SELECT r.run_id, r.project_id, p.name AS project, r.selection, r.kind, r.purpose, r.provenance, r.status,
       datetime(r.started_at, 'unixepoch') AS started, r.ended_at - r.started_at AS elapsed_seconds,
       s.revision, r.host, r.store_seconds,
       (SELECT COUNT(*) FROM run_item i WHERE i.run_id = r.run_id AND i.disposition = 'selected' AND i.role IS NULL) AS selected_cases,
       (SELECT COUNT(*) FROM run_item i WHERE i.run_id = r.run_id AND i.role = 'control') AS control_cases,
       (SELECT COUNT(*) FROM run_item i WHERE i.run_id = r.run_id) AS inventory_cases
FROM run r JOIN project p ON p.project_id = r.project_id LEFT JOIN source s ON s.source_id = r.source_id;
