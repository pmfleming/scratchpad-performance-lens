//! What Turso 0.8.3 actually does with the features the run store relies on.
//!
//! Each test states one finding. The store's design follows these results:
//! when one of them changes with a Turso upgrade, the test says which
//! assumption no longer holds.
use futures_lite::future::block_on;
use std::path::Path;
use std::time::{Duration, Instant};
use turso::{Builder, Connection, Database, Value};

/// Opens `path` as the run store does: shared WAL across processes,
/// foreign keys on, a bounded busy wait.
fn open(path: &Path, busy: Duration) -> (Database, Connection) {
    block_on(async {
        let database = Builder::new_local(path.to_str().unwrap())
            .experimental_multiprocess_wal(true)
            .build()
            .await
            .unwrap();
        let connection = database.connect().unwrap();
        connection.busy_timeout(busy).unwrap();
        connection
            .execute("PRAGMA foreign_keys = ON", ())
            .await
            .unwrap();
        (database, connection)
    })
}

fn run(connection: &Connection, sql: &str) -> Result<u64, String> {
    block_on(connection.execute(sql, ())).map_err(|error| error.to_string())
}

fn batch(connection: &Connection, sql: &str) {
    block_on(connection.execute_batch(sql)).unwrap();
}

fn integer(connection: &Connection, sql: &str) -> i64 {
    block_on(async {
        let mut rows = connection.query(sql, ()).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        row.get::<i64>(0).unwrap()
    })
}

const SCHEMA: &str = "
CREATE TABLE run(run_id TEXT PRIMARY KEY, status TEXT NOT NULL CHECK(status IN ('running', 'completed'))) STRICT;
CREATE TABLE sample(run_id TEXT NOT NULL REFERENCES run(run_id), ordinal INTEGER NOT NULL, value REAL NOT NULL,
    PRIMARY KEY(run_id, ordinal)) STRICT;
CREATE TRIGGER sample_frozen_update BEFORE UPDATE ON sample
    WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running'
    BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER sample_frozen_delete BEFORE DELETE ON sample
    WHEN (SELECT status FROM run WHERE run_id = OLD.run_id) <> 'running'
    BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER sample_frozen_insert BEFORE INSERT ON sample
    WHEN (SELECT status FROM run WHERE run_id = NEW.run_id) <> 'running'
    BEGIN SELECT RAISE(ABORT, 'rows of a finished run are immutable'); END;
CREATE TRIGGER run_finished BEFORE UPDATE ON run
    WHEN OLD.status <> 'running'
    BEGIN SELECT RAISE(ABORT, 'a finished run is immutable'); END;
";

fn store() -> (tempfile::TempDir, Database, Connection) {
    let directory = tempfile::tempdir().unwrap();
    let (database, connection) = open(&directory.path().join("spike.db"), Duration::from_secs(1));
    batch(&connection, SCHEMA);
    (directory, database, connection)
}

#[test]
fn strict_tables_and_check_constraints_reject_wrong_values() {
    let (_directory, _database, connection) = store();
    assert!(run(&connection, "INSERT INTO run VALUES('a', 'running')").is_ok());
    assert!(
        run(&connection, "INSERT INTO run VALUES(1, 'running')").is_ok_and(|_| {
            // STRICT converts an integer to TEXT losslessly, as SQLite does.
            integer(&connection, "SELECT COUNT(*) FROM run WHERE run_id = '1'") == 1
        })
    );
    let wrong_type = run(&connection, "INSERT INTO sample VALUES('a', 0, 'fast')");
    assert!(wrong_type.is_err(), "STRICT rejects text in a REAL column");
    let wrong_status = run(&connection, "INSERT INTO run VALUES('b', 'done')");
    assert!(wrong_status.is_err(), "CHECK constraints hold");
}

#[test]
fn foreign_keys_are_enforced_once_switched_on() {
    let (_directory, _database, connection) = store();
    let orphan = run(&connection, "INSERT INTO sample VALUES('missing', 0, 1.0)");
    assert!(orphan.is_err(), "{orphan:?}");
    run(&connection, "PRAGMA foreign_keys = OFF").unwrap();
    assert!(run(&connection, "INSERT INTO sample VALUES('missing', 0, 1.0)").is_ok());
}

#[test]
fn triggers_refuse_changes_to_a_finished_run() {
    let (_directory, _database, connection) = store();
    batch(
        &connection,
        "INSERT INTO run VALUES('r', 'running'); INSERT INTO sample VALUES('r', 0, 1.0);",
    );
    // While the run is running its rows may change.
    assert!(run(
        &connection,
        "UPDATE sample SET value = 2.0 WHERE run_id = 'r'"
    )
    .is_ok());
    assert!(run(
        &connection,
        "UPDATE run SET status = 'completed' WHERE run_id = 'r'"
    )
    .is_ok());
    let update = run(
        &connection,
        "UPDATE sample SET value = 3.0 WHERE run_id = 'r'",
    );
    assert!(update.unwrap_err().contains("immutable"));
    let delete = run(&connection, "DELETE FROM sample WHERE run_id = 'r'");
    assert!(delete.unwrap_err().contains("immutable"));
    let insert = run(&connection, "INSERT INTO sample VALUES('r', 1, 4.0)");
    assert!(insert.unwrap_err().contains("immutable"));
    let reopen = run(
        &connection,
        "UPDATE run SET status = 'running' WHERE run_id = 'r'",
    );
    assert!(reopen.unwrap_err().contains("immutable"));
    assert_eq!(integer(&connection, "SELECT COUNT(*) FROM sample"), 1);
    // A failed statement inside a transaction leaves the transaction usable.
    batch(&connection, "BEGIN IMMEDIATE");
    assert!(run(&connection, "DELETE FROM sample").is_err());
    batch(&connection, "COMMIT");
    assert_eq!(integer(&connection, "SELECT COUNT(*) FROM sample"), 1);
}

#[test]
fn unique_and_partial_indexes_hold() {
    let (_directory, _database, connection) = store();
    batch(
        &connection,
        "CREATE TABLE lease(host TEXT NOT NULL, run_id TEXT NOT NULL, state TEXT NOT NULL) STRICT;
         CREATE UNIQUE INDEX one_running_per_host ON lease(host) WHERE state = 'running';",
    );
    assert!(run(&connection, "INSERT INTO lease VALUES('h', 'a', 'running')").is_ok());
    assert!(run(&connection, "INSERT INTO lease VALUES('h', 'b', 'done')").is_ok());
    assert!(run(&connection, "INSERT INTO lease VALUES('h', 'c', 'done')").is_ok());
    let second = run(&connection, "INSERT INTO lease VALUES('h', 'd', 'running')");
    assert!(
        second.is_err(),
        "the partial unique index refuses a second running row"
    );
    // ON CONFLICT DO NOTHING makes content-addressed inserts idempotent.
    batch(
        &connection,
        "CREATE TABLE blob(sha256 TEXT PRIMARY KEY, bytes BLOB NOT NULL) STRICT;",
    );
    for _ in 0..2 {
        run(
            &connection,
            "INSERT INTO blob VALUES('x', X'00') ON CONFLICT(sha256) DO NOTHING",
        )
        .unwrap();
    }
    assert_eq!(integer(&connection, "SELECT COUNT(*) FROM blob"), 1);
}

#[test]
fn nullable_columns_are_added_in_place_and_older_rows_read_null() {
    let (_directory, _database, connection) = store();
    batch(&connection, "INSERT INTO run VALUES('r', 'running');");
    run(&connection, "ALTER TABLE run ADD COLUMN note TEXT").unwrap();
    assert_eq!(
        integer(&connection, "SELECT COUNT(*) FROM run WHERE note IS NULL"),
        1
    );
    let not_null = run(&connection, "ALTER TABLE run ADD COLUMN host TEXT NOT NULL");
    assert!(not_null.is_err(), "NOT NULL without a default is refused");
}

#[test]
fn a_whole_artifact_fits_in_one_blob_and_reads_back_byte_for_byte() {
    let (_directory, _database, connection) = store();
    batch(
        &connection,
        "CREATE TABLE blob(sha256 TEXT PRIMARY KEY, bytes BLOB NOT NULL) STRICT;",
    );
    // The largest artifact today, performance_review.json, is 5.7 MB.
    let bytes: Vec<u8> = (0..6_000_000u32).map(|i| (i % 251) as u8).collect();
    block_on(connection.execute(
        "INSERT INTO blob VALUES('big', ?1)",
        vec![Value::Blob(bytes.clone())],
    ))
    .unwrap();
    let read = block_on(async {
        let mut rows = connection
            .query("SELECT bytes FROM blob WHERE sha256 = 'big'", ())
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get_value(0).unwrap()
    });
    assert_eq!(read, Value::Blob(bytes));
}

/// The child side of the two-process tests: reads, then tries to write,
/// and prints what happened as one line of JSON.
#[test]
fn spike_child_process() {
    let Ok(path) = std::env::var("SPLENS_SPIKE_CHILD") else {
        return;
    };
    let (_database, connection) = open(Path::new(&path), Duration::from_millis(300));
    let rows = integer(&connection, "SELECT COUNT(*) FROM run");
    let started = Instant::now();
    let write = run(&connection, "BEGIN IMMEDIATE");
    let waited = started.elapsed().as_secs_f64();
    if write.is_ok() {
        batch(
            &connection,
            "INSERT INTO run VALUES('child', 'running'); COMMIT;",
        );
    }
    println!(
        "SPIKE {{\"rows\":{rows},\"write\":{},\"waited\":{waited}}}",
        write.is_ok()
    );
}

fn child(path: &Path) -> serde_json::Value {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["spike_child_process", "--exact", "--nocapture"])
        .env("SPLENS_SPIKE_CHILD", path)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("SPIKE "))
        .unwrap_or_else(|| panic!("child printed no result: {stdout}"));
    serde_json::from_str(line).unwrap()
}

#[test]
fn another_process_reads_while_one_writes_and_a_second_writer_waits_bounded() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared.db");
    let (_database, writer) = open(&path, Duration::from_secs(1));
    batch(&writer, SCHEMA);
    batch(&writer, "INSERT INTO run VALUES('first', 'running');");
    batch(
        &writer,
        "BEGIN IMMEDIATE; INSERT INTO run VALUES('pending', 'running');",
    );
    let during = child(&path);
    assert_eq!(during["rows"], 1, "the reader sees committed rows only");
    assert_eq!(during["write"], false, "a second writer is refused");
    let waited = during["waited"].as_f64().unwrap();
    assert!((0.2..5.0).contains(&waited), "bounded busy wait: {waited}");
    batch(&writer, "COMMIT");
    let after = child(&path);
    assert_eq!(after["rows"], 2);
    assert_eq!(
        after["write"], true,
        "once the writer commits, another may write"
    );
    assert_eq!(integer(&writer, "SELECT COUNT(*) FROM run"), 3);
}

#[test]
fn a_read_only_open_cannot_write() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ro.db");
    {
        let (_database, connection) = open(&path, Duration::from_secs(1));
        batch(&connection, SCHEMA);
    }
    let read_only = block_on(async {
        let database = Builder::new_local(path.to_str().unwrap())
            .experimental_multiprocess_wal(true)
            .read_only(true)
            .build()
            .await
            .unwrap();
        database.connect().unwrap()
    });
    assert_eq!(integer(&read_only, "SELECT COUNT(*) FROM run"), 0);
    assert!(run(&read_only, "INSERT INTO run VALUES('x', 'running')").is_err());
}

#[test]
fn application_id_and_user_version_round_trip() {
    let (_directory, _database, connection) = store();
    run(&connection, "PRAGMA application_id = 1397771340").unwrap();
    assert_eq!(integer(&connection, "PRAGMA application_id"), 1_397_771_340);
    run(&connection, "PRAGMA user_version = 7").unwrap();
    assert_eq!(integer(&connection, "PRAGMA user_version"), 7);
}

#[test]
fn every_turso_crate_is_locked_at_the_version_its_peers_share() {
    // The multiprocess WAL protocol is shared with the quality lens,
    // Scratchpad and TursoBench, all locked at 0.8.3; `turso = "=0.8.3"`
    // alone lets Cargo resolve a newer `turso_core`.
    let lock = include_str!("../Cargo.lock");
    let mut turso = 0;
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        let Some(name) = line.strip_prefix("name = \"turso") else {
            continue;
        };
        let version = lines.next().unwrap_or_default();
        assert_eq!(version, "version = \"0.8.3\"", "turso{name}");
        turso += 1;
    }
    assert!(turso >= 2, "turso and turso_core are locked");
}

#[test]
fn a_text_primary_key_of_a_strict_table_refuses_null() {
    let (_directory, _database, connection) = store();
    let refused = run(&connection, "INSERT INTO run VALUES(NULL, 'running')");
    assert!(refused.is_err(), "a NULL key is refused: {refused:?}");
}
