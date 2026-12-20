//! Who runs on this machine: the identity a run records so a later process
//! can tell whether it is still alive, and the runs that are not.
use super::Store;
use anyhow::Result;
use std::path::Path;
use turso::Value;

/// This process as a run records it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Host {
    pub(crate) name: Option<String>,
    pub(crate) pid: i64,
    /// `/proc/sys/kernel/random/boot_id`: a new one after every restart.
    pub(crate) boot_id: Option<String>,
    /// The process's start time in clock ticks after boot, so a reused
    /// process id is not taken for the run's process.
    pub(crate) process_start: Option<i64>,
}

impl Host {
    pub(crate) fn current() -> Self {
        let pid = i64::from(std::process::id());
        Self {
            name: host_name(),
            pid,
            boot_id: boot_id(),
            process_start: process_start(pid),
        }
    }
}

fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn host_name() -> Option<String> {
    read_trimmed("/proc/sys/kernel/hostname").or_else(|| std::env::var("HOSTNAME").ok())
}

fn boot_id() -> Option<String> {
    read_trimmed("/proc/sys/kernel/random/boot_id")
}

/// Field 22 of `/proc/<pid>/stat`, counted after the command name, which
/// may itself contain spaces and parentheses.
fn process_start(pid: i64) -> Option<i64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(19)?.parse().ok()
}

/// Whether a run recorded as `recorded` on this host has ended, and why;
/// `None` while it may still be running or when it cannot be told.
fn ended(recorded: &Host, now: &Host) -> Option<&'static str> {
    if let (Some(then), Some(current)) = (&recorded.boot_id, &now.boot_id) {
        if then != current {
            return Some("the machine restarted since the run started");
        }
    }
    if !Path::new("/proc/self").exists() {
        return None;
    }
    match (process_start(recorded.pid), recorded.process_start) {
        (None, _) => Some("its process no longer exists"),
        (Some(started), Some(expected)) if started != expected => {
            Some("its process no longer exists (the process id was reused)")
        }
        _ => None,
    }
}

/// Marks this host's `running` runs whose process is gone, or which started
/// before the last restart, as `abandoned`, sealing what they wrote. A run
/// whose state cannot be told stays `running`.
pub(super) fn mark_abandoned(store: &Store) -> Result<Vec<String>> {
    let now = Host::current();
    let candidates = store.rows(
        "SELECT run_id, pid, boot_id, process_start FROM run WHERE status = 'running' AND host IS ?1",
        vec![super::text(now.name.clone())],
    )?;
    let mut abandoned = Vec::new();
    for row in candidates {
        let [Value::Text(run_id), pid, boot, start] = row.as_slice() else {
            continue;
        };
        let recorded = Host {
            name: now.name.clone(),
            pid: pid.as_integer().copied().unwrap_or(-1),
            boot_id: boot.as_text().cloned(),
            process_start: start.as_integer().copied(),
        };
        let Some(reason) = ended(&recorded, &now) else {
            continue;
        };
        store.transaction(|store| {
            let seal = super::seal::compute(store, run_id)?;
            store.execute(
                "UPDATE run SET status = 'abandoned', error = ?2, seal = ?3 WHERE run_id = ?1 AND status = 'running'",
                vec![
                    Value::Text(run_id.clone()),
                    Value::Text(format!("abandoned: {reason}")),
                    Value::Text(seal),
                ],
            )
        })?;
        abandoned.push(run_id.clone());
    }
    Ok(abandoned)
}

/// Processes that have the store or its WAL files open, as `pid command`,
/// for messages about a busy store. Best effort: permissions can hide some.
pub(super) fn holders(path: &Path) -> Vec<String> {
    let Ok(target) = std::fs::canonicalize(path) else {
        return Vec::new();
    };
    let names: Vec<String> = ["", "-wal", "-shm", "-tshm"]
        .iter()
        .map(|suffix| format!("{}{suffix}", target.display()))
        .collect();
    let own = std::process::id().to_string();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = entry.file_name().to_string_lossy().into_owned();
        if pid == own || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let opened = std::fs::read_dir(entry.path().join("fd"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .any(|link| names.iter().any(|name| link.as_os_str() == name.as_str()));
        if opened {
            let command = std::fs::read(entry.path().join("cmdline"))
                .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
                .unwrap_or_default();
            found.push(format!("pid {pid} {}", command.trim()));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{ended, Host};

    #[test]
    fn a_run_has_ended_when_its_process_or_boot_is_gone() {
        let now = Host::current();
        assert!(now.process_start.is_some() && now.boot_id.is_some());
        assert_eq!(ended(&now, &now), None, "this process is alive");
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let gone = Host {
            pid: i64::from(child.id()),
            ..now.clone()
        };
        child.wait().unwrap();
        assert_eq!(ended(&gone, &now), Some("its process no longer exists"));
        let reused = Host {
            process_start: now.process_start.map(|start| start + 1),
            ..now.clone()
        };
        assert!(ended(&reused, &now).unwrap().contains("reused"));
        let rebooted = Host {
            boot_id: Some("another-boot".into()),
            ..now.clone()
        };
        assert!(ended(&rebooted, &now).unwrap().contains("restarted"));
        let unknown = Host {
            boot_id: None,
            process_start: None,
            ..now.clone()
        };
        assert_eq!(ended(&unknown, &now), None, "alive, start unknown");
    }
}
