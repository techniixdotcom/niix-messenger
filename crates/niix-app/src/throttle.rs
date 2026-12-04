//! Wrong passcodes wait longer each time.
//!
//! After four wrong passcodes in a row, each further try has to wait: 30 seconds, then a minute,
//! two, five, fifteen, and an hour from the tenth on. The count and the time of the last wrong
//! try are kept in a small file beside the vault, and checked against two clocks: the wall
//! clock, and the time since the device started, which can't be set. Setting the wall clock back
//! doesn't help: a clock that is behind the last wrong try counts as no time having passed.
//! The right passcode clears it.

use std::io::{Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// The file the count is kept in, in the data directory.
pub const ATTEMPTS_FILE: &str = "attempts";
const MAX_BYTES: u64 = 512;
/// Wrong passcodes allowed before any wait.
pub const FREE_TRIES: u32 = 4;

/// How long to wait after `failures` wrong passcodes in a row, in seconds.
pub fn delay_for(failures: u32) -> u64 {
    match failures.saturating_sub(FREE_TRIES) {
        0 => 0,
        1 => 30,
        2 => 60,
        3 => 120,
        4 => 300,
        5 => 900,
        _ => 3600,
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Attempts {
    failures: u32,
    wall: u64,
    boot_id: String,
    uptime: u64,
}

fn wall_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Seconds since the device started, suspend included, and which start that was.
fn boot_clock() -> Option<(String, u64)> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?.trim().to_owned();
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let seconds = uptime.split(['.', ' ']).next()?.parse().ok()?;
    Some((id, seconds))
}

fn load(dir: &Path) -> Attempts {
    let mut text = String::new();
    let read = std::fs::File::open(dir.join(ATTEMPTS_FILE)).and_then(|f| f.take(MAX_BYTES).read_to_string(&mut text));
    let mut attempts = Attempts::default();
    if read.is_err() {
        return attempts;
    }
    for line in text.lines() {
        match line.split_once('=') {
            Some(("failures", v)) => attempts.failures = v.trim().parse().unwrap_or(0),
            Some(("wall", v)) => attempts.wall = v.trim().parse().unwrap_or(0),
            Some(("boot", v)) => attempts.boot_id = v.trim().to_owned(),
            Some(("uptime", v)) => attempts.uptime = v.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    attempts
}

fn save(dir: &Path, attempts: &Attempts) -> std::io::Result<()> {
    let text = format!(
        "failures={}\nwall={}\nboot={}\nuptime={}\n",
        attempts.failures, attempts.wall, attempts.boot_id, attempts.uptime
    );
    let tmp = dir.join(format!("{ATTEMPTS_FILE}.new"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, dir.join(ATTEMPTS_FILE))
}

fn remaining_at(attempts: &Attempts, wall: u64, boot: Option<&(String, u64)>) -> u64 {
    let delay = delay_for(attempts.failures);
    if delay == 0 {
        return 0;
    }
    // A wall clock behind the last try counts as no time having passed.
    let by_wall = delay.saturating_sub(wall.saturating_sub(attempts.wall));
    let by_boot = match boot {
        Some((id, uptime)) if *id == attempts.boot_id => delay.saturating_sub(uptime.saturating_sub(attempts.uptime)),
        // Started again since: only the wall clock can say.
        _ => 0,
    };
    by_wall.max(by_boot)
}

/// Seconds until the passcode may be tried again; 0 if now.
pub fn remaining(dir: &Path) -> u64 {
    remaining_at(&load(dir), wall_now(), boot_clock().as_ref())
}

/// Counts a wrong passcode.
pub fn failed(dir: &Path) -> std::io::Result<()> {
    let mut attempts = load(dir);
    attempts.failures = attempts.failures.saturating_add(1);
    attempts.wall = wall_now();
    let (boot_id, uptime) = boot_clock().unwrap_or_default();
    attempts.boot_id = boot_id;
    attempts.uptime = uptime;
    save(dir, &attempts)
}

/// Clears the count: the right passcode was given.
pub fn succeeded(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(dir.join(ATTEMPTS_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows_and_winding_a_clock_back_does_not_shorten_it() {
        assert_eq!(delay_for(4), 0);
        assert_eq!(delay_for(5), 30);
        assert_eq!(delay_for(9), 900);
        assert_eq!(delay_for(50), 3600);
        let attempts = Attempts { failures: 6, wall: 1000, boot_id: "a".into(), uptime: 500 };
        let boot = |up: u64| Some(("a".to_owned(), up));
        assert_eq!(remaining_at(&attempts, 1000, boot(500).as_ref()), 60);
        assert_eq!(remaining_at(&attempts, 1030, boot(530).as_ref()), 30);
        assert_eq!(remaining_at(&attempts, 1100, boot(600).as_ref()), 0);
        // The wall clock moved forward, but the device's own clock says not long enough.
        assert_eq!(remaining_at(&attempts, 5000, boot(520).as_ref()), 40);
        // The wall clock set back: counts as no time passed.
        assert_eq!(remaining_at(&attempts, 10, boot(600).as_ref()), 60);
        // After a restart, the wall clock alone.
        assert_eq!(remaining_at(&attempts, 1050, Some(&("b".to_owned(), 5))), 10);
    }

    #[test]
    fn failures_are_counted_on_disk_and_cleared() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(remaining(dir.path()), 0);
        for _ in 0..FREE_TRIES {
            failed(dir.path()).unwrap();
        }
        assert_eq!(remaining(dir.path()), 0);
        failed(dir.path()).unwrap();
        assert!(remaining(dir.path()) > 25);
        succeeded(dir.path()).unwrap();
        assert_eq!(remaining(dir.path()), 0);
    }
}
