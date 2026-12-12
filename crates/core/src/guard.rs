//! Loop guard: detects stuck agents (repeats, A-B-A-B rotation, failure streaks).
//! The first trip yields a corrective hint for the model; a second trip stops the turn.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    Hint(String),
    Stop(String),
}

#[derive(Debug, Clone, Copy)]
struct Batch {
    sig: u64,
    result: u64,
    all_failed: bool,
}

#[derive(Default)]
pub struct LoopGuard {
    window: Vec<Batch>,
    hinted: bool,
}

fn h<T: Hash + ?Sized>(t: &T) -> u64 {
    let mut s = DefaultHasher::new();
    t.hash(&mut s);
    s.finish()
}

impl LoopGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one batch of tool calls: the calls (name + canonical args), their outputs, and per-call success.
    pub fn record(&mut self, calls: &[String], results: &[String], oks: &[bool]) -> Verdict {
        self.window.push(Batch {
            sig: h(calls),
            result: h(results),
            all_failed: !oks.is_empty() && oks.iter().all(|o| !o),
        });
        let w = &self.window;
        let n = w.len();
        let reason = if n >= 3
            && w[n - 3..]
                .iter()
                .all(|b| b.sig == w[n - 1].sig && b.result == w[n - 1].result)
        {
            Some("you ran the same tool calls three times and got the same result")
        } else if n >= 4
            && w[n - 1].sig == w[n - 3].sig
            && w[n - 2].sig == w[n - 4].sig
            && w[n - 1].sig != w[n - 2].sig
            && w[n - 1].result == w[n - 3].result
            && w[n - 2].result == w[n - 4].result
        {
            Some("you are alternating between two tool calls without making progress")
        } else if n >= 3 && w[n - 3..].iter().all(|b| b.all_failed) {
            Some("your last three tool batches all failed")
        } else {
            None
        };
        match reason {
            None => Verdict::Ok,
            Some(r) if !self.hinted => {
                self.hinted = true;
                self.window.clear();
                Verdict::Hint(format!(
                    "Loop detected: {r}. Stop repeating. Re-read the error output, change your approach, or explain to the user what is blocking you."
                ))
            }
            Some(r) => Verdict::Stop(format!("Stopped: {r}, even after a warning.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(g: &mut LoopGuard, call: &str, res: &str, ok: bool) -> Verdict {
        g.record(&[call.into()], &[res.into()], &[ok])
    }

    #[test]
    fn identical_repeat_hints_then_stops() {
        let mut g = LoopGuard::new();
        assert_eq!(rec(&mut g, "a", "r", true), Verdict::Ok);
        assert_eq!(rec(&mut g, "a", "r", true), Verdict::Ok);
        assert!(matches!(rec(&mut g, "a", "r", true), Verdict::Hint(_)));
        assert_eq!(rec(&mut g, "a", "r", true), Verdict::Ok);
        assert_eq!(rec(&mut g, "a", "r", true), Verdict::Ok);
        assert!(matches!(rec(&mut g, "a", "r", true), Verdict::Stop(_)));
    }

    #[test]
    fn same_call_with_changing_result_is_allowed() {
        let mut g = LoopGuard::new();
        for i in 0..10 {
            assert_eq!(rec(&mut g, "poll", &i.to_string(), true), Verdict::Ok);
        }
    }

    #[test]
    fn abab_rotation_detected() {
        let mut g = LoopGuard::new();
        rec(&mut g, "a", "1", true);
        rec(&mut g, "b", "2", true);
        rec(&mut g, "a", "1", true);
        assert!(
            matches!(rec(&mut g, "b", "2", true), Verdict::Hint(m) if m.contains("alternating"))
        );
    }

    #[test]
    fn failure_streak_detected_even_with_different_calls() {
        let mut g = LoopGuard::new();
        rec(&mut g, "a", "e1", false);
        rec(&mut g, "b", "e2", false);
        assert!(matches!(rec(&mut g, "c", "e3", false), Verdict::Hint(m) if m.contains("failed")));
    }

    #[test]
    fn progress_is_not_flagged() {
        let mut g = LoopGuard::new();
        for (i, c) in ["a", "b", "c", "d", "a", "b"].iter().enumerate() {
            assert_eq!(rec(&mut g, c, &i.to_string(), true), Verdict::Ok);
        }
    }
}
