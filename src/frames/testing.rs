//! Stand-ins for tests: bench executables that answer like the editor
//! frame suites (Criterion's list, `sample.json` and `benchmark.json` per
//! selected case, the frame report when asked for one), and a Cargo that
//! reports those executables as built.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// One case of a stand-in bench: id, nanoseconds per iteration, factor,
/// relative noise (±).
#[derive(Clone)]
pub(crate) struct Case(
    pub(crate) &'static str,
    pub(crate) f64,
    pub(crate) f64,
    pub(crate) f64,
);

pub(crate) const CASES: [Case; 3] = [
    Case("editor_frame_scroll/prose", 1000.0, 1.0, 0.01),
    Case(
        "editor_frame_table_typing/markdown_table_40x8",
        2000.0,
        1.0,
        0.01,
    ),
    Case("editor_frame_typing/markdown_prose_off", 500.0, 1.0, 0.01),
];

/// Writes a stand-in `editor_frames` executable into `dir`.
pub(crate) fn bench(dir: &Path, cases: &[Case], drift: Option<(&Path, f64)>) -> PathBuf {
    bench_named(dir, "editor_frames", cases, drift)
}

fn executable(path: &Path, script: &str) {
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Writes a stand-in bench executable `name` into `dir`: 10 samples per
/// selected case of `ns × factor × drift` per iteration with seeded noise;
/// `drift` names a launch counter file and the growth per launch.
pub(crate) fn bench_named(
    dir: &Path,
    name: &str,
    cases: &[Case],
    drift: Option<(&Path, f64)>,
) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let table: Vec<String> = cases
        .iter()
        .map(|Case(id, ns, factor, noise)| format!("{id} {ns} {factor} {noise}"))
        .collect();
    let (drift_file, step) = drift.map_or((String::new(), 0.0), |(file, step)| {
        (file.display().to_string(), step)
    });
    let script = format!(
        r#"#!/bin/sh
set -e
cases() {{ cat <<'CASES'
{table}
CASES
}}
if [ "$2" = --list ]; then cases | while read id ns f noise; do echo "$id: benchmark"; done; exit 0; fi
filter=""
while [ $# -gt 0 ]; do
  case "$1" in
    --warm-up-time|--measurement-time) shift 2;;
    --*) shift;;
    *) filter="$1"; shift;;
  esac
done
# Noise is seeded by this executable's launch count, so a run with a
# fixed --seed sees the same numbers every time.
counter="$0.launches"
launch=$(cat "$counter" 2>/dev/null || echo 0)
echo $((launch + 1)) > "$counter"
salt=$(basename "$(dirname "$0")" | cksum | cut -d ' ' -f 1)
drift=1
if [ -n "{drift_file}" ]; then
  n=$(cat "{drift_file}" 2>/dev/null || echo 0)
  echo $((n + 1)) > "{drift_file}"
  drift=$(awk -v n="$n" -v s={step} 'BEGIN {{ print 1 + n * s }}')
fi
wanted=$(printf '%s' "$filter" | sed -e 's/^\^(?://' -e 's/)\$$//' | tr -d '\\')
report=""
index=0
while read id ns f noise; do
  index=$((index + 1))
  if [ -n "$wanted" ]; then
    case "|$wanted|" in *"|$id|"*) ;; *) continue;; esac
  fi
  dir="$CRITERION_HOME/$(printf '%s' "$id" | tr / _)/new"
  mkdir -p "$dir"
  awk -v ns="$ns" -v f="$f" -v d="$drift" -v noise="$noise" -v seed="$((salt % 100000 * 10000 + launch * 100 + index))" 'BEGIN {{
    srand(seed); printf "{{\"sampling_mode\":\"Linear\",\"iters\":[";
    for (i = 1; i <= 10; i++) printf "%s%d", (i > 1 ? "," : ""), i;
    printf "],\"times\":[";
    for (i = 1; i <= 10; i++) printf "%s%.3f", (i > 1 ? "," : ""), ns * f * d * (1 + noise * (2 * rand() - 1)) * i;
    print "]}}" }}' > "$dir/sample.json"
  printf '{{"full_id":"%s"}}' "$id" > "$dir/benchmark.json"
  report="$report${{report:+,}}{{\"scenario_id\":\"$id\",\"frame_count\":100,\"p50_ms\":0.1,\"p99_ms\":0.2,\"measurement_contract\":{{\"markdown\":false}},\"markdown_work\":[[\"blocks\",0]]}}"
done <<CASES
{table}
CASES
if [ -n "$SCRATCHPAD_EDITOR_FRAMES_REPORT" ] && [ "{name}" = editor_frames ]; then
  printf '{{"scenarios":[%s]}}' "$report" > "$SCRATCHPAD_EDITOR_FRAMES_REPORT"
fi
"#,
        table = table.join("\n"),
    );
    let path = dir.join(name);
    executable(&path, &script);
    path
}

/// Writes a stand-in `cargo` into `dir`: `cargo bench --no-run --bench X …`
/// reports `$PWD/X` as built (each checkout holds its own stand-in
/// benches); every call is logged to `dir/cargo-calls`. Returns `dir`.
pub(crate) fn cargo(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let log = dir.join("cargo-calls");
    let script = format!(
        r#"#!/bin/sh
echo "$PWD $*" >> '{}'
[ "$1" = bench ] || exit 1
next=""
for arg in "$@"; do
  if [ "$next" = bench ]; then
    printf '{{"reason":"compiler-artifact","target":{{"name":"%s","kind":["bench"]}},"executable":"%s/%s"}}\n' "$arg" "$PWD" "$arg"
  fi
  next=""
  [ "$arg" = --bench ] && next=bench
done
exit 0
"#,
        log.display()
    );
    executable(&dir.join("cargo"), &script);
    dir.to_path_buf()
}

/// The next value of the JSON array in the file `variable` names (one per
/// call, the last repeated): readings a test feeds a child process.
pub(crate) fn next(variable: &str) -> Option<serde_json::Value> {
    let path = PathBuf::from(std::env::var_os(variable)?);
    let values: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let counter = path.with_extension("count");
    let count: usize = std::fs::read_to_string(&counter)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0);
    std::fs::write(&counter, (count + 1).to_string()).ok()?;
    values.get(count.min(values.len().checked_sub(1)?)).cloned()
}

/// Writes `dir/lens.toml` for a project at `root` writing into `dir/out`
/// and the store `dir/perf.db`; returns its path.
pub(crate) fn config(dir: &Path, root: &Path) -> PathBuf {
    let path = dir.join("lens.toml");
    std::fs::write(
        &path,
        format!(
            "project_name = \"fixture\"\nproject_root = \"{}\"\noutput_dir = \"{}\"\ndatabase = \"{}\"\n",
            root.display(),
            dir.join("out").display(),
            dir.join("perf.db").display()
        ),
    )
    .unwrap();
    path
}

/// The first column of every row of `sql`, as text.
pub(crate) fn texts(store: &crate::store::Store, sql: &str) -> Vec<String> {
    store
        .rows(sql, Vec::new())
        .unwrap()
        .iter()
        .map(|row| {
            crate::store::as_text(&row[0])
                .or_else(|| crate::store::as_number(&row[0]).map(|n| n.to_string()))
                .unwrap_or_default()
        })
        .collect()
}

/// A child's output for an assertion message.
pub(crate) fn explain(output: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Asserts that `output` ended with `code`; returns it for more checks.
pub(crate) fn expect(output: std::process::Output, code: i32, what: &str) -> std::process::Output {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{what}: {}",
        explain(&output)
    );
    output
}

/// The exit status a child reports for `error`: an [`ExitStatus`]'s code,
/// 2 for a usage error, else 1.
///
/// [`ExitStatus`]: crate::cli::scope::ExitStatus
pub(crate) fn exit_code(error: &anyhow::Error) -> i32 {
    eprintln!("error: {error:#}");
    if let Some(status) = error.downcast_ref::<crate::cli::scope::ExitStatus>() {
        return status.code;
    }
    if error.downcast_ref::<crate::selection::Usage>().is_some() {
        return 2;
    }
    1
}

/// A quiet machine as `environment::conditions` reads it.
pub(crate) fn quiet() -> serde_json::Value {
    serde_json::json!({"loadavg": "0.50 0.50 0.50 1/100 1",
        "cpu_pressure": "some avg10=0.00 avg60=0.00 avg300=0.00 total=0",
        "io_pressure": "some avg10=0.00 avg60=0.00 avg300=0.00 total=0",
        "power_supplies": {}, "temperatures_millicelsius": {}})
}

/// Asserts that the store refuses each statement with an error saying so.
pub(crate) fn refuses(store: &crate::store::Store, refused: &[(&str, &str)]) {
    for (sql, says) in refused {
        let error = store.execute(sql, Vec::new()).unwrap_err();
        assert!(format!("{error:#}").contains(says), "{error:#}");
    }
}
