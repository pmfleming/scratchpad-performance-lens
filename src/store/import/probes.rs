//! Archived probe output in `target/splens-probes`: one
//! `<probe>-<pid>-<start ns>.ndjson` per launch, with its `.stderr`.
use super::File;
use anyhow::{Context, Result};
use std::path::Path;

/// One archived launch.
#[derive(Clone, Debug)]
pub(crate) struct ProbeLaunch {
    pub(crate) probe: String,
    pub(crate) started_at: f64,
    pub(crate) output: File,
    pub(crate) stderr: Option<File>,
}

impl ProbeLaunch {
    pub(crate) fn files(&self) -> impl Iterator<Item = &File> {
        std::iter::once(&self.output).chain(self.stderr.as_ref())
    }
}

/// `name` as `(probe, pid, start ns)`.
fn parse(name: &str) -> Option<(&str, i64, u128)> {
    let stem = name.strip_suffix(".ndjson")?;
    let mut parts = stem.rsplitn(3, '-');
    let stamp = parts.next()?.parse().ok()?;
    let pid = parts.next()?.parse().ok()?;
    Some((parts.next()?, pid, stamp))
}

/// The launches process `pid` archived in `directory`, by start time.
pub(crate) fn read(directory: &Path, pid: i64) -> Result<Vec<ProbeLaunch>> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .with_context(|| format!("reading {}", directory.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    let mut launches = Vec::new();
    for name in &names {
        let Some((probe, owner, stamp)) = parse(name) else {
            continue;
        };
        if owner != pid {
            continue;
        }
        let read = |name: &str| -> Result<Option<File>> {
            let path = directory.join(name);
            if !path.is_file() {
                return Ok(None);
            }
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            Ok(Some(File::new(format!("probe-logs/{name}"), bytes)))
        };
        let stderr_name = format!("{}.stderr", name.trim_end_matches(".ndjson"));
        launches.push(ProbeLaunch {
            probe: probe.to_owned(),
            started_at: stamp as f64 / 1e9,
            output: read(name)?.context("probe output vanished while importing")?,
            stderr: read(&stderr_name)?,
        });
    }
    launches.sort_by(|left, right| left.started_at.total_cmp(&right.started_at));
    Ok(launches)
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn names_carry_probe_pid_and_start() {
        assert_eq!(
            parse("capacity_probe-1315613-1797638859333277073.ndjson"),
            Some(("capacity_probe", 1_315_613, 1_797_638_859_333_277_073))
        );
        assert_eq!(
            parse("realistic_frame_metrics-7-12.ndjson"),
            Some(("realistic_frame_metrics", 7, 12))
        );
        assert_eq!(parse("capacity_probe-1-2.stderr"), None);
    }
}
