//! Unified diffs for approval previews.

use similar::TextDiff;

/// A unified diff of `old` → `new` for `path`, capped at `max_lines` lines.
pub fn unified(path: &str, old: &str, new: &str, max_lines: usize) -> String {
    let d = TextDiff::from_lines(old, new);
    let text = d
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string();
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        return text;
    }
    let mut out = lines[..max_lines].join("\n");
    out.push_str(&format!("\n… {} more diff lines", lines.len() - max_lines));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn shows_changed_lines() {
        let d = super::unified("a.txt", "one\ntwo\n", "one\n2\n", 50);
        assert!(d.contains("--- a/a.txt") && d.contains("-two") && d.contains("+2"));
    }

    #[test]
    fn caps_length() {
        let new: String = (0..100).map(|i| format!("{i}\n")).collect();
        let d = super::unified("x", "", &new, 10);
        assert!(d.contains("more diff lines"));
    }
}
