use std::io::Read;
use std::path::Path;

const ATTEMPTS_FILE: &str = "attempts";
const MAX_BYTES: u64 = 512;
const FREE_TRIES: u32 = 4;

fn delay_for(failures: u32) -> u64 {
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
    crate::write_private(&dir.join(ATTEMPTS_FILE), text.as_bytes())
}

fn remaining_at(attempts: &Attempts, wall: u64, boot: Option<&(String, u64)>) -> u64 {
    let delay = delay_for(attempts.failures);
    if delay == 0 {
        return 0;
    }
    let by_wall = delay.saturating_sub(wall.saturating_sub(attempts.wall));
    let by_boot = match boot {
        Some((id, uptime)) if *id == attempts.boot_id => delay.saturating_sub(uptime.saturating_sub(attempts.uptime)),
        _ => 0,
    };
    by_wall.max(by_boot)
}

pub fn remaining(dir: &Path) -> u64 {
    remaining_at(&load(dir), crate::now_secs(), boot_clock().as_ref())
}

pub fn failed(dir: &Path) -> std::io::Result<()> {
    let mut attempts = load(dir);
    attempts.failures = attempts.failures.saturating_add(1);
    attempts.wall = crate::now_secs();
    let (boot_id, uptime) = boot_clock().unwrap_or_default();
    attempts.boot_id = boot_id;
    attempts.uptime = uptime;
    save(dir, &attempts)
}

pub fn succeeded(dir: &Path) -> std::io::Result<()> {
    crate::remove_file(&dir.join(ATTEMPTS_FILE))
}

// ---- Tests ----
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
        assert_eq!(remaining_at(&attempts, 5000, boot(520).as_ref()), 40);
        assert_eq!(remaining_at(&attempts, 10, boot(600).as_ref()), 60);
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
