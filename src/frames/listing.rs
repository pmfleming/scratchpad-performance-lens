//! A bench executable's own list of its cases (Criterion's `--list`), which
//! times nothing and builds no fixture. The list is the inventory of the
//! development cases; what a launch then produces is checked against it.
use super::{Executable, Listings};
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;
use std::process::{Command, Stdio};

/// The Criterion ids `executable` lists, in its order.
pub(crate) fn list(executable: &Executable, root: &Path) -> Result<Vec<String>> {
    // Criterion writes nothing in list mode; both paths point at a sink so
    // that a bench which did would not write into the project.
    let mut command = Command::new(&executable.path);
    command
        .args(["--bench", "--list"])
        .current_dir(root)
        .env("CRITERION_HOME", std::env::temp_dir().join("splens-list"))
        .env("SCRATCHPAD_EDITOR_FRAMES_REPORT", "/dev/null")
        .stdin(Stdio::null());
    let output = crate::process::when_not_busy(|| command.output())
        .with_context(|| format!("listing {}", executable.path.display()))?;
    ensure!(
        output.status.success(),
        "{} --bench --list exited with {}: {}",
        executable.path.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    parse(&String::from_utf8_lossy(&output.stdout))
        .with_context(|| format!("the list of {}", executable.path.display()))
}

/// The ids of Criterion's terse list (`ID: benchmark` lines), in order.
pub(crate) fn parse(text: &str) -> Result<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();
    for id in text
        .lines()
        .filter_map(|line| line.strip_suffix(": benchmark"))
    {
        if ids.iter().any(|seen| seen == id) {
            bail!("case {id} is listed twice");
        }
        ids.push(id.to_owned());
    }
    ensure!(!ids.is_empty(), "the executable lists no case");
    Ok(ids)
}

/// Lists every executable of `executables`.
pub(crate) fn list_all(executables: &[Executable], root: &Path) -> Result<Listings> {
    executables
        .iter()
        .map(|executable| Ok((executable.suite.clone(), list(executable, root)?)))
        .collect()
}

/// SHA-256 of the listings, suite by suite in order.
pub(crate) fn digest(listings: &Listings) -> String {
    crate::store::sha256_hex(serde_json::json!(listings).to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn the_terse_list_gives_ids_in_order_and_nothing_else() {
        let text = "Gnuplot not found, using plotters backend\nb/2: benchmark\n\na/1: benchmark\n";
        assert_eq!(parse(text).unwrap(), ["b/2", "a/1"]);
        assert!(parse("Gnuplot not found\n").is_err());
        assert!(parse("a/1: benchmark\na/1: benchmark\n")
            .unwrap_err()
            .to_string()
            .contains("twice"));
    }
}
