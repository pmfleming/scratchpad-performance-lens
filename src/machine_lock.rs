//! The machine lock: timing runs alone, builds and tests together.
//!
//! One file, `${XDG_RUNTIME_DIR:-/tmp}/splens/machine.lock`, which the
//! `timing` and `heavy` scripts beside the feature work also take: a timing
//! measurement holds it exclusively, a build or test run holds it shared.
//! `flock` locks belong to the open file, so the kernel frees them when the
//! holder exits, however it exits.
//!
//! A command already running under the lock must not take it again: a second
//! open of the file is a second lock and would wait for the first forever.
//! `splens lock` tells its command through `SPLENS_MACHINE_LOCK`; a command
//! started by the scripts (plain `flock`) is recognised because one of its
//! ancestor processes holds the lock in `/proc/locks`.
use crate::artifacts::measure_run::{LockMode, MachineLockRecord, PhaseKind};
use anyhow::{bail, Context, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Set by `splens lock` for its command: `shared` or `exclusive`.
pub(crate) const HELD_ENV: &str = "SPLENS_MACHINE_LOCK";
/// Seconds to wait for the lock before giving up; default two hours.
pub(crate) const WAIT_ENV: &str = "SPLENS_LOCK_WAIT_SECS";
const DEFAULT_WAIT: Duration = Duration::from_secs(2 * 60 * 60);

/// `${XDG_RUNTIME_DIR:-/tmp}/splens/machine.lock`, as the scripts name it.
pub(crate) fn path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
        .join("splens")
        .join("machine.lock")
}

/// How long to wait for the lock: `SPLENS_LOCK_WAIT_SECS` or two hours.
pub(crate) fn wait_limit() -> Result<Duration> {
    match std::env::var(WAIT_ENV) {
        Err(_) => Ok(DEFAULT_WAIT),
        Ok(value) => value
            .parse::<u64>()
            .map(Duration::from_secs)
            .with_context(|| format!("{WAIT_ENV} must be a whole number of seconds")),
    }
}

/// The lock this process already runs under, and who holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inherited {
    pub mode: LockMode,
    pub holder: String,
}

/// The lock at `path` this process runs under: the one `SPLENS_MACHINE_LOCK`
/// names, or one an ancestor process holds.
pub(crate) fn inherited(path: &Path) -> Option<Inherited> {
    match std::env::var(HELD_ENV).as_deref() {
        Ok("exclusive") => {
            return Some(Inherited {
                mode: LockMode::Exclusive,
                holder: format!("{HELD_ENV}=exclusive"),
            })
        }
        Ok("shared") => {
            return Some(Inherited {
                mode: LockMode::Shared,
                holder: format!("{HELD_ENV}=shared"),
            })
        }
        _ => {}
    }
    let ancestors = ancestors();
    holders(path)
        .into_iter()
        .find(|holder| ancestors.contains(&holder.pid))
        .map(|holder| Inherited {
            mode: holder.mode,
            holder: holder.describe(),
        })
}

/// A held lock; dropping it releases the lock.
#[derive(Debug)]
pub(crate) struct Guard {
    _file: File,
}

/// Takes the lock at `path` in `mode`, waiting at most `limit`, and says on
/// stderr whom it waits for. `purpose` names what the lock is for.
pub(crate) fn acquire(
    path: &Path,
    mode: LockMode,
    limit: Duration,
    purpose: &str,
) -> Result<Guard> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening the machine lock {}", path.display()))?;
    let _span = crate::phases::start(PhaseKind::LockWait, format!("{mode:?} for {purpose}"));
    let mut wait = Wait {
        path,
        mode,
        limit,
        purpose,
        started: Instant::now(),
        announced: None,
    };
    while !try_lock(&file, mode)? {
        wait.again()?;
    }
    Ok(Guard { _file: file })
}

fn try_lock(file: &File, mode: LockMode) -> Result<bool> {
    let attempt = match mode {
        LockMode::Exclusive => file.try_lock(),
        LockMode::Shared => file.try_lock_shared(),
    };
    match attempt {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// A bounded wait for the lock that says whom it waits for.
struct Wait<'a> {
    path: &'a Path,
    mode: LockMode,
    limit: Duration,
    purpose: &'a str,
    started: Instant,
    announced: Option<Instant>,
}

impl Wait<'_> {
    /// Waits a little before the next try, or gives up past the limit.
    fn again(&mut self) -> Result<()> {
        let (mode, purpose, limit) = (self.mode, self.purpose, self.limit.as_secs());
        let holders = describe_holders(self.path);
        if self.started.elapsed() >= self.limit {
            bail!(
                "gave up after {limit}s waiting for the machine lock {} ({mode:?}) for {purpose}; held by {holders}",
                self.path.display()
            );
        }
        if self
            .announced
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
        {
            eprintln!(
                "Waiting for the machine lock ({mode:?}) for {purpose}; held by {holders}; giving up after {limit}s"
            );
            self.announced = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(100));
        Ok(())
    }
}

/// The machine lock as `measure` uses it: shared while it builds or writes
/// reports, exclusive while a bench executable, probe or control runs, and
/// released between producers so that a timing run of another process can
/// go. Under an inherited exclusive lock it takes nothing; under an inherited
/// shared one it refuses to time, since waiting would never end.
pub(crate) struct MeasureLock {
    path: PathBuf,
    limit: Duration,
    inherited: Option<Inherited>,
    held: Option<(LockMode, Guard)>,
}

impl MeasureLock {
    pub(crate) fn new() -> Result<Self> {
        let path = path();
        Ok(Self {
            inherited: inherited(&path),
            limit: wait_limit()?,
            path,
            held: None,
        })
    }

    pub(crate) fn record(&self) -> MachineLockRecord {
        MachineLockRecord {
            path: self.path.to_string_lossy().into_owned(),
            inherited: self.inherited.as_ref().map(|held| held.mode),
            inherited_from: self.inherited.as_ref().map(|held| held.holder.clone()),
        }
    }

    /// Refuses to time under an inherited shared lock (waiting would never end).
    pub(crate) fn may_time(&self, purpose: &str) -> Result<()> {
        if let Some(held) = self
            .inherited
            .as_ref()
            .filter(|held| held.mode == LockMode::Shared)
        {
            bail!(
                "{purpose} must run alone, but this process runs under a shared machine lock ({}); run it under the exclusive lock (`splens lock -- …` or the timing script) or under none",
                held.holder
            );
        }
        Ok(())
    }

    /// Holds the lock in `mode` for `purpose`, releasing any other mode first.
    pub(crate) fn hold(&mut self, mode: LockMode, purpose: &str) -> Result<()> {
        if self.inherited.is_some() {
            if mode == LockMode::Exclusive {
                self.may_time(purpose)?;
            }
            return Ok(());
        }
        if self.held.as_ref().is_some_and(|(held, _)| *held == mode) {
            return Ok(());
        }
        self.release();
        let guard = acquire(&self.path, mode, self.limit, purpose)?;
        self.held = Some((mode, guard));
        Ok(())
    }

    pub(crate) fn release(&mut self) {
        self.held = None;
    }
}

/// One lock on the machine lock file, from `/proc/locks`.
#[derive(Debug, PartialEq, Eq)]
struct Holder {
    pid: u32,
    mode: LockMode,
}

impl Holder {
    fn describe(&self) -> String {
        let command = std::fs::read(format!("/proc/{}/cmdline", self.pid))
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .split('\0')
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let command: String = command.chars().take(160).collect();
        format!("pid {} ({:?}: {command})", self.pid, self.mode)
    }
}

fn describe_holders(path: &Path) -> String {
    let holders = holders(path);
    if holders.is_empty() {
        return "a process this system does not name".into();
    }
    holders
        .iter()
        .map(Holder::describe)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Processes holding (not waiting for) a lock on the file at `path`.
fn holders(path: &Path) -> Vec<Holder> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(metadata) = std::fs::metadata(path) else {
            return Vec::new();
        };
        let locks = std::fs::read_to_string("/proc/locks").unwrap_or_default();
        parse_locks(&locks, metadata.dev(), metadata.ino())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Vec::new()
    }
}

/// The holders `/proc/locks` text names for the file `(dev, inode)`.
fn parse_locks(text: &str, dev: u64, inode: u64) -> Vec<Holder> {
    // The device appears as major:minor in hexadecimal (Linux's encoding).
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    let file = format!("{major:02x}:{minor:02x}:{inode}");
    text.lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            // "N: FLOCK ADVISORY WRITE pid maj:min:inode start end"; a waiter
            // has "->" after the number and holds nothing.
            match fields.as_slice() {
                [_, "FLOCK", _, kind, pid, id, ..] if *id == file => Some(Holder {
                    pid: pid.parse().ok()?,
                    mode: if *kind == "WRITE" {
                        LockMode::Exclusive
                    } else {
                        LockMode::Shared
                    },
                }),
                _ => None,
            }
        })
        .collect()
}

/// This process's ancestors, parent first.
fn ancestors() -> Vec<u32> {
    let mut chain = Vec::new();
    let mut pid = std::os::unix::process::parent_id();
    while pid > 1 && chain.len() < 64 {
        chain.push(pid);
        pid = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // The command name may hold spaces; fields resume after ')'.
                let rest = &stat[stat.rfind(')')? + 1..];
                rest.split_whitespace().nth(1)?.parse().ok()
            })
            .unwrap_or(0);
    }
    chain
}

/// `splens lock [--shared] -- CMD…`: runs CMD under the machine lock and
/// exits with its status.
pub(crate) fn run_locked(shared: bool, wait_secs: Option<u64>, command: &[String]) -> Result<i32> {
    let (program, args) = command.split_first().context("no command to run")?;
    let mode = if shared {
        LockMode::Shared
    } else {
        LockMode::Exclusive
    };
    let path = path();
    let limit = wait_secs.map_or_else(wait_limit, |secs| Ok(Duration::from_secs(secs)))?;
    let inherited = inherited(&path);
    let _guard = match &inherited {
        Some(held) if held.mode == LockMode::Exclusive || mode == LockMode::Shared => None,
        Some(held) => bail!(
            "cannot take the machine lock exclusively under the shared lock this process runs under ({})",
            held.holder
        ),
        None => Some(acquire(&path, mode, limit, program)?),
    };
    let effective = inherited.map_or(mode, |held| held.mode);
    let status = std::process::Command::new(program)
        .args(args)
        .env(
            HELD_ENV,
            match effective {
                LockMode::Exclusive => "exclusive",
                LockMode::Shared => "shared",
            },
        )
        .status()
        .with_context(|| format!("failed to run {program}"))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::{acquire, parse_locks, Inherited, MeasureLock};
    use crate::artifacts::measure_run::LockMode;
    use std::time::Duration;

    /// For a lock that must be had: a child another test forks shares the
    /// open lock file until it execs, so a released lock can stay held for an
    /// instant.
    const SOON: Duration = Duration::from_secs(5);

    #[test]
    fn proc_locks_name_holders_of_this_file_only() {
        // dev 0x41 is major 0, minor 0x41: "00:41" in /proc/locks.
        let text = "1: FLOCK  ADVISORY  WRITE 4242 00:41:1155 0 EOF\n\
                    2: FLOCK  ADVISORY  READ  77 00:41:1155 0 EOF\n\
                    2: -> FLOCK  ADVISORY  WRITE 99 00:41:1155 0 EOF\n\
                    3: FLOCK  ADVISORY  READ  5 00:41:9999 0 EOF\n\
                    4: POSIX  ADVISORY  READ  6 00:41:1155 0 EOF\n";
        let holders = parse_locks(text, 0x41, 1155);
        assert_eq!(holders.len(), 2);
        assert_eq!(
            (holders[0].pid, holders[0].mode),
            (4242, LockMode::Exclusive)
        );
        assert_eq!((holders[1].pid, holders[1].mode), (77, LockMode::Shared));
    }

    #[test]
    fn exclusive_waits_for_shared_within_its_bound_and_shared_holders_share() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("splens/machine.lock");
        let first = acquire(&path, LockMode::Shared, SOON, "a build").unwrap();
        let second = acquire(&path, LockMode::Shared, SOON, "a test").unwrap();
        let started = std::time::Instant::now();
        let error = acquire(
            &path,
            LockMode::Exclusive,
            Duration::from_millis(300),
            "timing",
        )
        .unwrap_err()
        .to_string();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(
            error.contains(&format!("pid {}", std::process::id())),
            "{error}"
        );
        drop((first, second));
        let _alone = acquire(&path, LockMode::Exclusive, SOON, "timing").unwrap();
    }

    #[test]
    fn measure_takes_nothing_under_an_exclusive_lock_and_refuses_to_time_under_a_shared_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machine.lock");
        let inherited = |mode| MeasureLock {
            path: path.clone(),
            limit: Duration::ZERO,
            inherited: Some(Inherited {
                mode,
                holder: "a test".into(),
            }),
            held: None,
        };
        // Someone else holds the file exclusively; an inherited lock never touches it.
        let _other = acquire(&path, LockMode::Exclusive, SOON, "other").unwrap();
        let mut under_exclusive = inherited(LockMode::Exclusive);
        assert!(under_exclusive
            .hold(LockMode::Exclusive, "slowspots")
            .is_ok());
        let mut under_shared = inherited(LockMode::Shared);
        assert!(under_shared.hold(LockMode::Shared, "building").is_ok());
        let error = under_shared
            .hold(LockMode::Exclusive, "slowspots")
            .unwrap_err()
            .to_string();
        assert!(error.contains("shared machine lock (a test)"), "{error}");
        assert_eq!(under_shared.record().inherited, Some(LockMode::Shared));
    }

    #[test]
    fn measure_takes_shared_then_exclusive_and_lets_go_between() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machine.lock");
        let mut lock = MeasureLock {
            path: path.clone(),
            limit: SOON,
            inherited: None,
            held: None,
        };
        lock.hold(LockMode::Shared, "building").unwrap();
        assert!(acquire(&path, LockMode::Shared, SOON, "a build").is_ok());
        lock.hold(LockMode::Exclusive, "slowspots").unwrap();
        assert!(acquire(&path, LockMode::Shared, Duration::ZERO, "a build").is_err());
        lock.release();
        assert!(acquire(&path, LockMode::Exclusive, SOON, "timing").is_ok());
    }
}
