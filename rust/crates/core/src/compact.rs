//! Keep long turns inside the model's context window by shrinking old tool output.
//! Deterministic: no model call. Recent messages are never touched.

use crate::types::{Message, Role};

const KEEP_RECENT: usize = 8;
const SHRUNK_LEN: usize = 1500;

pub fn size(history: &[Message]) -> usize {
    history
        .iter()
        .map(|m| {
            m.content.len()
                + m.tool_calls
                    .iter()
                    .map(|c| c.arguments.to_string().len())
                    .sum::<usize>()
        })
        .sum()
}

/// Shrink tool results older than the last few messages, oldest first, until the history is
/// under `budget` bytes. Returns how many messages were shrunk.
pub fn compact(history: &mut [Message], budget: usize) -> usize {
    let mut total = size(history);
    if total <= budget {
        return 0;
    }
    let cutoff = history.len().saturating_sub(KEEP_RECENT);
    let mut n = 0;
    for m in history[..cutoff].iter_mut() {
        if total <= budget {
            break;
        }
        if m.role == Role::Tool && m.content.len() > SHRUNK_LEN + 100 {
            let before = m.content.len();
            m.content = crate::truncate_middle(&m.content, SHRUNK_LEN);
            m.content.push_str(
                "\n[older tool output shortened to save context; re-run the tool if you need it]",
            );
            total = total - before + m.content.len();
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinks_old_tool_output_only() {
        let mut h = vec![Message::system("s")];
        for i in 0..12 {
            h.push(Message::tool(format!("c{i}"), "x".repeat(10_000)));
        }
        let n = compact(&mut h, 60_000);
        assert!(n > 0);
        assert!(size(&h) <= 60_000 + 8 * 10_000);
        assert!(
            h.last().unwrap().content.len() == 10_000,
            "recent output is untouched"
        );
        assert_eq!(compact(&mut h.clone(), usize::MAX), 0);
    }
}
