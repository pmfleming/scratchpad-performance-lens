//! One launch of a probe or bench executable and its archived output.
//!
//! The output is kept one line per `event` row, verbatim, and its SHA-256
//! and length are recorded, so an export reproduces the file byte for byte;
//! output that is not UTF-8 is kept whole as a blob instead.
use super::{real, record, text, Store};
use anyhow::{bail, Result};
use turso::Value as Sql;

/// A launch as the run or an import knows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Launch {
    pub(crate) producer: Option<String>,
    pub(crate) kind: &'static str,
    pub(crate) executable_path: String,
    pub(crate) executable_sha256: Option<String>,
    /// As passed; `None` when not known (an imported launch).
    pub(crate) arguments: Option<Vec<String>>,
    pub(crate) group: Option<String>,
    pub(crate) started_at: Option<f64>,
    pub(crate) elapsed_seconds: Option<f64>,
    pub(crate) exit_code: Option<i64>,
    pub(crate) timed_out: Option<bool>,
    pub(crate) output_path: Option<String>,
    pub(crate) stderr_path: Option<String>,
}

/// Inserts launch `ordinal` of `run_id` with its archived output and stderr.
pub(crate) fn insert(
    store: &Store,
    run_id: &str,
    ordinal: i64,
    launch: &Launch,
    output: Option<&[u8]>,
    stderr: Option<&[u8]>,
) -> Result<()> {
    let stderr_sha256 = stderr.map(|bytes| record::blob(store, bytes)).transpose()?;
    let lines = output.and_then(|bytes| std::str::from_utf8(bytes).ok());
    if let (Some(bytes), None) = (output, lines) {
        record::blob(store, bytes)?;
    }
    let arguments = match &launch.arguments {
        Some(arguments) => serde_json::to_string(arguments)?,
        None => "null".to_owned(),
    };
    store.execute(
        "INSERT INTO launch(run_id, ordinal, producer, kind, executable_path, executable_sha256, arguments, \
         group_name, started_at, elapsed_seconds, exit_code, timed_out, output_path, output_sha256, output_length, \
         output_ends_with_newline, stderr_path, stderr_sha256) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        vec![
            Sql::Text(run_id.into()),
            Sql::Integer(ordinal),
            text(launch.producer.clone()),
            Sql::Text(launch.kind.into()),
            Sql::Text(launch.executable_path.clone()),
            text(launch.executable_sha256.clone()),
            Sql::Text(arguments),
            text(launch.group.clone()),
            real(launch.started_at),
            real(launch.elapsed_seconds),
            launch.exit_code.map_or(Sql::Null, Sql::Integer),
            launch.timed_out.map_or(Sql::Null, |flag| Sql::Integer(i64::from(flag))),
            text(launch.output_path.clone()),
            text(output.map(super::sha256_hex)),
            output.map_or(Sql::Null, |bytes| Sql::Integer(bytes.len() as i64)),
            output.map_or(Sql::Null, |bytes| {
                Sql::Integer(i64::from(bytes.last() == Some(&b'\n')))
            }),
            text(launch.stderr_path.clone()),
            text(stderr_sha256),
        ],
    )?;
    if let Some(lines) = lines {
        events(store, run_id, ordinal, lines)?;
    }
    Ok(())
}

fn events(store: &Store, run_id: &str, launch: i64, output: &str) -> Result<()> {
    let body = output.strip_suffix('\n').unwrap_or(output);
    if output.is_empty() {
        return Ok(());
    }
    for (ordinal, line) in (0_i64..).zip(body.split('\n')) {
        let parsed: Option<serde_json::Value> = serde_json::from_str(line).ok();
        let field = |name: &str| {
            parsed
                .as_ref()
                .and_then(|value| value[name].as_str().map(str::to_owned))
        };
        store.execute(
            "INSERT INTO event(run_id, launch, ordinal, event, scenario, line) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            vec![
                Sql::Text(run_id.into()),
                Sql::Integer(launch),
                Sql::Integer(ordinal),
                text(field("event")),
                text(field("scenario")),
                Sql::Text(line.into()),
            ],
        )?;
    }
    Ok(())
}

/// The archived output of launch `ordinal`, rebuilt from its lines (or its
/// blob) and checked against its recorded hash.
pub(crate) fn output(store: &Store, run_id: &str, ordinal: i64) -> Result<Option<Vec<u8>>> {
    let rows = store.rows(
        "SELECT output_sha256, output_ends_with_newline FROM launch WHERE run_id = ?1 AND ordinal = ?2",
        vec![Sql::Text(run_id.into()), Sql::Integer(ordinal)],
    )?;
    let Some([Sql::Text(sha256), newline]) = rows.first().map(Vec::as_slice) else {
        return Ok(None);
    };
    let blob = store.rows(
        "SELECT bytes FROM blob WHERE sha256 = ?1",
        vec![Sql::Text(sha256.clone())],
    )?;
    let bytes = match blob.first().map(Vec::as_slice) {
        Some([Sql::Blob(bytes)]) => bytes.clone(),
        _ => from_lines(store, run_id, ordinal, newline.as_integer() == Some(&1))?,
    };
    if super::sha256_hex(&bytes) != *sha256 {
        bail!("launch {ordinal} of run {run_id}: its stored output no longer matches its hash");
    }
    Ok(Some(bytes))
}

fn from_lines(store: &Store, run_id: &str, launch: i64, newline: bool) -> Result<Vec<u8>> {
    let lines: Vec<String> = store
        .rows(
            "SELECT line FROM event WHERE run_id = ?1 AND launch = ?2 ORDER BY ordinal",
            vec![Sql::Text(run_id.into()), Sql::Integer(launch)],
        )?
        .into_iter()
        .filter_map(|row| row.first().and_then(Sql::as_text).cloned())
        .collect();
    let mut text = lines.join("\n");
    if newline {
        text.push('\n');
    }
    Ok(text.into_bytes())
}
