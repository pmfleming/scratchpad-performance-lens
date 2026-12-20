//! The store's lifecycle: creation, refusal of foreign and newer files,
//! additive steps, abandoned runs and immutable finished runs.
use super::host::{self, Host};
use super::{check, schema, Access, Store, APPLICATION_ID};
use anyhow::Result;
use turso::Value;

/// A project row and a run row of `status` for `host`, as a test needs.
pub(crate) fn insert_run(store: &Store, run_id: &str, status: &str, host: &Host) -> Result<()> {
    store.transaction(|store| {
        store.execute(
            "INSERT INTO project VALUES('p', NULL, NULL, 'fixture', '/fixture') ON CONFLICT DO NOTHING",
            Vec::new(),
        )?;
        store.execute(
            "INSERT INTO run(run_id, project_id, lens_version, command, arguments, selection, purpose, provenance, \
             host, pid, boot_id, process_start, started_at, status) \
             VALUES(?1, 'p', '0', 'measure', '[]', 'test', 'measure', 'recorded', ?2, ?3, ?4, ?5, 0.0, 'running')",
            vec![
                Value::Text(run_id.into()),
                super::text(host.name.clone()),
                Value::Integer(host.pid),
                super::text(host.boot_id.clone()),
                host.process_start.map_or(Value::Null, Value::Integer),
            ],
        )?;
        store.execute(
            "INSERT INTO run_phase(run_id, ordinal, kind, label, started_seconds, elapsed_seconds, exclusive_seconds) \
             VALUES(?1, 0, 'build', 'cargo', 0.0, 1.0, 1.0)",
            vec![Value::Text(run_id.into())],
        )?;
        if status != "running" {
            let seal = super::seal::compute(store, run_id)?;
            store.execute(
                "UPDATE run SET status = ?2, seal = ?3 WHERE run_id = ?1",
                vec![
                    Value::Text(run_id.into()),
                    Value::Text(status.into()),
                    Value::Text(seal),
                ],
            )?;
        }
        Ok(())
    })
}

fn status(store: &Store, run_id: &str) -> String {
    store
        .rows(
            "SELECT status FROM run WHERE run_id = ?1",
            vec![Value::Text(run_id.into())],
        )
        .unwrap()[0][0]
        .as_text()
        .unwrap()
        .clone()
}

#[test]
fn a_new_store_records_its_step_and_checks_intact() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state/splens/perf.db");
    let store = Store::open(&path)?;
    assert_eq!(
        store.integer("PRAGMA application_id", Vec::new())?,
        APPLICATION_ID
    );
    assert_eq!(store.applied.len(), schema::STEPS.len());
    assert_eq!(store.applied[0].checksum, schema::STEPS[0].checksum());
    assert!(check::check(&store)?.is_empty());
    drop(store);
    // Reopening adds nothing.
    let again = Store::open(&path)?;
    assert_eq!(
        again.integer("SELECT COUNT(*) FROM store_schema", Vec::new())?,
        schema::STEPS.len() as i64
    );
    let info = check::info(&again)?.join("\n");
    assert!(info.contains("schema step 1:"), "{info}");
    Ok(())
}

#[test]
fn another_database_is_refused_and_left_as_it_is() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("other.db");
    {
        let (_database, connection) = super::connect(&path)?;
        futures_lite::future::block_on(
            connection
                .execute_batch("CREATE TABLE theirs(x INTEGER); INSERT INTO theirs VALUES(1);"),
        )?;
    }
    let refused = Store::open(&path).err().unwrap().to_string();
    assert!(
        refused.contains("not a splens performance store"),
        "{refused}"
    );
    let (_database, connection) = super::connect(&path)?;
    let count = futures_lite::future::block_on(async {
        let mut rows = connection.query("SELECT COUNT(*) FROM theirs", ()).await?;
        rows.next().await?.unwrap().get::<i64>(0)
    })?;
    assert_eq!(count, 1);
    Ok(())
}

const EXTRA: schema::Step = schema::Step {
    version: schema::STEPS.len() as i64 + 1,
    sql: "CREATE TABLE note(note_id TEXT PRIMARY KEY) STRICT; ALTER TABLE run ADD COLUMN remark TEXT;",
};

#[test]
fn an_additive_step_is_applied_in_place_and_recorded() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("perf.db");
    let host = Host::current();
    {
        let store = Store::open(&path)?;
        insert_run(&store, "done", "completed", &host)?;
    }
    let steps: Vec<_> = schema::STEPS.iter().copied().chain([EXTRA]).collect();
    let extended = Store::open_steps(&path, &steps, true)?;
    assert_eq!(extended.applied.len(), steps.len());
    assert_eq!(extended.applied[steps.len() - 1].checksum, EXTRA.checksum());
    assert_eq!(
        extended.integer(
            "SELECT COUNT(*) FROM run WHERE run_id = 'done' AND remark IS NULL",
            Vec::new()
        )?,
        1
    );
    // The new nullable column leaves the finished run's seal valid.
    assert!(check::check(&extended)?.is_empty());
    Ok(())
}

#[test]
fn a_newer_store_is_read_but_never_written() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("perf.db");
    let steps: Vec<_> = schema::STEPS.iter().copied().chain([EXTRA]).collect();
    Store::open_steps(&path, &steps, true)?;
    let refused = Store::open(&path).err().unwrap().to_string();
    assert!(refused.contains("newer splens"), "{refused}");
    let read = Store::open_existing(&path)?;
    assert_eq!(read.access(), Access::ReadOnly);
    assert!(read.transaction(|_| Ok(())).is_err());
    assert_eq!(read.integer("SELECT COUNT(*) FROM note", Vec::new())?, 0);
    Ok(())
}

#[test]
fn runs_of_ended_processes_are_abandoned_and_live_ones_kept() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("perf.db");
    let store = Store::open(&path)?;
    let now = Host::current();
    let mut child = std::process::Command::new("true").spawn()?;
    let ended = Host {
        pid: i64::from(child.id()),
        ..now.clone()
    };
    child.wait()?;
    insert_run(&store, "killed", "running", &ended)?;
    insert_run(&store, "live", "running", &now)?;
    insert_run(
        &store,
        "rebooted",
        "running",
        &Host {
            boot_id: Some("an-earlier-boot".into()),
            ..now.clone()
        },
    )?;
    insert_run(
        &store,
        "elsewhere",
        "running",
        &Host {
            name: Some("another-host".into()),
            ..ended.clone()
        },
    )?;
    let marked = host::mark_abandoned(&store)?;
    assert_eq!(marked.len(), 2, "{marked:?}");
    assert_eq!(status(&store, "killed"), "abandoned");
    assert_eq!(status(&store, "rebooted"), "abandoned");
    assert_eq!(status(&store, "live"), "running");
    assert_eq!(
        status(&store, "elsewhere"),
        "running",
        "another host's run is not ours to judge"
    );
    assert!(
        check::check(&store)?.is_empty(),
        "abandoned runs are sealed"
    );
    Ok(())
}

#[test]
fn finished_runs_are_immutable_and_a_change_around_the_triggers_is_found() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(&directory.path().join("perf.db"))?;
    insert_run(&store, "done", "completed", &Host::current())?;
    for statement in [
        "UPDATE run SET status = 'running' WHERE run_id = 'done'",
        "DELETE FROM run WHERE run_id = 'done'",
        "UPDATE run_phase SET elapsed_seconds = 0.5 WHERE run_id = 'done'",
        "DELETE FROM run_phase WHERE run_id = 'done'",
        "INSERT INTO run_phase(run_id, ordinal, kind, label, started_seconds, elapsed_seconds, exclusive_seconds) \
         VALUES('done', 1, 'build', 'late', 0.0, 1.0, 1.0)",
        "UPDATE project SET name = 'renamed'",
    ] {
        let refused = store.execute(statement, Vec::new());
        assert!(refused.is_err(), "{statement} must be refused");
    }
    // A tool that drops the trigger can change the row; the seal finds it.
    store.execute("DROP TRIGGER run_phase_update", Vec::new())?;
    store.execute(
        "UPDATE run_phase SET elapsed_seconds = 0.5 WHERE run_id = 'done'",
        Vec::new(),
    )?;
    let problems = check::check(&store)?.join("\n");
    assert!(
        problems.contains("run_phase_update is missing"),
        "{problems}"
    );
    assert!(
        problems.contains("run done: its rows changed"),
        "{problems}"
    );
    Ok(())
}

#[test]
fn steps_that_would_rewrite_history_are_refused_until_a_migration_exists() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("perf.db");
    Store::open(&path)?;
    let changed = schema::Step {
        version: 1,
        sql: "CREATE TABLE run(run_id TEXT PRIMARY KEY) STRICT;",
    };
    let dropping = schema::Step {
        version: schema::STEPS.len() as i64 + 1,
        sql: "DROP TABLE comparison_item;",
    };
    let with_dropping: Vec<_> = schema::STEPS.iter().copied().chain([dropping]).collect();
    for steps in [vec![changed], with_dropping] {
        let refused = Store::open_steps(&path, &steps, true)
            .err()
            .map(|error| error.to_string());
        assert!(
            refused
                .as_deref()
                .is_some_and(|text| text.contains("needs a migration")),
            "{refused:?}"
        );
    }
    let store = Store::open(&path)?;
    assert_eq!(
        store.integer("SELECT COUNT(*) FROM comparison_item", Vec::new())?,
        0,
        "the table is still there"
    );
    Ok(())
}

#[test]
fn processes_creating_the_same_store_at_once_all_succeed() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("perf.db");
    let openers: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            std::thread::spawn(move || Store::open(&path).map(|store| store.applied.len()))
        })
        .collect();
    for opener in openers {
        assert_eq!(opener.join().expect("opener")?, schema::STEPS.len());
    }
    let store = Store::open(&path)?;
    assert_eq!(
        store.integer("SELECT COUNT(*) FROM store_schema", Vec::new())?,
        schema::STEPS.len() as i64
    );
    Ok(())
}

/// Every row of `sql`, its columns joined by `|`, for assertions.
pub(crate) fn texts(store: &Store, sql: &str) -> Vec<String> {
    store
        .rows(sql, Vec::new())
        .unwrap()
        .into_iter()
        .map(|row| row.iter().map(check::display).collect::<Vec<_>>().join("|"))
        .collect()
}

#[test]
fn a_stopped_launch_is_told_apart_from_a_timeout() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = Store::open(&directory.path().join("perf.db"))?;
    insert_run(&store, "run", "running", &Host::current())?;
    let launch = |stopped: Option<&str>, timed_out: bool| super::launch::Launch {
        kind: "probe",
        executable_path: "capacity_probe".into(),
        timed_out: Some(timed_out),
        stopped: stopped.map(str::to_owned),
        ..Default::default()
    };
    super::launch::insert_launch(
        &store,
        "run",
        0,
        &launch(Some("decided_failure"), false),
        None,
        None,
    )?;
    super::launch::insert_launch(&store, "run", 1, &launch(None, true), None, None)?;
    assert!(super::launch::insert_launch(
        &store,
        "run",
        2,
        &launch(Some("tired"), false),
        None,
        None
    )
    .is_err());
    let rows = store.rows(
        "SELECT ordinal, stopped, timed_out FROM launch WHERE run_id = 'run' ORDER BY ordinal",
        Vec::new(),
    )?;
    assert_eq!(
        rows,
        [
            vec![
                Value::Integer(0),
                Value::Text("decided_failure".into()),
                Value::Integer(0)
            ],
            vec![Value::Integer(1), Value::Null, Value::Integer(1)],
        ]
    );
    Ok(())
}

#[test]
fn a_run_sealed_before_a_later_step_keeps_its_seal() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("perf.db");
    {
        let older = Store::open_steps(&path, &schema::STEPS[..3], true)?;
        insert_run(&older, "sealed-at-step-3", "completed", &Host::current())?;
    }
    let store = Store::open(&path)?;
    assert_eq!(store.applied.len(), schema::STEPS.len());
    assert!(store.has_table("frame_result"));
    assert!(
        check::check(&store)?.is_empty(),
        "step 4's tables hash only when a run has rows in them"
    );
    Ok(())
}
