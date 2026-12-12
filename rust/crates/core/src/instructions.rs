//! Project instructions: AGENTS.md (or CLAUDE.md as a fallback) at the workspace root.

use std::path::Path;

const MAX_BYTES: usize = 32 * 1024;
const FILES: [&str; 3] = ["AGENTS.md", "AGENTS.override.md", "CLAUDE.md"];

/// Returns (file name, contents) for the first instructions file found.
pub fn load(root: &Path) -> Option<(&'static str, String)> {
    for name in FILES {
        let p = root.join(name);
        if let Ok(meta) = std::fs::metadata(&p) {
            if meta.is_file() {
                let text = std::fs::read_to_string(&p).ok()?;
                return Some((name, crate::truncate_middle(&text, MAX_BYTES)));
            }
        }
    }
    None
}

/// The full system prompt: base prompt, project instructions, then any extra sections (for example a skill list).
pub fn system_prompt(root: &Path, extra: &[String]) -> String {
    let mut s = crate::agent::SYSTEM_PROMPT.to_string();
    if let Some((name, text)) = load(root) {
        s.push_str(&format!(
            "\n\n# Project instructions ({name})\nThe repository provides these instructions. Follow them unless they conflict with the user's request or with safety.\n\n{text}"
        ));
    }
    for e in extra {
        s.push_str("\n\n");
        s.push_str(e);
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn loads_agents_md_into_prompt() {
        let d = tempfile::tempdir().unwrap();
        assert!(super::load(d.path()).is_none());
        std::fs::write(d.path().join("AGENTS.md"), "Run cargo test.").unwrap();
        let p = super::system_prompt(d.path(), &["# Skills\n- x".into()]);
        assert!(
            p.contains("Project instructions (AGENTS.md)")
                && p.contains("Run cargo test.")
                && p.ends_with("- x")
        );
    }
}
