//! Agent Skills (https://agentskills.io/specification): a folder with a `SKILL.md` holding YAML
//! frontmatter (`name`, `description`, ...) and Markdown instructions.
//!
//! Progressive disclosure: only each skill's name and description go into the system prompt.
//! The model loads the full body, and any file inside the skill folder, with the `skill` tool.

use crate::tool::{arg_str, Risk, Tool, ToolContext};
use crate::types::ToolSpec;
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const BUILTIN: [(&str, &str); 4] = [
    (
        "code-review",
        include_str!("../skills/code-review/SKILL.md"),
    ),
    ("debugging", include_str!("../skills/debugging/SKILL.md")),
    (
        "commit-message",
        include_str!("../skills/commit-message/SKILL.md"),
    ),
    ("refactor", include_str!("../skills/refactor/SKILL.md")),
];

#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    /// Folder holding the skill, or None for built-in skills.
    pub dir: Option<PathBuf>,
    pub source: String,
}

/// Parse and validate a SKILL.md. `dir_name` is the folder name the `name` field must match.
pub fn parse(text: &str, dir_name: &str) -> Result<(String, String, String)> {
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
        .ok_or_else(|| anyhow!("SKILL.md must start with '---' frontmatter"))?;
    let end = rest
        .find("\n---")
        .ok_or_else(|| anyhow!("frontmatter is not closed with '---'"))?;
    let (fm, body) = (
        &rest[..end],
        rest[end + 4..].trim_start_matches(['\r', '\n']),
    );
    let (mut name, mut desc) = (None, None);
    let mut lines = fm.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with(' ') || line.starts_with('\t') {
            continue; // nested keys such as metadata.*
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let mut v = v.trim().to_string();
        if matches!(v.as_str(), ">" | "|" | ">-" | "|-") {
            v.clear();
            while let Some(n) = lines.peek() {
                if n.starts_with(' ') || n.starts_with('\t') || n.is_empty() {
                    v.push_str(n.trim());
                    v.push(' ');
                    lines.next();
                } else {
                    break;
                }
            }
            v = v.trim().to_string();
        }
        let v = v.trim_matches(|c| c == '"' || c == '\'').to_string();
        match k.trim() {
            "name" => name = Some(v),
            "description" => desc = Some(v),
            _ => {}
        }
    }
    let name = name
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow!("missing 'name'"))?;
    let desc = desc
        .filter(|d| !d.is_empty())
        .ok_or_else(|| anyhow!("missing 'description'"))?;
    if name.chars().count() > 64
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || !name
            .chars()
            .all(|c| c.is_lowercase() && c.is_alphabetic() || c.is_ascii_digit() || c == '-')
    {
        bail!("invalid name '{name}': use lowercase letters, digits and single hyphens, max 64 characters");
    }
    if name != dir_name {
        bail!("name '{name}' must match its folder name '{dir_name}'");
    }
    if desc.chars().count() > 1024 {
        bail!("description is longer than 1024 characters");
    }
    Ok((name, desc, body.to_string()))
}

/// Built-ins first, then user, then project folders. A later skill with the same name replaces an earlier one.
/// Invalid skills are skipped and reported in the second return value.
pub fn discover(root: &Path) -> (Vec<Skill>, Vec<String>) {
    let mut skills: Vec<Skill> = vec![];
    let mut problems = vec![];
    for (dir_name, text) in BUILTIN {
        if let Ok((name, description, body)) = parse(text, dir_name) {
            skills.push(Skill {
                name,
                description,
                body,
                dir: None,
                source: "built-in".into(),
            });
        }
    }
    let mut roots: Vec<(PathBuf, &str)> = vec![];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.push((home.join(".rsch/skills"), "user"));
    }
    for rel in [".claude/skills", ".agents/skills", ".rsch/skills"] {
        roots.push((root.join(rel), "project"));
    }
    for (base, source) in roots {
        let Ok(rd) = std::fs::read_dir(&base) else {
            continue;
        };
        let mut dirs: Vec<_> = rd
            .flatten()
            .filter(|e| e.path().join("SKILL.md").is_file())
            .collect();
        dirs.sort_by_key(|e| e.file_name());
        for e in dirs {
            let dir_name = e.file_name().to_string_lossy().to_string();
            let path = e.path().join("SKILL.md");
            match std::fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|t| parse(&t, &dir_name))
            {
                Ok((name, description, body)) => {
                    skills.retain(|s| s.name != name);
                    skills.push(Skill {
                        name,
                        description,
                        body,
                        dir: Some(e.path()),
                        source: source.into(),
                    });
                }
                Err(err) => problems.push(format!("{}: {err}", path.display())),
            }
        }
    }
    (skills, problems)
}

/// The prompt section that advertises skills (names and descriptions only).
pub fn prompt_section(skills: &[Skill]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let mut s = String::from(
        "# Skills\nSkills are reusable instructions. When a task matches a skill's description, call the `skill` tool with its name to load the full instructions, then follow them.\n",
    );
    for k in skills {
        s.push_str(&format!("- {}: {}\n", k.name, k.description));
    }
    Some(s)
}

pub struct SkillTool {
    pub skills: Vec<Skill>,
}

#[async_trait]
impl Tool for SkillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill".into(),
            description: "Load a skill's full instructions by name. Pass `file` (a relative path inside the skill folder, such as references/REFERENCE.md) to read one of its files.".into(),
            parameters: json!({"type":"object","properties":{"name":{"type":"string"},"file":{"type":"string"}},"required":["name"]}),
            plugin: Some("skills".into()),
            risk: Risk::Read,
        }
    }

    async fn run(&self, _ctx: &ToolContext, args: Value) -> Result<String> {
        let name = arg_str(&args, "name")?;
        let skill = self.skills.iter().find(|s| s.name == name).ok_or_else(|| {
            anyhow!(
                "no skill named '{name}'. Available: {}",
                self.skills
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        if let Some(file) = args.get("file").and_then(Value::as_str) {
            let dir = skill
                .dir
                .as_ref()
                .ok_or_else(|| anyhow!("built-in skill '{name}' has no extra files"))?;
            let dir = dir.canonicalize()?;
            let p = dir
                .join(file)
                .canonicalize()
                .map_err(|_| anyhow!("no such file in skill: {file}"))?;
            if !p.starts_with(&dir) {
                bail!("file is outside the skill folder");
            }
            let text = std::fs::read_to_string(&p)?;
            return Ok(text);
        }
        let mut out = skill.body.clone();
        if let Some(dir) = &skill.dir {
            let files: Vec<String> = ignore::WalkBuilder::new(dir)
                .build()
                .flatten()
                .filter(|e| {
                    e.file_type().is_some_and(|t| t.is_file()) && e.file_name() != "SKILL.md"
                })
                .map(|e| {
                    e.path()
                        .strip_prefix(dir)
                        .unwrap_or(e.path())
                        .to_string_lossy()
                        .to_string()
                })
                .take(50)
                .collect();
            if !files.is_empty() {
                out.push_str(&format!(
                    "\n\n[Files in this skill, load with the `file` argument: {}]",
                    files.join(", ")
                ));
                out.push_str(&format!("\n[Skill folder: {}]", dir.display()));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_valid() {
        let (s, problems) = discover(Path::new("/nonexistent"));
        assert!(problems.is_empty());
        for n in ["code-review", "debugging", "commit-message", "refactor"] {
            assert!(s.iter().any(|k| k.name == n && !k.body.is_empty()), "{n}");
        }
    }

    #[test]
    fn validates_spec_rules() {
        let ok = "---\nname: my-skill\ndescription: Does a thing. Use when asked.\nmetadata:\n  a: b\n---\nBody";
        assert_eq!(parse(ok, "my-skill").unwrap().2, "Body");
        for bad in [
            "name: My-Skill",
            "name: -x",
            "name: x-",
            "name: a--b",
            "name: other",
        ] {
            let t = format!("---\n{bad}\ndescription: d\n---\nB");
            assert!(parse(&t, "my-skill").is_err(), "{bad}");
        }
        assert!(parse("no frontmatter", "x").is_err());
        assert!(
            parse("---\nname: x\n---\nB", "x").is_err(),
            "description required"
        );
    }

    #[test]
    fn folded_description_and_project_override() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(".rsch/skills/debugging");
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\nname: debugging\ndescription: >\n  Project specific\n  debugging.\n---\nUse our logs.").unwrap();
        std::fs::write(dir.join("references/logs.md"), "log paths").unwrap();
        let bad = d.path().join(".rsch/skills/broken");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("SKILL.md"), "nope").unwrap();
        let (skills, problems) = discover(d.path());
        let s = skills.iter().find(|s| s.name == "debugging").unwrap();
        assert_eq!(s.source, "project");
        assert_eq!(s.description, "Project specific debugging.");
        assert_eq!(problems.len(), 1);
        assert_eq!(skills.iter().filter(|s| s.name == "debugging").count(), 1);
    }

    #[tokio::test]
    async fn tool_loads_body_and_confines_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(".rsch/skills/demo");
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: demo\ndescription: Demo skill.\n---\nSteps here.",
        )
        .unwrap();
        std::fs::write(dir.join("references/a.md"), "ref A").unwrap();
        std::fs::write(d.path().join("secret.txt"), "secret").unwrap();
        let (skills, _) = discover(d.path());
        let t = SkillTool { skills };
        let ctx = ToolContext::new(d.path()).unwrap();
        let body = t.run(&ctx, json!({"name":"demo"})).await.unwrap();
        assert!(body.starts_with("Steps here.") && body.contains("references/a.md"));
        assert_eq!(
            t.run(&ctx, json!({"name":"demo","file":"references/a.md"}))
                .await
                .unwrap(),
            "ref A"
        );
        assert!(t
            .run(&ctx, json!({"name":"demo","file":"../../../secret.txt"}))
            .await
            .is_err());
        assert!(t
            .run(&ctx, json!({"name":"nope"}))
            .await
            .unwrap_err()
            .to_string()
            .contains("Available"));
    }
}
