//! One launch of a probe or bench executable and its archived output.
//!
//! The output is kept one line per `event` row, verbatim, and its SHA-256
//! and length are recorded, so an export reproduces the file byte for byte;
//! output that is not UTF-8 is kept whole as a blob instead.
use super::rows::{self, insert, Conflict};
use super::{record, Store};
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
    /// Why the lens stopped the launch, if it did.
    pub(crate) stopped: Option<String>,
}

/// Inserts launch `ordinal` of `run_id` with its archived output and stderr.
pub(crate) fn insert_launch(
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
    let row = rows::LaunchRow {
        run_id,
        ordinal,
        producer: launch.producer.as_deref(),
        kind: launch.kind,
        executable_path: &launch.executable_path,
        executable_sha256: launch.executable_sha256.as_deref(),
        arguments: serde_json::to_string(&launch.arguments)?,
        group_name: launch.group.as_deref(),
        started_at: launch.started_at,
        elapsed_seconds: launch.elapsed_seconds,
        exit_code: launch.exit_code,
        timed_out: launch.timed_out,
        output_path: launch.output_path.as_deref(),
        output_sha256: output.map(super::sha256_hex),
        output_length: output.map(<[u8]>::len),
        output_ends_with_newline: output.map(|bytes| bytes.last() == Some(&b'\n')),
        stderr_path: launch.stderr_path.as_deref(),
        stderr_sha256,
        stopped: launch.stopped.as_deref(),
    };
    insert(store, "launch", &row, Conflict::Fail)?;
    if let Some(lines) = lines {
        events(store, run_id, ordinal, lines)?;
    }
    Ok(())
}

fn events(store: &Store, run_id: &str, launch: i64, output: &str) -> Result<()> {
    if output.is_empty() {
        return Ok(());
    }
    let body = output.strip_suffix('\n').unwrap_or(output);
    for (ordinal, line) in (0_i64..).zip(body.split('\n')) {
        let parsed: Option<serde_json::Value> = serde_json::from_str(line).ok();
        let field = |name: &str| {
            parsed
                .as_ref()
                .and_then(|value| value[name].as_str().map(str::to_owned))
        };
        let row = rows::Event {
            run_id,
            launch,
            ordinal,
            event: field("event"),
            scenario: field("scenario"),
            line,
        };
        insert(store, "event", &row, Conflict::Fail)?;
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
        _ => {
            let lines = store.texts(
                "SELECT line FROM event WHERE run_id = ?1 AND launch = ?2 ORDER BY ordinal",
                vec![Sql::Text(run_id.into()), Sql::Integer(ordinal)],
            )?;
            let mut text = lines.join("\n");
            if newline.as_integer() == Some(&1) {
                text.push('\n');
            }
            text.into_bytes()
        }
    };
    if super::sha256_hex(&bytes) != *sha256 {
        bail!("launch {ordinal} of run {run_id}: its stored output no longer matches its hash");
    }
    Ok(Some(bytes))
}
