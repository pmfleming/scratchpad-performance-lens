//! Stable project identity, computed exactly as the quality lens computes
//! it (`rust-quality-lens/src/runs/project.rs`), so the same project has the
//! same key in both lenses' run histories.
use std::path::{Path, PathBuf};
use std::process::Command;

/// How a project is keyed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) project_id: String,
    pub(crate) root_commit: Option<String>,
    pub(crate) relative_root: Option<String>,
    pub(crate) path: String,
}

/// The quality lens's `stable_hash`: FNV-1a over 64 bits with its seed.
fn stable_hash(value: &str) -> String {
    let hash = value
        .bytes()
        .fold(1_469_598_103_934_665_603_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(1_099_511_628_211)
        });
    format!("{hash:016x}")
}

fn normalize_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Identifies the project rooted at `root`. Inside Git the key is the
/// repository's first root commit plus the project's directory relative to
/// the top level, so it survives moving or re-cloning the checkout and is
/// shared by worktrees. Elsewhere it is the canonical path.
pub(crate) fn identify(root: &Path) -> Identity {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let git = |args: &[&str]| {
        crate::process::text(Command::new("git").arg("-C").arg(&root).args(args))
            .filter(|text| !text.is_empty())
    };
    let top_level = git(&["rev-parse", "--show-toplevel"]).map(PathBuf::from);
    let root_commit = git(&["rev-list", "--max-parents=0", "HEAD"])
        .and_then(|roots| roots.lines().min().map(str::to_string));
    let relative_root = top_level.as_ref().map(|top| {
        let top = std::fs::canonicalize(top).unwrap_or_else(|_| top.clone());
        match root.strip_prefix(&top).map(normalize_slashes) {
            Ok(relative) if !relative.is_empty() => relative,
            _ => ".".to_string(),
        }
    });
    let project_id = match (&root_commit, &relative_root) {
        (Some(commit), Some(relative)) => stable_hash(&format!("git\0{commit}\0{relative}")),
        _ => stable_hash(&format!("path\0{}", normalize_slashes(&root))),
    };
    Identity {
        project_id,
        root_commit,
        relative_root,
        path: normalize_slashes(&root),
    }
}

#[cfg(test)]
mod tests {
    use super::{identify, stable_hash};

    fn git(root: &std::path::Path, args: &[&str]) {
        let output = crate::shared::run_command(root, &[&["git"][..], args].concat()).unwrap();
        assert!(output.status.success(), "git {args:?}");
    }

    #[test]
    fn clones_share_a_key_and_subdirectories_differ() {
        assert_eq!(
            stable_hash(""),
            "14650fb0739d0383",
            "the quality lens's seed"
        );
        let directory = tempfile::tempdir().unwrap();
        let origin = directory.path().join("origin");
        std::fs::create_dir_all(origin.join("inner")).unwrap();
        std::fs::write(origin.join("inner/lib.rs"), "").unwrap();
        git(&origin, &["init", "-q"]);
        git(&origin, &["add", "."]);
        git(
            &origin,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "first",
            ],
        );
        let first = identify(&origin);
        assert_eq!(first.relative_root.as_deref(), Some("."));
        git(directory.path(), &["clone", "-q", "origin", "clone"]);
        let clone = identify(&directory.path().join("clone"));
        assert_eq!(clone.project_id, first.project_id);
        let inner = identify(&origin.join("inner"));
        assert_eq!(inner.relative_root.as_deref(), Some("inner"));
        assert_ne!(inner.project_id, first.project_id);
        let outside = tempfile::tempdir().unwrap();
        assert!(identify(outside.path()).root_commit.is_none());
    }
}
