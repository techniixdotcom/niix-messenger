//! Diagnostics: what NiiX has been doing lately, in memory only.
//!
//! A few hundred short lines (Tor starting, deliveries put off, relays reached, calls ended),
//! never written anywhere, and erased when the app locks. They name no contact and quote no
//! message: what was done, not with whom.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// How many lines are kept.
const KEPT: usize = 400;

static LINES: Mutex<VecDeque<(i64, String)>> = Mutex::new(VecDeque::new());

/// Notes one thing that happened.
pub fn note(line: impl Into<String>) {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    if lines.len() >= KEPT {
        lines.pop_front();
    }
    lines.push_back((at, line.into()));
}

/// Everything kept, oldest first: when (milliseconds since 1970), and what.
pub fn lines() -> Vec<(i64, String)> {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
}

/// Forgets everything.
pub fn clear() {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newest_lines_are_kept() {
        clear();
        for i in 0..(KEPT + 10) {
            note(format!("line {i}"));
        }
        let kept = lines();
        assert_eq!(kept.len(), KEPT);
        assert_eq!(kept.first().unwrap().1, "line 10");
        clear();
        assert!(lines().is_empty());
    }
}
