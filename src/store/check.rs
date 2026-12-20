//! `splens db info` and `splens db check`: what a store holds, and whether
//! it is intact.
use super::{schema, seal, Access, Store};
use anyhow::Result;
use turso::Value;

/// Every table of the store, for counts.
const TABLES: &[&str] = &[
    "project",
    "blob",
    "environment",
    "source",
    "executable",
    "case_def",
    "inventory",
    "inventory_case",
    "inventory_promise",
    "import_batch",
    "run",
    "run_item",
    "producer_run",
    "run_phase",
    "condition",
    "executable_build",
    "launch",
    "event",
    "case_result",
    "summary",
    "sample",
    "gate_outcome",
    "promise_outcome",
    "artifact",
    "import_file",
    "baseline",
    "comparison",
    "comparison_item",
    "frame_run",
    "frame_item",
    "frame_launch",
    "frame_result",
    "ab_block",
    "ab_verdict",
    "fast_run",
    "fast_reference",
    "fast_observation",
    "fast_decision",
    "factor_failure",
];

/// A description of `store` for people.
pub(crate) fn info(store: &Store) -> Result<Vec<String>> {
    let mut lines = vec![format!("store: {}", store.path().display())];
    let bytes: u64 = ["", "-wal"]
        .iter()
        .filter_map(|suffix| std::fs::metadata(format!("{}{suffix}", store.path().display())).ok())
        .map(|metadata| metadata.len())
        .sum();
    lines.push(format!("size on disk: {bytes} bytes (database and WAL)"));
    lines.push(format!(
        "access: {}",
        match store.access() {
            Access::ReadWrite => "read and write",
            Access::ReadOnly => "read only: a newer splens extended this store",
        }
    ));
    for row in store.rows(
        "SELECT version, checksum, datetime(applied_at, 'unixepoch'), lens_version FROM store_schema ORDER BY version",
        Vec::new(),
    )? {
        lines.push(format!(
            "schema step {}: {} applied {} by splens {}",
            display(&row[0]),
            display(&row[1]),
            display(&row[2]),
            display(&row[3])
        ));
    }
    for (status, count) in store
        .rows(
            "SELECT status, COUNT(*) FROM run GROUP BY status ORDER BY status",
            Vec::new(),
        )?
        .iter()
        .map(|row| (display(&row[0]), display(&row[1])))
    {
        lines.push(format!("runs {status}: {count}"));
    }
    let counts = TABLES
        .iter()
        .filter(|table| store.has_table(table))
        .map(|table| {
            let count = store.integer(&format!("SELECT COUNT(*) FROM {table}"), Vec::new())?;
            Ok(format!("{table} {count}"))
        })
        .collect::<Result<Vec<_>>>()?;
    lines.push(format!("rows: {}", counts.join(", ")));
    Ok(lines)
}

/// Problems found in `store`; empty when it is intact.
pub(crate) fn check(store: &Store) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    problems.extend(missing_objects(store)?);
    problems.extend(broken_seals(store)?);
    problems.extend(broken_blobs(store)?);
    Ok(problems)
}

/// Tables, indexes, views and triggers a known step created that are gone.
fn missing_objects(store: &Store) -> Result<Vec<String>> {
    let present: Vec<String> = store
        .rows("SELECT name FROM sqlite_schema", Vec::new())?
        .into_iter()
        .filter_map(|row| row.first().and_then(Value::as_text).cloned())
        .collect();
    let mut missing = Vec::new();
    for step in schema::STEPS.iter().filter(|step| {
        store
            .applied
            .iter()
            .any(|done| done.version == step.version)
    }) {
        for statement in schema::statements(step.sql) {
            let Some(name) = created_name(&statement) else {
                continue;
            };
            if !present.iter().any(|object| object == &name) {
                missing.push(format!(
                    "schema step {}: {name} is missing; finished runs may have been changed",
                    step.version
                ));
            }
        }
    }
    Ok(missing)
}

/// The name a `CREATE …` statement creates.
fn created_name(statement: &str) -> Option<String> {
    let words: Vec<&str> = statement.split_whitespace().collect();
    let index = match words.as_slice() {
        ["CREATE", "UNIQUE", "INDEX", ..] => 3,
        ["CREATE", "TABLE" | "INDEX" | "VIEW" | "TRIGGER", ..] => 2,
        _ => return None,
    };
    words
        .get(index)
        .map(|name| name.split('(').next().unwrap_or(name).to_owned())
}

/// Finished runs whose rows no longer match the seal they got.
fn broken_seals(store: &Store) -> Result<Vec<String>> {
    let mut broken = Vec::new();
    for row in store.rows(
        "SELECT run_id, seal FROM run WHERE status <> 'running' ORDER BY run_id",
        Vec::new(),
    )? {
        let run_id = display(&row[0]);
        match row[1].as_text() {
            None => broken.push(format!("run {run_id} finished without a seal")),
            Some(sealed) if *sealed != seal::compute(store, &run_id)? => {
                broken.push(format!("run {run_id}: its rows changed after it finished"));
            }
            Some(_) => {}
        }
    }
    Ok(broken)
}

/// Blobs whose bytes no longer hash to their key or length.
fn broken_blobs(store: &Store) -> Result<Vec<String>> {
    let mut broken = Vec::new();
    for row in store.rows("SELECT sha256 FROM blob ORDER BY sha256", Vec::new())? {
        let key = display(&row[0]);
        let content = store.rows(
            "SELECT length, bytes FROM blob WHERE sha256 = ?1",
            vec![Value::Text(key.clone())],
        )?;
        let intact = matches!(content.first().map(Vec::as_slice),
            Some([Value::Integer(length), Value::Blob(bytes)])
                if *length == bytes.len() as i64 && super::sha256_hex(bytes) == key);
        if !intact {
            broken.push(format!("blob {key}: its bytes no longer match their hash"));
        }
    }
    Ok(broken)
}

/// A value as plain text for people.
pub(crate) fn display(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Integer(number) => number.to_string(),
        Value::Real(number) => format!("{number}"),
        Value::Text(text) => text.clone(),
        Value::Blob(bytes) => format!("<{} bytes>", bytes.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::created_name;

    #[test]
    fn created_names_are_found_for_every_kind() {
        assert_eq!(created_name("CREATE TABLE run(x)").as_deref(), Some("run"));
        assert_eq!(
            created_name("CREATE UNIQUE INDEX b ON t(x)").as_deref(),
            Some("b")
        );
        assert_eq!(
            created_name("CREATE TRIGGER t BEFORE DELETE ON x BEGIN END;").as_deref(),
            Some("t")
        );
        assert_eq!(created_name("ALTER TABLE t ADD COLUMN y"), None);
    }
}
