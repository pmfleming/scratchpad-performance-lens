//! `splens plan TOOL --fast`: what a fast screen would run, the reference
//! and band each case would be compared with (pinned now, or what its
//! newest eligible run would give, or none and why), the expected minutes
//! of its first pass, and how often a screen with these bands is wrong on
//! this machine. Nothing is built, measured or written.
use super::options;
use crate::artifacts::selection_plan::SelectionRequest;
use crate::cli::plan;
use crate::config::LensConfig;
use crate::fast::band::Floors;
use crate::fast::reference::Reference;
use crate::fast::resolve::{self, Scope};
use crate::store::{as_number, as_text, Store};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;
use turso::Value as Sql;

/// What `plan --fast` was asked.
pub(in crate::cli) struct Asked<'a> {
    pub(in crate::cli) tool: &'a str,
    pub(in crate::cli) config: Option<&'a Path>,
    pub(in crate::cli) database: Option<&'a Path>,
    pub(in crate::cli) request: SelectionRequest,
    pub(in crate::cli) band_floors: &'a [String],
}

/// Seconds a Criterion case takes under the fast protocol: 1 s warm-up,
/// 2 s measurement and about 1.5 s of set-up (a group that fixes longer
/// windows takes them).
const CRITERION_CASE_SECONDS: f64 = 4.5;

pub(in crate::cli) fn run(asked: &Asked<'_>) -> Result<()> {
    let config = LensConfig::load(asked.config)?;
    let (project, _, selected) = plan::resolve(asked.tool, &config, &options(), &asked.request)?;
    let floors = Floors::read(&project.manifest, asked.band_floors)?;
    let definitions = super::definitions(&project, &selected);
    let database = crate::store::resolve(
        asked.database,
        crate::config::database(asked.config)?.as_deref(),
    )?;
    let store = Store::open_existing(&database).ok();
    println!(
        "{}",
        crate::fast::report::headline(asked.tool, definitions.len(), false)
    );
    let context = crate::provenance::compute_context(&config.project_root);
    let machine = crate::store::record::environment_identity(&context).map(|(_, id)| id);
    let resolved = match (&store, &machine) {
        (Some(store), Some(machine)) => {
            let project_id = crate::store::project::identify(&config.project_root).project_id;
            let scope = Scope {
                project_id: &project_id,
                machine,
                manifest: &project.manifest,
                floors,
            };
            Some(resolve::resolve(store, &scope, &definitions)?)
        }
        _ => None,
    };
    print!("{}", cases_text(&definitions, resolved.as_ref()));
    print!(
        "{}",
        minutes(&definitions, store.as_ref(), &config.project_root)
    );
    let identity = crate::frames::store::machine_identity(&config.project_root);
    for factor in [floors.criterion, floors.probe] {
        let rates = crate::fast::rates::for_machine(store.as_ref(), &identity, factor);
        println!("How wrong it can be: {}", crate::fast::rates::line(&rates));
    }
    println!("A Criterion case whose suite honours the requested 1 s + 2 s windows is measured under another protocol than a normal run: it is compared only with fast references (provisional) until one is pinned.");
    println!("A quiet screen is not proof: at these bands a +5% change is almost always missed and +10% usually is.");
    Ok(())
}

/// One line per case: its references (pinned or from history) and band, or
/// why it has none.
fn cases_text(
    definitions: &BTreeMap<String, String>,
    resolved: Option<&resolve::Resolved>,
) -> String {
    let now = crate::provenance::timestamp();
    let mut text = String::new();
    let mut unreferenced = 0;
    for (case_id, definition) in definitions {
        let references: Vec<&Reference> = resolved
            .map(|r| {
                r.references
                    .values()
                    .filter(|x| &x.case_id == case_id && &x.definition == definition)
                    .collect()
            })
            .unwrap_or_default();
        let Some(first) = references.first() else {
            unreferenced += 1;
            let why = resolved
                .and_then(|r| r.notes.iter().find(|n| n.starts_with(case_id.as_str())))
                .map_or("no run store or environment", String::as_str);
            text.push_str(&format!("  unreferenced  {why}\n"));
            continue;
        };
        let new = resolved.is_some_and(|r| r.new.iter().any(|n| n.case_id == *case_id));
        text.push_str(&format!(
            "  {:<13} {case_id}: {} coordinate(s), band {:.2}x, {}, {} from {}\n",
            if new { "would pin" } else { "pinned" },
            references.len(),
            first.half_width.exp(),
            first.protocol,
            first.label(now),
            first.source_run_id.as_deref().unwrap_or("-")
        ));
    }
    text.push_str(&format!(
        "{} cases: {} referenced, {unreferenced} unreferenced (judged on their budgets only; their first clean observation becomes a provisional reference)\n",
        definitions.len(),
        definitions.len() - unreferenced
    ));
    text
}

/// Expected minutes of the first pass: Criterion cases at the fast
/// windows, probe scenarios at the shortest launch of their group in the
/// newest finished run on this host that launched it.
fn minutes(definitions: &BTreeMap<String, String>, store: Option<&Store>, root: &Path) -> String {
    let criterion = definitions
        .keys()
        .filter(|case| case.starts_with("criterion/"))
        .count() as f64
        * CRITERION_CASE_SECONDS;
    let launches = store
        .map(|store| probe_seconds(store, root))
        .unwrap_or_default();
    let probes: f64 = launches.values().sum();
    format!(
        "expected first pass: {:.1} min ({:.0} s Criterion at 1 s + 2 s, {:.0} s probe launches once each from {} launch groups in the store's newest runs; repeats and the full check come on top)\n",
        (criterion + probes) / 60.0,
        criterion,
        probes,
        launches.len()
    )
}

/// The shortest launch of each probe argument list in the newest finished
/// promise run on this host.
fn probe_seconds(store: &Store, root: &Path) -> BTreeMap<String, f64> {
    let project = crate::store::project::identify(root).project_id;
    let rows = store
        .rows(
            "SELECT l.arguments, l.elapsed_seconds, l.producer FROM launch l JOIN run r ON r.run_id = l.run_id \
             WHERE r.project_id = ?1 AND l.kind = 'probe' AND r.status <> 'running' \
             AND r.run_id = (SELECT r2.run_id FROM run r2 JOIN launch l2 ON l2.run_id = r2.run_id \
                 WHERE r2.project_id = ?1 AND l2.kind = 'probe' ORDER BY r2.started_at DESC LIMIT 1)",
            vec![Sql::Text(project)],
        )
        .unwrap_or_default();
    let mut shortest: BTreeMap<String, f64> = BTreeMap::new();
    let launches = rows.iter().filter_map(|row| {
        let producer = as_text(&row[2]).unwrap_or_default();
        Some((
            format!("{producer}{}", as_text(&row[0])?),
            as_number(&row[1])?,
        ))
    });
    for (key, seconds) in launches {
        let entry = shortest.entry(key).or_insert(seconds);
        *entry = entry.min(seconds);
    }
    shortest
}
