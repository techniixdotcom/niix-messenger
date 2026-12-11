use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

const KEPT: usize = 400;

static LINES: Mutex<VecDeque<(i64, String)>> = Mutex::new(VecDeque::new());

pub fn note(line: impl Into<String>) {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    if lines.len() >= KEPT {
        lines.pop_front();
    }
    lines.push_back((at, line.into()));
}

pub fn lines() -> Vec<(i64, String)> {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
}

pub fn clear() {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

// ---- Tests ----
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
