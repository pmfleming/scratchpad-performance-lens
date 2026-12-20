//! The performance run store: one Turso database per machine holding every
//! `measure` run and every imported result directory, kept as evidence.
//!
//! It is opened as the quality lens opens its run history: multiprocess WAL
//! on Unix, foreign keys on per connection, a bounded busy wait, its own
//! `application_id`. Unlike the quality lens's `lens.db` it is never
//! recreated: see [`schema`]. Rows of a finished run never change; triggers
//! refuse it and `splens db check` verifies the seal each run got when it
//! finished.
use anyhow::{bail, Context, Result};
use futures_lite::future::block_on;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use turso::{Builder, Connection, Database, IoBackend, Value};

pub(crate) mod check;
pub(crate) mod cli;
mod export;
pub(crate) mod host;
mod import;
mod ingest;
pub(crate) mod inventory;
mod launch;
pub(crate) mod project;
pub(crate) mod record;
pub(crate) mod rows;
pub(crate) mod schema;
mod seal;
pub(crate) mod selection;
pub(crate) mod writer;

/// `PRAGMA application_id` of a performance store ("SPLS").
pub(crate) const APPLICATION_ID: i64 = 0x5350_4c53;
/// How long an open keeps retrying while another process opens the file.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a write waits for another process's transaction.
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

/// Held while this process creates a new store file.
static CREATING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Lowercase hexadecimal SHA-256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The store's default place: `$XDG_STATE_HOME/splens/perf.db`, else
/// `~/.local/state/splens/perf.db`.
pub(crate) fn default_path() -> Result<PathBuf> {
    #[cfg(test)]
    panic!("tests name their own store; the default one is never touched by a test");
    #[cfg(not(test))]
    {
        let state = std::env::var_os("XDG_STATE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
            })
            .context("neither XDG_STATE_HOME nor HOME is set; name a store with --database")?;
        Ok(state.join("splens").join("perf.db"))
    }
}

/// The store to use: `--database`, else the configuration's `database`,
/// else the default.
pub(crate) fn resolve(flag: Option<&Path>, configured: Option<&Path>) -> Result<PathBuf> {
    match flag.or(configured) {
        Some(path) if path.is_absolute() => Ok(path.to_path_buf()),
        Some(path) => Ok(std::env::current_dir()?.join(path)),
        None => default_path(),
    }
}

/// What an open store allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    ReadWrite,
    /// A newer lens wrote steps this one does not know: never written.
    ReadOnly,
}

/// An open store.
pub(crate) struct Store {
    connection: Connection,
    _database: Database,
    path: PathBuf,
    access: Access,
    /// How long a write waits for another process's transaction.
    busy: Duration,
    /// Steps recorded in the file when it was opened, newest last.
    pub(crate) applied: Vec<schema::Applied>,
}

impl Store {
    /// Opens `path` for writing, creating it or adding the steps it lacks.
    /// A store a newer lens extended is refused.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let store = Self::open_steps(path, schema::STEPS, true)?;
        if store.access == Access::ReadOnly {
            bail!(
                "{} was written by a newer splens (schema step {}); this one only reads it",
                path.display(),
                store.applied.last().map_or(0, |step| step.version)
            );
        }
        host::mark_abandoned(&store)?;
        Ok(store)
    }

    /// Opens an existing `path` for reading; never changes its schema.
    pub(crate) fn open_existing(path: &Path) -> Result<Self> {
        if !path.is_file() {
            bail!(
                "no store at {}; `splens db init` creates one",
                path.display()
            );
        }
        Self::open_steps(path, schema::STEPS, false)
    }

    /// Opens `path` with `steps`; `create` applies missing steps.
    pub(crate) fn open_steps(path: &Path, steps: &[schema::Step], create: bool) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        // Turso 0.8.3 can panic (`allocate_page1`) when two threads of one
        // process initialise the same new file at once; a new store is
        // created by one thread of a process at a time. Other processes
        // are covered by the write transaction the steps are applied in.
        let _creating = (!path.exists()).then(|| {
            CREATING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let (database, connection) = connect(path)?;
        let mut store = Self {
            connection,
            _database: database,
            path: path.to_path_buf(),
            access: Access::ReadWrite,
            busy: BUSY_TIMEOUT,
            applied: Vec::new(),
        };
        store.claim(create)?;
        store.applied = store.read_applied()?;
        match schema::plan(steps, &store.applied)? {
            schema::Plan::Current => {}
            schema::Plan::Newer { .. } => store.access = Access::ReadOnly,
            schema::Plan::Extend(_) if create => {
                store.extend(steps)?;
                store.applied = store.read_applied()?;
            }
            // Later steps only add: an older store is read as it is.
            schema::Plan::Extend(_) => store.access = Access::ReadOnly,
        }
        Ok(store)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn access(&self) -> Access {
        self.access
    }

    /// Marks an empty file as a performance store; refuses any other database.
    fn claim(&self, create: bool) -> Result<()> {
        if self.is_store(create)? {
            return Ok(());
        }
        // Decide again inside the write transaction: another process may be
        // creating the store at the same moment.
        self.transaction(|store| {
            if store.is_store(create)? {
                return Ok(());
            }
            store.execute(
                "CREATE TABLE store_schema(version INTEGER PRIMARY KEY, checksum TEXT NOT NULL, \
                 applied_at REAL NOT NULL, lens_version TEXT NOT NULL) STRICT",
                Vec::new(),
            )?;
            store.execute(
                "CREATE TRIGGER store_schema_frozen BEFORE UPDATE ON store_schema \
                 BEGIN SELECT RAISE(ABORT, 'applied schema steps are immutable'); END",
                Vec::new(),
            )?;
            store.execute(
                "CREATE TRIGGER store_schema_kept BEFORE DELETE ON store_schema \
                 BEGIN SELECT RAISE(ABORT, 'applied schema steps are never deleted'); END",
                Vec::new(),
            )?;
            store.execute(
                &format!("PRAGMA application_id = {APPLICATION_ID}"),
                Vec::new(),
            )?;
            Ok(())
        })
    }

    /// Whether the file is a store already; `false` for an empty file that
    /// may become one (`create`), an error for any other database.
    fn is_store(&self, create: bool) -> Result<bool> {
        let application_id = self.integer("PRAGMA application_id", Vec::new())?;
        if application_id == APPLICATION_ID {
            return Ok(true);
        }
        let objects = self.integer("SELECT COUNT(*) FROM sqlite_schema", Vec::new())?;
        if application_id != 0 || objects > 0 {
            bail!(
                "{} is not a splens performance store (application_id {application_id:#x}); it is left as it is",
                self.path.display()
            );
        }
        if !create {
            bail!(
                "{} is an empty database, not a store yet",
                self.path.display()
            );
        }
        Ok(false)
    }

    fn read_applied(&self) -> Result<Vec<schema::Applied>> {
        self.rows(
            "SELECT version, checksum FROM store_schema ORDER BY version",
            Vec::new(),
        )?
        .into_iter()
        .map(|row| match row.as_slice() {
            [Value::Integer(version), Value::Text(checksum)] => Ok(schema::Applied {
                version: *version,
                checksum: checksum.clone(),
            }),
            other => bail!("unexpected store_schema row {other:?}"),
        })
        .collect()
    }

    /// Applies the steps of `steps` the store lacks, in one transaction that
    /// decides again what is missing (another process may be adding them).
    /// Onto a store that already holds steps only additive ones are
    /// applied: history is never rewritten.
    fn extend(&self, steps: &[schema::Step]) -> Result<()> {
        self.transaction(|store| {
            let applied = store.read_applied()?;
            let schema::Plan::Extend(missing) = schema::plan(steps, &applied)? else {
                return Ok(());
            };
            for step in missing.iter().filter(|_| !applied.is_empty()) {
                if let Err(statement) = schema::additive(step.sql) {
                    bail!(
                        "schema step {} does not only add (`{statement}`); it needs a migration",
                        step.version
                    );
                }
            }
            for step in &missing {
                block_on(store.connection.execute_batch(step.sql))
                    .with_context(|| format!("applying schema step {}", step.version))?;
                store.execute(
                    "INSERT INTO store_schema(version, checksum, applied_at, lens_version) VALUES(?1, ?2, ?3, ?4)",
                    vec![
                        Value::Integer(step.version),
                        Value::Text(step.checksum()),
                        Value::Real(crate::provenance::timestamp()),
                        Value::Text(env!("CARGO_PKG_VERSION").into()),
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// Runs `work` in one immediate transaction; an error rolls every change
    /// back. A read-only store refuses.
    pub(crate) fn transaction<T>(&self, work: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        if self.access == Access::ReadOnly {
            bail!("{} is open for reading only", self.path.display());
        }
        block_on(self.connection.execute("BEGIN IMMEDIATE", ()))
            .map_err(|error| busy(&self.path, self.busy, error))?;
        match work(self) {
            Ok(value) => {
                block_on(self.connection.execute("COMMIT", ()))
                    .with_context(|| format!("committing to {}", self.path.display()))?;
                Ok(value)
            }
            Err(error) => {
                let _ = block_on(self.connection.execute("ROLLBACK", ()));
                Err(error)
            }
        }
    }

    /// Runs one statement with positional parameters.
    /// Row writes reuse their prepared statement from the connection's cache:
    /// a run writes thousands of rows with a few dozen statements.
    pub(crate) fn execute(&self, sql: &str, parameters: Vec<Value>) -> Result<u64> {
        let row_write = sql.starts_with("INSERT") || sql.starts_with("UPDATE");
        block_on(async {
            if row_write {
                let mut statement = self.connection.prepare_cached(sql).await?;
                statement.execute(parameters).await
            } else {
                self.connection.execute(sql, parameters).await
            }
        })
        .with_context(|| format!("store: {sql}"))
    }

    /// Whether the store has table `name` (a store at an older step may not).
    pub(crate) fn has_table(&self, name: &str) -> bool {
        self.integer(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            vec![Value::Text(name.into())],
        )
        .is_ok_and(|count| count > 0)
    }

    /// Every row of a query, as raw values.
    pub(crate) fn rows(&self, sql: &str, parameters: Vec<Value>) -> Result<Vec<Vec<Value>>> {
        Ok(self.named_rows(sql, parameters)?.1)
    }

    /// Column names and every row of a query.
    pub(crate) fn named_rows(
        &self,
        sql: &str,
        parameters: Vec<Value>,
    ) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
        block_on(async {
            let mut rows = self.connection.query(sql, parameters).await?;
            let names = rows.column_names();
            let mut output = Vec::new();
            while let Some(row) = rows.next().await? {
                output.push(
                    (0..names.len())
                        .map(|index| row.get_value(index))
                        .collect::<turso::Result<Vec<_>>>()?,
                );
            }
            anyhow::Ok((names, output))
        })
        .with_context(|| format!("store: {sql}"))
    }

    /// The first column of every row of a query, as text (NULLs left out).
    pub(crate) fn texts(&self, sql: &str, parameters: Vec<Value>) -> Result<Vec<String>> {
        Ok(self
            .rows(sql, parameters)?
            .into_iter()
            .filter_map(|row| {
                row.into_iter().next().and_then(|value| match value {
                    Value::Text(text) => Some(text),
                    _ => None,
                })
            })
            .collect())
    }

    /// The single integer a query returns.
    pub(crate) fn integer(&self, sql: &str, parameters: Vec<Value>) -> Result<i64> {
        match self.rows(sql, parameters)?.first().map(Vec::as_slice) {
            Some([Value::Integer(value)]) => Ok(*value),
            other => bail!("{sql} returned {other:?}"),
        }
    }

    /// Column names and rows of a read-only query, for `splens db runs` and
    /// people's own questions.
    pub(crate) fn query(&self, sql: &str) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
        self.execute("PRAGMA query_only = 1", Vec::new())?;
        let result = self.named_rows(sql, Vec::new());
        self.execute("PRAGMA query_only = 0", Vec::new())?;
        result
    }
}

/// Explains a refused write: who else may hold the store.
fn busy(path: &Path, waited: Duration, error: turso::Error) -> anyhow::Error {
    let holders = host::holders(path);
    let who = if holders.is_empty() {
        "no other process holding it was found".to_owned()
    } else {
        format!("held by {}", holders.join("; "))
    };
    anyhow::anyhow!(
        "the store {} stayed busy for {:.1}s ({error}); {who}",
        path.display(),
        waited.as_secs_f64()
    )
}

/// Opens a Turso database shared with other processes through multiprocess
/// WAL, with foreign keys on. Turso briefly refuses an open while another
/// process opens the file, so opens are retried for a bounded time.
fn connect(path: &Path) -> Result<(Database, Connection)> {
    let name = path.to_str().context("store path must be UTF-8")?;
    let deadline = Instant::now() + OPEN_TIMEOUT;
    loop {
        let attempt = block_on(async {
            let database = Builder::new_local(name)
                .with_io(IoBackend::Default)
                .experimental_multiprocess_wal(cfg!(unix))
                .build()
                .await?;
            let connection = database.connect()?;
            connection.busy_timeout(BUSY_TIMEOUT)?;
            connection.execute("PRAGMA foreign_keys = ON", ()).await?;
            anyhow::Ok((database, connection))
        });
        match attempt {
            Ok(opened) => return Ok(opened),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => {
                let holders = host::holders(path);
                return Err(error).with_context(|| {
                    format!(
                        "opening the store {} for {}s{}",
                        path.display(),
                        OPEN_TIMEOUT.as_secs(),
                        if holders.is_empty() {
                            String::new()
                        } else {
                            format!(" (open in {})", holders.join("; "))
                        }
                    )
                });
            }
        }
    }
}

/// A text value, or NULL.
pub(crate) fn text(value: Option<impl Into<String>>) -> Value {
    value.map_or(Value::Null, |value| Value::Text(value.into()))
}

/// A finite real value, or NULL.
pub(crate) fn real(value: Option<f64>) -> Value {
    value
        .filter(|value| value.is_finite())
        .map_or(Value::Null, Value::Real)
}

/// A column's number, integer or real.
pub(crate) fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Real(real) => Some(*real),
        Value::Integer(integer) => Some(*integer as f64),
        _ => None,
    }
}

/// A column's text.
pub(crate) fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::Text(text) => Some(text.clone()),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests;
