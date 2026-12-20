//! Which development cases a frames or A/B run measures, resolved against
//! the executables' own lists before anything is timed.
//!
//! As for promise runs: several values of one flag are a union, different
//! flags intersect, and every value must name something that exists. A
//! `--case` is one exact id (`GROUP/PARAMETER`, or the store's
//! `development/SUITE/GROUP/PARAMETER`); `--case-glob` is a pattern over the
//! listed ids (`*` any run of characters, `?` one), allowed for development
//! cases only. `--case` and `--case-glob` together are one union.
use super::{DevCase, Listings};
use crate::selection::usage;
use anyhow::Result;
use std::collections::BTreeSet;

/// The selection flags of a frames or A/B run.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Request {
    pub(crate) benches: Vec<String>,
    pub(crate) cases: Vec<String>,
    pub(crate) globs: Vec<String>,
}

impl Request {
    pub(crate) fn filtered(&self) -> bool {
        !(self.benches.is_empty() && self.cases.is_empty() && self.globs.is_empty())
    }
}

/// One listed case and whether the run measures it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) case: DevCase,
    pub(crate) selected: bool,
    pub(crate) reason: String,
}

/// A resolved selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    /// Every listed case, suite by suite in listing order.
    pub(crate) items: Vec<Item>,
    /// Each `--case-glob` with the ids it matched.
    pub(crate) globs: Vec<(String, Vec<String>)>,
    /// Every listed case is selected.
    pub(crate) full: bool,
}

impl Selection {
    /// The selected cases, in listing order.
    pub(crate) fn selected(&self) -> Vec<DevCase> {
        self.items
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.case.clone())
            .collect()
    }
}

/// Resolves `request` against `listings`; a usage error (exit 2) for a
/// value that names nothing, a value given twice, or an empty selection.
pub(crate) fn resolve(listings: &Listings, request: &Request) -> Result<Selection> {
    duplicates(request)?;
    let all: Vec<DevCase> = listings
        .iter()
        .flat_map(|(suite, ids)| ids.iter().map(|id| DevCase::new(suite, id)))
        .collect();
    let suites = benches(listings, request)?;
    let (named, globs) = named(&all, request)?;
    let mut items = Vec::with_capacity(all.len());
    for case in all {
        let reason = reason(&case, &suites, named.as_ref(), request);
        items.push(Item {
            selected: reason.is_none(),
            reason: reason.unwrap_or_else(|| selected_reason(request)),
            case,
        });
    }
    let chosen = items.iter().filter(|item| item.selected).count();
    if chosen == 0 {
        return Err(usage(
            "the selection names no case that every flag admits (--bench and --case/--case-glob intersect)",
        ));
    }
    Ok(Selection {
        full: chosen == items.len(),
        items,
        globs,
    })
}

fn duplicates(request: &Request) -> Result<()> {
    crate::selection::resolve::given_once(&[
        ("--bench", &request.benches),
        ("--case", &request.cases),
        ("--case-glob", &request.globs),
    ])
}

/// The suites `--bench` admits: all when none is given.
fn benches(listings: &Listings, request: &Request) -> Result<BTreeSet<String>> {
    if request.benches.is_empty() {
        return Ok(listings.keys().cloned().collect());
    }
    for bench in &request.benches {
        if !listings.contains_key(bench) {
            return Err(usage(format!(
                "--bench {bench}: no such suite here (listed: {})",
                listings.keys().cloned().collect::<Vec<_>>().join(", ")
            )));
        }
    }
    Ok(request.benches.iter().cloned().collect())
}

/// The cases `--case` and `--case-glob` name (none given: no restriction),
/// and each glob with what it matched.
type Named = (Option<BTreeSet<DevCase>>, Vec<(String, Vec<String>)>);

fn named(all: &[DevCase], request: &Request) -> Result<Named> {
    if request.cases.is_empty() && request.globs.is_empty() {
        return Ok((None, Vec::new()));
    }
    let mut named = BTreeSet::new();
    for value in &request.cases {
        let found: Vec<&DevCase> = all.iter().filter(|case| exact(case, value)).collect();
        if found.is_empty() {
            return Err(usage(format!("--case {value}: no listed case has this id")));
        }
        named.extend(found.into_iter().cloned());
    }
    let mut globs = Vec::new();
    for pattern in &request.globs {
        let found: Vec<&DevCase> = all
            .iter()
            .filter(|case| matches(pattern, &case.id))
            .collect();
        if found.is_empty() {
            return Err(usage(format!(
                "--case-glob {pattern}: matches no listed case"
            )));
        }
        globs.push((
            pattern.clone(),
            found.iter().map(|case| case.id.clone()).collect(),
        ));
        named.extend(found.into_iter().cloned());
    }
    Ok((Some(named), globs))
}

fn exact(case: &DevCase, value: &str) -> bool {
    case.id == value || case.case_id() == value
}

/// Why `case` is not selected; `None` when it is.
fn reason(
    case: &DevCase,
    suites: &BTreeSet<String>,
    named: Option<&BTreeSet<DevCase>>,
    request: &Request,
) -> Option<String> {
    if !suites.contains(&case.suite) {
        return Some(format!("not among --bench {}", request.benches.join(", ")));
    }
    match named {
        Some(named) if !named.contains(case) => Some("not among --case/--case-glob".into()),
        _ => None,
    }
}

fn selected_reason(request: &Request) -> String {
    if request.filtered() {
        "selected".into()
    } else {
        "every listed case (no selection flag)".into()
    }
}

/// Whether `text` matches `pattern`: `*` any run of characters (`/`
/// included), `?` one character, anything else itself.
pub(crate) fn matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    // Iterative matching with one backtrack point, linear in practice.
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((star_p, star_t)) => {
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, star_t + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::{matches, resolve, Request};
    use crate::frames::Listings;

    fn listings() -> Listings {
        [
            (
                "editor_frames".to_owned(),
                vec![
                    "editor_frame_scroll/prose".to_owned(),
                    "editor_frame_table_typing/markdown_table_40x8".to_owned(),
                    "editor_frame_table_add_row/markdown_table_40x8".to_owned(),
                ],
            ),
            (
                "frame_budget".to_owned(),
                vec!["scroll_stress_latency/1048576".to_owned()],
            ),
        ]
        .into_iter()
        .collect()
    }

    fn request(benches: &[&str], cases: &[&str], globs: &[&str]) -> Request {
        let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect();
        Request {
            benches: owned(benches),
            cases: owned(cases),
            globs: owned(globs),
        }
    }

    fn ids(request: &Request) -> Vec<String> {
        resolve(&listings(), request)
            .unwrap()
            .selected()
            .into_iter()
            .map(|case| case.id)
            .collect()
    }

    #[test]
    fn globs_match_any_run_and_one_character() {
        assert!(matches("editor_frame_table_*", "editor_frame_table_x/y"));
        assert!(matches("*/markdown_table_40x8", "a/markdown_table_40x8"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("a?c", "ac"));
        assert!(matches("*", ""));
        assert!(!matches(
            "editor_frame_table_*",
            "editor_frame_scroll/prose"
        ));
        assert!(matches("*a*b*", "xxaxxbxx"));
    }

    #[test]
    fn flags_unite_within_and_intersect_across() {
        let everything = resolve(&listings(), &Request::default()).unwrap();
        assert!(everything.full);
        assert_eq!(everything.selected().len(), 4);
        assert_eq!(
            ids(&request(&[], &[], &["editor_frame_table_*"])),
            [
                "editor_frame_table_typing/markdown_table_40x8",
                "editor_frame_table_add_row/markdown_table_40x8"
            ]
        );
        assert_eq!(
            ids(&request(
                &["editor_frames"],
                &["scroll_stress_latency/1048576", "editor_frame_scroll/prose"],
                &[]
            )),
            ["editor_frame_scroll/prose"]
        );
        assert_eq!(
            ids(&request(
                &[],
                &["development/frame_budget/scroll_stress_latency/1048576"],
                &["*add_row*"]
            )),
            [
                "editor_frame_table_add_row/markdown_table_40x8",
                "scroll_stress_latency/1048576"
            ]
        );
        let partial = resolve(&listings(), &request(&["frame_budget"], &[], &[])).unwrap();
        assert!(!partial.full);
        assert_eq!(
            partial.items[0].reason, "not among --bench frame_budget",
            "every listed case keeps a reason"
        );
    }

    #[test]
    fn unknown_values_duplicates_and_empty_selections_are_usage_errors() {
        for (bad, says) in [
            (request(&["search_speed"], &[], &[]), "no such suite"),
            (
                request(&[], &["editor_frame_scroll/nope"], &[]),
                "no listed case",
            ),
            (request(&[], &[], &["nothing_*"]), "matches no listed case"),
            (request(&[], &["a", "a"], &[]), "given twice"),
            (
                request(&["frame_budget"], &["editor_frame_scroll/prose"], &[]),
                "names no case",
            ),
        ] {
            let error = resolve(&listings(), &bad).unwrap_err();
            assert!(
                error.downcast_ref::<crate::selection::Usage>().is_some(),
                "{error}"
            );
            assert!(error.to_string().contains(says), "{error}");
        }
    }
}
