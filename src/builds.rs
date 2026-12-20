//! Executables built once per `measure` invocation.
//!
//! One `cargo build --release` covers every probe the run needs and one
//! `cargo bench --no-run` every bench target. Cargo stays the judge of
//! freshness: executable paths come only from its `compiler-artifact`
//! messages, never from directory names or modification times. Each
//! executable's SHA-256 and length are recorded for the run.
use crate::artifacts::measure_run::{ExecutableIdentity, ExecutableRole, PhaseKind};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct RunBuilds {
    root: PathBuf,
    /// Cargo's `--target-dir`, when the caller names one.
    target_dir: Option<PathBuf>,
    target_directory: Option<PathBuf>,
    built: HashMap<(ExecutableRole, String), Result<PathBuf, String>>,
    identities: Vec<ExecutableIdentity>,
}

thread_local! {
    static RUN_BUILDS: RefCell<Option<RunBuilds>> = const { RefCell::new(None) };
    /// A stand-in Cargo for this thread's tests.
    #[cfg(test)]
    static TEST_CARGO: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Runs `work` with a build registry for `root`: executables built inside it
/// are built once and reused, and the target directory is asked once.
pub(crate) fn with_run_builds<T>(root: &Path, work: impl FnOnce() -> T) -> T {
    let builds = RunBuilds {
        root: root.to_owned(),
        ..RunBuilds::default()
    };
    crate::scoped::with_value(&RUN_BUILDS, builds, work)
}

/// [`with_run_builds`], with Cargo building into `target_dir`.
pub(crate) fn with_run_builds_into<T>(
    root: &Path,
    target_dir: &Path,
    work: impl FnOnce() -> T,
) -> T {
    let builds = RunBuilds {
        root: root.to_owned(),
        target_dir: Some(target_dir.to_owned()),
        ..RunBuilds::default()
    };
    crate::scoped::with_value(&RUN_BUILDS, builds, work)
}

fn with_registry<T>(root: &Path, use_it: impl FnOnce(&mut RunBuilds) -> T) -> Option<T> {
    RUN_BUILDS.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .filter(|builds| builds.root == root)
            .map(use_it)
    })
}

/// The identities of the executables built since the last call.
pub(crate) fn take_identities() -> Vec<ExecutableIdentity> {
    RUN_BUILDS.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|builds| std::mem::take(&mut builds.identities))
            .unwrap_or_default()
    })
}

/// Cargo's target directory for `root`, asked once per run.
pub(crate) fn target_directory(root: &Path, resolve: impl FnOnce() -> PathBuf) -> PathBuf {
    if let Some(Some(cached)) = with_registry(root, |builds| builds.target_directory.clone()) {
        return cached;
    }
    let resolved = resolve();
    with_registry(root, |builds| {
        builds.target_directory = Some(resolved.clone());
    });
    resolved
}

/// Builds every listed probe and bench target in one Cargo call per kind.
/// A failed batch is retried target by target, so one broken target fails
/// only the producers that need it, as when each producer built its own.
pub(crate) fn prebuild(root: &Path, probes: &[&str], benches: &[&str]) {
    for (role, targets) in [
        (ExecutableRole::Probe, probes),
        (ExecutableRole::Bench, benches),
    ] {
        if targets.is_empty() {
            continue;
        }
        if let Err(error) = build(root, role, targets) {
            eprintln!("Batch {role:?} build failed; building each target alone: {error:#}");
            for target in targets {
                let _ = build(root, role, &[target]);
            }
        }
    }
}

/// The executable of probe `bin`, built now unless this run already built it.
pub(crate) fn probe(root: &Path, bin: &str) -> Result<PathBuf> {
    executable(root, ExecutableRole::Probe, bin)
}

/// The executable of bench target `suite`, built now unless this run already
/// built it.
pub(crate) fn bench(root: &Path, suite: &str) -> Result<PathBuf> {
    executable(root, ExecutableRole::Bench, suite)
}

/// Registers `path` as this run's executable of bench target `suite`.
#[cfg(test)]
pub(crate) fn register_bench(root: &Path, suite: &str, path: PathBuf) {
    with_registry(root, |builds| {
        builds
            .built
            .insert((ExecutableRole::Bench, suite.to_owned()), Ok(path))
    });
}

fn executable(root: &Path, role: ExecutableRole, target: &str) -> Result<PathBuf> {
    let key = (role, target.to_owned());
    if let Some(Some(built)) = with_registry(root, |builds| builds.built.get(&key).cloned()) {
        return built.map_err(|error| anyhow!(error));
    }
    let mut built = build(root, role, &[target])?;
    built
        .remove(target)
        .context("Cargo reported no executable for the requested target")
}

fn build(root: &Path, role: ExecutableRole, targets: &[&str]) -> Result<HashMap<String, PathBuf>> {
    let result = cargo_build(root, role, targets);
    with_registry(root, |builds| {
        for target in targets {
            let entry = match &result {
                Ok(paths) => paths.get(*target).cloned().ok_or_else(|| {
                    "Cargo reported no executable for the requested target; refusing a guessed/stale binary".to_owned()
                }),
                Err(error) => Err(format!("{error:#}")),
            };
            builds.built.insert((role, (*target).to_owned()), entry);
        }
    });
    let paths = result?;
    for (target, path) in &paths {
        let identity = identify(role, target, path)?;
        with_registry(root, |builds| builds.identities.push(identity));
    }
    Ok(paths)
}

fn cargo_build(
    root: &Path,
    role: ExecutableRole,
    targets: &[&str],
) -> Result<HashMap<String, PathBuf>> {
    let cargo = cargo_program();
    let (mut args, flag, kind) = match role {
        ExecutableRole::Probe => (vec![cargo.as_str(), "build", "--release"], "--bin", "bin"),
        ExecutableRole::Bench => (
            vec![cargo.as_str(), "bench", "--no-run"],
            "--bench",
            "bench",
        ),
    };
    args.extend(["--quiet", "--message-format=json-render-diagnostics"]);
    let target_dir = with_registry(root, |builds| builds.target_dir.clone()).flatten();
    let target_dir = target_dir.map(|dir| dir.display().to_string());
    if let Some(dir) = &target_dir {
        args.extend(["--target-dir", dir.as_str()]);
    }
    for target in targets {
        args.extend([flag, target]);
    }
    let span = crate::phases::start(PhaseKind::Build, args.join(" "));
    let output = crate::shared::run_command(root, &args)?;
    crate::phases::record_build(&span, &output.stdout, output.status.success());
    if !output.status.success() {
        bail!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(targets
        .iter()
        .filter_map(|target| {
            executable_from_messages(root, &output.stdout, target, kind)
                .map(|path| ((*target).to_owned(), path))
        })
        .collect())
}

/// The Cargo program; a test may substitute a stand-in that answers like Cargo.
fn cargo_program() -> String {
    #[cfg(test)]
    if let Some(stand_in) = TEST_CARGO.with(|slot| slot.borrow().clone()) {
        return stand_in;
    }
    "cargo".into()
}

/// The last executable Cargo reported for target `name` of `kind`.
pub(crate) fn executable_from_messages(
    root: &Path,
    bytes: &[u8],
    name: &str,
    kind: &str,
) -> Option<PathBuf> {
    let executable = String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact"
                && message["target"]["name"] == name
                && message["target"]["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|k| k == kind))
        })
        .filter_map(|message| message["executable"].as_str().map(PathBuf::from))
        .next_back()?;
    Some(if executable.is_absolute() {
        executable
    } else {
        root.join(executable)
    })
}

fn identify(role: ExecutableRole, target: &str, path: &Path) -> Result<ExecutableIdentity> {
    let _span = crate::phases::start(PhaseKind::ExecutableHash, target);
    let mut file =
        std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = Sha256::new();
    let length = std::io::copy(&mut file, &mut hasher)?;
    Ok(ExecutableIdentity {
        role,
        target: target.to_owned(),
        path: path.to_string_lossy().into_owned(),
        sha256: format!("{:x}", hasher.finalize()),
        length_bytes: length,
    })
}

#[cfg(test)]
mod tests {
    use super::{executable_from_messages, identify, with_run_builds};
    use crate::artifacts::measure_run::ExecutableRole;
    use std::path::Path;

    #[test]
    fn executable_path_comes_from_matching_cargo_artifact_not_default_target() {
        let root = Path::new("/workspace");
        let messages = br#"{"reason":"compiler-artifact","target":{"name":"other","kind":["bin"]},"executable":"/wrong"}
{"reason":"compiler-artifact","target":{"name":"probe","kind":["lib"]},"executable":null}
{"reason":"compiler-artifact","target":{"name":"probe","kind":["bin"]},"executable":"custom-build/triple/release/probe"}
{"reason":"compiler-artifact","target":{"name":"suite","kind":["bench"]},"executable":"/t/release/deps/suite-0a1b"}"#;
        assert_eq!(
            executable_from_messages(root, messages, "probe", "bin"),
            Some(root.join("custom-build/triple/release/probe"))
        );
        assert_eq!(
            executable_from_messages(root, messages, "suite", "bench"),
            Some("/t/release/deps/suite-0a1b".into())
        );
        assert_eq!(
            executable_from_messages(root, messages, "suite", "bin"),
            None
        );
        assert_eq!(executable_from_messages(root, b"", "probe", "bin"), None);
    }

    #[test]
    fn identity_is_the_sha256_and_length_of_the_launched_bytes() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("probe");
        std::fs::write(&path, b"abc")?;
        let identity = identify(ExecutableRole::Probe, "probe", &path)?;
        assert_eq!(
            identity.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(identity.length_bytes, 3);
        Ok(())
    }

    /// Installs on this thread a stand-in `cargo` that answers like Cargo:
    /// it reports an executable for each target named `good` or `other`,
    /// fails when asked for `broken`, and logs every call.
    #[cfg(unix)]
    pub(crate) fn stand_in_cargo(dir: &Path) -> anyhow::Result<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("cargo-calls");
        let cargo = dir.join("cargo");
        std::fs::write(
            &cargo,
            format!(
                r#"#!/bin/sh
echo "$*" >> '{log}'
status=0
for arg in "$@"; do
  case "$arg" in
    broken) status=101 ;;
    good|other) printf '{{"reason":"compiler-artifact","package_id":"path+file:///p","fresh":true,"target":{{"name":"%s","kind":["bin","bench"]}},"executable":"{dir}/%s"}}\n' "$arg" "$arg" ;;
  esac
done
exit $status
"#,
                log = log.display(),
                dir = dir.display(),
            ),
        )?;
        std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755))?;
        for name in ["good", "other"] {
            std::fs::write(dir.join(name), name)?;
        }
        super::TEST_CARGO.with(|slot| slot.replace(Some(cargo.to_string_lossy().into_owned())));
        Ok(log)
    }

    #[cfg(unix)]
    #[test]
    fn a_run_builds_once_and_a_failed_target_fails_alone() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let log = stand_in_cargo(root)?;
        let calls = || std::fs::read_to_string(&log).unwrap_or_default();
        with_run_builds(root, || {
            super::prebuild(root, &["good", "broken", "other"], &["other"]);
            // One probe batch, each probe alone after it failed, one bench batch.
            assert_eq!(calls().lines().count(), 5);
            assert!(calls().lines().last().unwrap().contains("bench --no-run"));
            assert_eq!(super::probe(root, "good").unwrap(), root.join("good"));
            assert!(super::probe(root, "broken").is_err());
            assert_eq!(super::bench(root, "other").unwrap(), root.join("other"));
            assert_eq!(calls().lines().count(), 5, "no rebuild inside the run");
            let identities = super::take_identities();
            assert_eq!(identities.len(), 3);
            assert!(identities.iter().all(|identity| identity.length_bytes > 0));
        });
        // Outside a run every request asks Cargo again.
        assert!(super::probe(root, "good").is_ok());
        assert_eq!(calls().lines().count(), 6);
        Ok(())
    }
}
