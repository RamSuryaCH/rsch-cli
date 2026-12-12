//! RSCH core: provider abstraction, tool registry, permission policy, loop guard and agent loop.

pub mod agent;
pub mod anthropic;
pub mod builtin;
pub mod checkpoint;
pub mod compact;
pub mod diff;
pub mod guard;
pub mod instructions;
pub mod provider;
pub mod sandbox;
pub mod skills;
pub mod store;
pub mod tool;
pub mod types;

pub use agent::{run_turn, AgentEvent, ApprovalRequest, Approver, TurnEnv, SYSTEM_PROMPT};
pub use guard::{LoopGuard, Verdict};
pub use provider::{detect_provider, Provider};
pub use tool::{Decision, Mode, Risk, Tool, ToolContext, ToolOutcome, ToolRegistry};
pub use types::*;

/// Shorten `s` to roughly `max` bytes, keeping the head and tail and marking the cut.
pub fn truncate_middle(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut head = max * 2 / 3;
    while head > 0 && !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - (max - max * 2 / 3);
    while tail < s.len() && !s.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n... [{} bytes truncated] ...\n{}",
        &s[..head],
        tail - head,
        &s[tail..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_keeps_short_strings() {
        assert_eq!(truncate_middle("abc", 10), "abc");
    }

    #[test]
    fn truncate_marks_cut_and_respects_utf8() {
        let s = "é".repeat(100);
        let t = truncate_middle(&s, 40);
        assert!(t.contains("truncated"));
        assert!(t.len() < s.len());
    }
}
