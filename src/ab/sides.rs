//! The two builds an A/B run compares, and where their executables come
//! from: a checkout built there through Cargo (as `measure` builds), a
//! revision of the project built in a checkout the lens makes and reuses,
//! or executables already built (identified by their SHA-256).
use crate::frames::{Executable, SUITES};
use crate::machine_lock::MeasureLock;
use crate::selection::usage;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

/// One side as given on the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Given {
    /// A checkout directory or a revision of the project.
    Source(String),
    /// Prebuilt executables, each `[SUITE=]PATH`.
    Executables(Vec<String>),
}

/// One side, resolved.
#[derive(Clone, Debug)]
pub(crate) struct Side {
    pub(crate) label: String,
    /// Where it came from, as the output and the store record it.
    pub(crate) origin: Value,
    pub(crate) executables: Vec<Executable>,
}

impl Side {
    pub(crate) fn executable(&self, suite: &str) -> Option<&Executable> {
        self.executables.iter().find(|e| e.suite == suite)
    }

    /// The side as the store's `frame_run.sides` records it.
    pub(crate) fn record(&self) -> Value {
        let executables: serde_json::Map<String, Value> = self
            .executables
            .iter()
            .map(|e| (e.suite.clone(), json!(e.sha256)))
            .collect();
        json!({"label": self.label, "origin": self.origin, "executables": executables})
    }
}

/// Where lens-made checkouts live and build.
pub(crate) struct Checkouts {
    pub(crate) directory: PathBuf,
}

impl Checkouts {
    fn target(&self) -> PathBuf {
        self.directory.join("target")
    }
}

/// Resolves `given` for the side called `label`.
pub(crate) fn resolve(
    label: &str,
    given: &Given,
    project_root: &Path,
    checkouts: &Checkouts,
    lock: &mut MeasureLock,
) -> Result<Side> {
    match given {
        Given::Executables(values) => prebuilt(label, values),
        Given::Source(value) if Path::new(value).is_dir() => {
            let directory = std::fs::canonicalize(value)?;
            eprintln!("ab: building {label} in {}", directory.display());
            Ok(Side {
                label: label.to_owned(),
                origin: json!({"checkout": directory}),
                executables: crate::frames::measure::build(&directory, None, lock)?,
            })
        }
        Given::Source(value) => revision(label, value, project_root, checkouts, lock),
    }
}

/// `[SUITE=]PATH` values; a bare path names its suite by its file name
/// (`editor_frames` or Cargo's `editor_frames-<hash>`).
fn prebuilt(label: &str, values: &[String]) -> Result<Side> {
    let mut executables: Vec<Executable> = Vec::new();
    for value in values {
        let (suite, path) = match value.split_once('=') {
            Some((suite, path)) if SUITES.contains(&suite) => (suite.to_owned(), path),
            _ => (suite_of(value)?, value.as_str()),
        };
        if executables.iter().any(|e| e.suite == suite) {
            return Err(usage(format!("--{label}-exe names {suite} twice")));
        }
        let path = std::fs::canonicalize(path)
            .map_err(|error| usage(format!("--{label}-exe {path}: {error}")))?;
        executables.push(Executable::identify(&suite, path)?);
    }
    Ok(Side {
        label: label.to_owned(),
        origin: json!({"executables": executables.iter().map(|e| json!({"suite": e.suite, "path": e.path})).collect::<Vec<_>>()}),
        executables,
    })
}

fn suite_of(path: &str) -> Result<String> {
    let name = Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    SUITES
        .iter()
        .find(|suite| {
            name == **suite
                || name
                    .strip_prefix(**suite)
                    .and_then(|rest| rest.strip_prefix('-'))
                    .is_some_and(|hash| hash.chars().all(|c| c.is_ascii_hexdigit()))
        })
        .map(|suite| (*suite).to_owned())
        .ok_or_else(|| {
            usage(format!(
                "{path}: name its suite as SUITE=PATH ({})",
                SUITES.join(" or ")
            ))
        })
}

/// A revision of the project, built in a checkout the lens makes under
/// `checkouts` (reused when it exists at that commit), into one target
/// directory all lens-made checkouts share.
fn revision(
    label: &str,
    value: &str,
    project_root: &Path,
    checkouts: &Checkouts,
    lock: &mut MeasureLock,
) -> Result<Side> {
    let commit = git(
        project_root,
        &["rev-parse", "--verify", &format!("{value}^{{commit}}")],
    )
    .map_err(|_| {
        usage(format!(
            "--{label} {value}: neither a directory nor a revision of {}",
            project_root.display()
        ))
    })?;
    let directory = checkouts.directory.join(&commit[..12]);
    let made = checkout(project_root, &directory, &commit)?;
    eprintln!(
        "ab: building {label} ({value} = {}) in {}",
        &commit[..12],
        directory.display()
    );
    let executables = crate::frames::measure::build(&directory, Some(&checkouts.target()), lock)?;
    let disk = json!({"checkout_bytes": size(&directory, Some(&checkouts.target())),
        "shared_target_bytes": size(&checkouts.target(), None)});
    eprintln!(
        "ab: lens-made checkouts in {} use {} (checkout) and {} (shared target directory); the lens never deletes them",
        checkouts.directory.display(),
        crate::shared::human_bytes(disk["checkout_bytes"].as_i64()),
        crate::shared::human_bytes(disk["shared_target_bytes"].as_i64())
    );
    Ok(Side {
        label: label.to_owned(),
        origin: json!({"revision": value, "commit": commit, "checkout": directory,
            "made_by_lens": made, "disk": disk}),
        executables,
    })
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .context("running git")?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Makes a detached checkout of `commit` at `directory` unless one is
/// there; returns whether the lens made it now. A directory that holds
/// another commit or changed files is refused, never touched.
fn checkout(project_root: &Path, directory: &Path, commit: &str) -> Result<bool> {
    if directory.exists() {
        let head = git(directory, &["rev-parse", "HEAD"])?;
        let status = git(
            directory,
            &["status", "--porcelain", "--untracked-files=no"],
        )?;
        if head != commit || !status.is_empty() {
            bail!(
                "{} exists but is not a clean checkout of {commit}; it is left as it is",
                directory.display()
            );
        }
        return Ok(false);
    }
    if let Some(parent) = directory.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git(
        project_root,
        &[
            "worktree",
            "add",
            "--detach",
            &directory.to_string_lossy(),
            commit,
        ],
    )?;
    Ok(true)
}

/// Bytes of the files under `directory`, leaving out `skip`.
fn size(directory: &Path, skip: Option<&Path>) -> i64 {
    walkdir::WalkDir::new(directory)
        .into_iter()
        .filter_entry(|entry| Some(entry.path()) != skip)
        .filter_map(Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .filter(std::fs::Metadata::is_file)
        .map(|metadata| metadata.len() as i64)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{checkout, git, prebuilt, suite_of};

    #[test]
    fn prebuilt_executables_name_their_suite_and_are_identified_by_hash() {
        let dir = tempfile::tempdir().unwrap();
        let cargo_named = dir.path().join("editor_frames-0a1b2c");
        std::fs::write(&cargo_named, b"abc").unwrap();
        let other = dir.path().join("budget");
        std::fs::write(&other, b"xyz").unwrap();
        let side = prebuilt(
            "base",
            &[
                cargo_named.display().to_string(),
                format!("frame_budget={}", other.display()),
            ],
        )
        .unwrap();
        assert_eq!(side.executables[0].suite, "editor_frames");
        assert_eq!(
            side.executables[0].sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(side.executables[1].suite, "frame_budget");
        assert!(suite_of("/x/budget").is_err());
        assert!(prebuilt(
            "base",
            &[
                cargo_named.display().to_string(),
                cargo_named.display().to_string()
            ]
        )
        .is_err());
    }

    #[test]
    fn a_revision_checkout_is_made_once_and_never_taken_over() -> anyhow::Result<()> {
        let root = crate::provenance::git_fixture()?;
        git(root.path(), &["add", "-A"])?;
        git(
            root.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "fixture",
            ],
        )?;
        let commit = git(root.path(), &["rev-parse", "HEAD"])?;
        let place = tempfile::tempdir()?;
        let directory = place.path().join("checkouts").join(&commit[..12]);
        assert!(checkout(root.path(), &directory, &commit)?, "made now");
        assert!(!checkout(root.path(), &directory, &commit)?, "reused");
        std::fs::write(directory.join("Cargo.lock"), "changed")?;
        let refused = checkout(root.path(), &directory, &commit).unwrap_err();
        assert!(refused.to_string().contains("left as it is"), "{refused}");
        git(
            root.path(),
            &[
                "worktree",
                "remove",
                "--force",
                &directory.to_string_lossy(),
            ],
        )?;
        Ok(())
    }
}
