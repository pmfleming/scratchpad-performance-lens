//! The store's schema as ordered steps, each recorded with its checksum.
//!
//! History is evidence, so the store is never recreated. A step, once
//! released, never changes; a later step may only add. On open, steps the
//! file lacks are applied in place; a file that recorded a step this lens
//! does not have (a newer lens wrote it) is opened for reading only; a file
//! whose recorded checksum differs from this lens's step is refused until a
//! migration exists.
use anyhow::{bail, Result};

/// One schema step: its version and its SQL.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Step {
    pub(crate) version: i64,
    pub(crate) sql: &'static str,
}

/// This lens's steps, in order.
pub(crate) const STEPS: &[Step] = &[
    Step {
        version: 1,
        sql: include_str!("schema/v1.sql"),
    },
    Step {
        version: 2,
        sql: include_str!("schema/v2.sql"),
    },
    Step {
        version: 3,
        sql: include_str!("schema/v3.sql"),
    },
    Step {
        version: 4,
        sql: include_str!("schema/v4.sql"),
    },
    Step {
        version: 5,
        sql: include_str!("schema/v5.sql"),
    },
    Step {
        version: 6,
        sql: include_str!("schema/v6.sql"),
    },
];

impl Step {
    pub(crate) fn checksum(&self) -> String {
        super::sha256_hex(self.sql.as_bytes())
    }
}

/// A step the store recorded as applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    pub(crate) version: i64,
    pub(crate) checksum: String,
}

/// What opening a store with `applied` steps means for this lens.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Every step matches: read and write.
    Current,
    /// These steps are missing and only add: apply them, then read and write.
    Extend(Vec<Step>),
    /// A newer lens added steps this one does not know: read only.
    Newer { known: i64, recorded: i64 },
}

impl PartialEq for Step {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version && self.sql == other.sql
    }
}
impl Eq for Step {}

/// Decides how to open a store that recorded `applied`, given `steps`.
pub(crate) fn plan(steps: &[Step], applied: &[Applied]) -> Result<Plan> {
    for recorded in applied {
        let Some(step) = steps.iter().find(|step| step.version == recorded.version) else {
            continue;
        };
        if step.checksum() != recorded.checksum {
            bail!(
                "schema step {} of this store differs from this lens's (recorded {}, expected {}); \
                 history is never rewritten, so this needs a migration",
                recorded.version,
                &recorded.checksum[..12.min(recorded.checksum.len())],
                &step.checksum()[..12]
            );
        }
    }
    let known = steps.last().map_or(0, |step| step.version);
    let recorded = applied.iter().map(|step| step.version).max().unwrap_or(0);
    if recorded > known {
        return Ok(Plan::Newer { known, recorded });
    }
    let missing: Vec<Step> = steps
        .iter()
        .filter(|step| !applied.iter().any(|done| done.version == step.version))
        .copied()
        .collect();
    if missing.is_empty() {
        return Ok(Plan::Current);
    }
    if let Some(gap) = missing.iter().find(|step| step.version < recorded) {
        bail!(
            "schema step {} is missing below recorded step {recorded}; this store was not written by splens",
            gap.version
        );
    }
    Ok(Plan::Extend(missing))
}

/// Whether every statement of `sql` only adds to a schema: a new table,
/// index, view or trigger, or a nullable column.
pub(crate) fn additive(sql: &str) -> std::result::Result<(), String> {
    for statement in statements(sql) {
        let upper = statement.to_ascii_uppercase();
        let words: Vec<&str> = upper.split_whitespace().collect();
        let allowed = match words.as_slice() {
            ["CREATE", "TABLE" | "INDEX" | "VIEW" | "TRIGGER", ..]
            | ["CREATE", "UNIQUE", "INDEX", ..]
            | ["DROP", "VIEW", ..] => true,
            ["ALTER", "TABLE", _, "ADD", "COLUMN", ..] => !upper.contains("NOT NULL"),
            _ => false,
        };
        if !allowed {
            return Err(statement.chars().take(80).collect());
        }
    }
    Ok(())
}

/// The statements of `sql` without comments, split at semicolons that end
/// a statement (a trigger body's inner semicolons stay with it).
pub(crate) fn statements(sql: &str) -> Vec<String> {
    let text: String = sql
        .lines()
        .map(|line| line.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let mut statements = Vec::new();
    let mut current = String::new();
    for part in text.split_inclusive(';') {
        current.push_str(part);
        let trimmed = current.trim();
        let in_trigger = trimmed.to_ascii_uppercase().starts_with("CREATE TRIGGER")
            && !trimmed.to_ascii_uppercase().ends_with("END;");
        if !in_trigger {
            if !trimmed.trim_end_matches(';').trim().is_empty() {
                statements.push(trimmed.to_owned());
            }
            current.clear();
        }
    }
    statements
}

#[cfg(test)]
mod tests {
    use super::{additive, plan, statements, Applied, Plan, Step, STEPS};

    const EXTRA: Step = Step {
        version: 2,
        sql:
            "CREATE TABLE note(id TEXT PRIMARY KEY) STRICT; ALTER TABLE note ADD COLUMN text TEXT;",
    };

    fn applied(step: &Step) -> Applied {
        Applied {
            version: step.version,
            checksum: step.checksum(),
        }
    }

    #[test]
    fn every_released_step_only_adds_after_the_first() {
        for step in &STEPS[1..] {
            additive(step.sql).unwrap_or_else(|statement| {
                panic!("step {} is not additive: {statement}", step.version)
            });
        }
        assert!(additive(EXTRA.sql).is_ok());
        assert!(additive("ALTER TABLE run ADD COLUMN x TEXT NOT NULL DEFAULT ''").is_err());
        assert!(additive("DROP TABLE run").is_err());
        assert!(additive("ALTER TABLE run RENAME TO old").is_err());
    }

    #[test]
    fn trigger_bodies_stay_whole() {
        let parts = statements(
            "CREATE TABLE a(x) STRICT; -- note; here\nCREATE TRIGGER t BEFORE DELETE ON a BEGIN SELECT 1; SELECT 2; END;\nCREATE INDEX i ON a(x);",
        );
        assert_eq!(parts.len(), 3, "{parts:?}");
        assert!(parts[1].ends_with("END;"));
        let first = statements(STEPS[0].sql);
        assert!(first.len() > 60, "step 1 has {} statements", first.len());
    }

    #[test]
    fn plans_follow_the_recorded_steps() {
        let steps = [STEPS[0], EXTRA];
        assert_eq!(plan(&steps, &[]).unwrap(), Plan::Extend(steps.to_vec()));
        assert_eq!(
            plan(&steps, &[applied(&STEPS[0])]).unwrap(),
            Plan::Extend(vec![EXTRA])
        );
        assert_eq!(
            plan(&steps, &[applied(&STEPS[0]), applied(&EXTRA)]).unwrap(),
            Plan::Current
        );
        assert_eq!(
            plan(&STEPS[..1], &[applied(&STEPS[0]), applied(&EXTRA)]).unwrap(),
            Plan::Newer {
                known: 1,
                recorded: 2
            }
        );
        let changed = Applied {
            version: 1,
            checksum: "0".repeat(64),
        };
        let refused = plan(&steps, &[changed]).unwrap_err().to_string();
        assert!(refused.contains("needs a migration"), "{refused}");
    }
}
