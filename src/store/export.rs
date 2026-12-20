//! `splens db export`: a run's files, or everything an import read, back
//! out of the store byte for byte.
use super::{launch, Store};
use anyhow::{bail, Context, Result};
use std::path::{Component, Path, PathBuf};
use turso::Value as Sql;

/// Writes every file of `run_id` into `out` under its name, and each
/// launch's archived output under `launches/`. Returns the paths written.
pub(crate) fn run(store: &Store, run_id: &str, out: &Path) -> Result<Vec<PathBuf>> {
    let files = store.rows(
        "SELECT a.name, b.bytes FROM artifact a JOIN blob b ON b.sha256 = a.sha256 WHERE a.run_id = ?1 ORDER BY a.name",
        vec![Sql::Text(run_id.into())],
    )?;
    let launches = store.rows(
        "SELECT ordinal, output_path FROM launch WHERE run_id = ?1 AND output_sha256 IS NOT NULL ORDER BY ordinal",
        vec![Sql::Text(run_id.into())],
    )?;
    if files.is_empty() && launches.is_empty() {
        bail!("run {run_id} has no stored files (or does not exist)");
    }
    let mut written = Vec::new();
    for row in files {
        let [Sql::Text(name), Sql::Blob(bytes)] = row.as_slice() else {
            continue;
        };
        written.push(write(out, name, bytes)?);
    }
    for row in launches {
        let [Sql::Integer(ordinal), path] = row.as_slice() else {
            continue;
        };
        let bytes = launch::output(store, run_id, *ordinal)?.context("launch output")?;
        let name = path
            .as_text()
            .and_then(|path| Path::new(path).file_name())
            .map_or_else(
                || format!("launch-{ordinal}.ndjson"),
                |name| name.to_string_lossy().into_owned(),
            );
        written.push(write(out, &format!("launches/{name}"), &bytes)?);
    }
    Ok(written)
}

/// Writes every file import `import_id` read (except the database files it
/// skipped) into `out` under its path, as it was read.
pub(crate) fn import(store: &Store, import_id: &str, out: &Path) -> Result<Vec<PathBuf>> {
    let rows = store.rows(
        "SELECT f.path, f.sha256, b.bytes, l.run_id, l.ordinal FROM import_file f \
         LEFT JOIN blob b ON b.sha256 = f.sha256 \
         LEFT JOIN launch l ON l.output_sha256 = f.sha256 AND l.run_id = f.run_id \
         WHERE f.import_id = ?1 AND f.disposition <> 'skipped' ORDER BY f.path",
        vec![Sql::Text(import_id.into())],
    )?;
    if rows.is_empty() {
        bail!("import {import_id} read no files (or does not exist)");
    }
    let mut written = Vec::new();
    for row in rows {
        let [Sql::Text(path), Sql::Text(sha256), bytes, run, ordinal] = row.as_slice() else {
            continue;
        };
        let bytes = match (bytes, run, ordinal) {
            (Sql::Blob(bytes), ..) => bytes.clone(),
            (_, Sql::Text(run), Sql::Integer(ordinal)) => {
                launch::output(store, run, *ordinal)?.context("launch output")?
            }
            _ => bail!("{path} of import {import_id} is not stored"),
        };
        if super::sha256_hex(&bytes) != *sha256 {
            bail!("{path} of import {import_id} no longer matches its hash");
        }
        written.push(write(out, path, &bytes)?);
    }
    Ok(written)
}

/// Writes `bytes` to `out/name`; an existing different file is never
/// overwritten.
fn write(out: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let relative = Path::new(name);
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        bail!("refusing to export {name}: not a plain relative path");
    }
    let path = out.join(relative);
    if let Ok(existing) = std::fs::read(&path) {
        if existing == bytes {
            return Ok(path);
        }
        bail!(
            "{} exists with other content; export into an empty directory",
            path.display()
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}
