//! Built-in coding tools: read, list, search, write, edit, shell.

use crate::sandbox;
use crate::tool::{arg_str, Risk, Tool, ToolContext, ToolRegistry};
use crate::types::ToolSpec;
use anyhow::{bail, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::time::Duration;

pub fn register_builtin(reg: &mut ToolRegistry) {
    reg.register(ReadFile);
    reg.register(ListDir);
    reg.register(Grep);
    reg.register(WriteFile);
    reg.register(EditFile);
    reg.register(Bash);
}

fn spec(name: &str, description: &str, parameters: Value, risk: Risk) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        parameters,
        plugin: None,
        risk,
    }
}

struct ReadFile;
#[async_trait]
impl Tool for ReadFile {
    fn spec(&self) -> ToolSpec {
        spec(
            "read_file",
            "Read a text file. Returns numbered lines. Use offset/limit (1-based line numbers) for large files.",
            json!({"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer"},"limit":{"type":"integer"}},"required":["path"]}),
            Risk::Read,
        )
    }
    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let p = ctx.resolve(arg_str(&args, "path")?)?;
        let meta = tokio::fs::metadata(&p).await?;
        if meta.len() > 4 * 1024 * 1024 {
            bail!(
                "file is {} bytes; read a range with offset/limit or use grep",
                meta.len()
            );
        }
        let bytes = tokio::fs::read(&p).await?;
        if bytes.iter().take(8192).any(|b| *b == 0) {
            bail!("binary file; use the rea tool to inspect it");
        }
        let text = String::from_utf8_lossy(&bytes);
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(2000) as usize;
        let out: Vec<String> = text
            .lines()
            .enumerate()
            .skip(offset - 1)
            .take(limit)
            .map(|(i, l)| format!("{}\t{}", i + 1, l))
            .collect();
        Ok(out.join("\n"))
    }
}

struct ListDir;
#[async_trait]
impl Tool for ListDir {
    fn spec(&self) -> ToolSpec {
        spec(
            "list_dir",
            "List a directory (default: workspace root). Directories end with '/'.",
            json!({"type":"object","properties":{"path":{"type":"string"}}}),
            Risk::Read,
        )
    }
    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let p = ctx.resolve(args.get("path").and_then(Value::as_str).unwrap_or("."))?;
        let mut rd = tokio::fs::read_dir(&p).await?;
        let mut names = vec![];
        while let Some(e) = rd.next_entry().await? {
            let mut n = e.file_name().to_string_lossy().to_string();
            if e.file_type().await?.is_dir() {
                n.push('/');
            }
            names.push(n);
        }
        names.sort();
        Ok(names.join("\n"))
    }
}

struct Grep;
#[async_trait]
impl Tool for Grep {
    fn spec(&self) -> ToolSpec {
        spec(
            "grep",
            "Search files for a regex. Respects .gitignore. Returns path:line:text, at most 200 matches.",
            json!({"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"}},"required":["pattern"]}),
            Risk::Read,
        )
    }
    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let re = regex::Regex::new(arg_str(&args, "pattern")?)?;
        let base = ctx.resolve(args.get("path").and_then(Value::as_str).unwrap_or("."))?;
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            let mut out = vec![];
            for ent in ignore::WalkBuilder::new(&base).build().flatten() {
                if !ent.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let Ok(meta) = ent.metadata() else { continue };
                if meta.len() > 1024 * 1024 {
                    continue;
                }
                let Ok(bytes) = std::fs::read(ent.path()) else {
                    continue;
                };
                if bytes.iter().take(8192).any(|b| *b == 0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                for (i, line) in text.lines().enumerate() {
                    if re.is_match(line) {
                        out.push(format!(
                            "{}:{}:{}",
                            ctx.rel(ent.path()),
                            i + 1,
                            line.trim_end()
                        ));
                        if out.len() >= 200 {
                            out.push("... [200 match limit reached]".into());
                            return Ok(out.join("\n"));
                        }
                    }
                }
            }
            Ok(if out.is_empty() {
                "no matches".into()
            } else {
                out.join("\n")
            })
        })
        .await?
    }
}

struct WriteFile;
#[async_trait]
impl Tool for WriteFile {
    fn spec(&self) -> ToolSpec {
        spec(
            "write_file",
            "Create or overwrite a file inside the workspace.",
            json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}),
            Risk::Write,
        )
    }
    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let p = ctx.resolve(arg_str(&args, "path")?)?;
        let content = arg_str(&args, "content")?;
        if let Some(parent) = p.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&p, content).await?;
        Ok(format!("wrote {} bytes to {}", content.len(), ctx.rel(&p)))
    }
    fn touches(&self, ctx: &ToolContext, args: &Value) -> Vec<std::path::PathBuf> {
        args.get("path")
            .and_then(Value::as_str)
            .and_then(|p| ctx.resolve(p).ok())
            .into_iter()
            .collect()
    }
    fn preview(&self, ctx: &ToolContext, args: &Value) -> Option<String> {
        let path = args.get("path")?.as_str()?;
        let new = args.get("content")?.as_str()?;
        let p = match ctx.resolve(path) {
            Ok(p) => p,
            Err(e) => return Some(format!("will fail: {e}")),
        };
        let old = std::fs::read_to_string(&p).unwrap_or_default();
        let label = if p.exists() { "overwrite" } else { "create" };
        Some(format!(
            "{label} {}\n{}",
            ctx.rel(&p),
            crate::diff::unified(&ctx.rel(&p), &old, new, 120)
        ))
    }
}

struct EditFile;
#[async_trait]
impl Tool for EditFile {
    fn spec(&self) -> ToolSpec {
        spec(
            "edit_file",
            "Replace one exact occurrence of `old` with `new` in a file. Fails if `old` is missing or ambiguous.",
            json!({"type":"object","properties":{"path":{"type":"string"},"old":{"type":"string"},"new":{"type":"string"}},"required":["path","old","new"]}),
            Risk::Write,
        )
    }
    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let p = ctx.resolve(arg_str(&args, "path")?)?;
        let (old, new) = (arg_str(&args, "old")?, arg_str(&args, "new")?);
        if old.is_empty() {
            bail!("'old' must not be empty");
        }
        let text = tokio::fs::read_to_string(&p).await?;
        match text.matches(old).count() {
            0 => bail!("'old' text not found"),
            1 => {
                tokio::fs::write(&p, text.replacen(old, new, 1)).await?;
                Ok(format!("edited {}", ctx.rel(&p)))
            }
            n => bail!("'old' matches {n} places; add surrounding context to make it unique"),
        }
    }
    fn touches(&self, ctx: &ToolContext, args: &Value) -> Vec<std::path::PathBuf> {
        args.get("path")
            .and_then(Value::as_str)
            .and_then(|p| ctx.resolve(p).ok())
            .into_iter()
            .collect()
    }
    fn preview(&self, ctx: &ToolContext, args: &Value) -> Option<String> {
        let (path, old, new) = (
            args.get("path")?.as_str()?,
            args.get("old")?.as_str()?,
            args.get("new")?.as_str()?,
        );
        let p = match ctx.resolve(path) {
            Ok(p) => p,
            Err(e) => return Some(format!("will fail: {e}")),
        };
        let Ok(text) = std::fs::read_to_string(&p) else {
            return Some(format!("will fail: cannot read {path}"));
        };
        if old.is_empty() || text.matches(old).count() != 1 {
            return Some(format!(
                "will fail: 'old' must match exactly once in {path}"
            ));
        }
        Some(crate::diff::unified(
            &ctx.rel(&p),
            &text,
            &text.replacen(old, new, 1),
            120,
        ))
    }
}

struct Bash;
#[async_trait]
impl Tool for Bash {
    fn spec(&self) -> ToolSpec {
        spec(
            "bash",
            "Run a shell command in the workspace root. On Linux it runs in a sandbox when available (read-only system, writable workspace, no network). Default timeout 120s, maximum 600s.",
            json!({"type":"object","properties":{"command":{"type":"string"},"timeout_secs":{"type":"integer"}},"required":["command"]}),
            Risk::Exec,
        )
    }
    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let cmd = arg_str(&args, "command")?;
        let secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(1, 600);
        let use_sandbox = match sandbox::setting() {
            sandbox::Setting::Off => false,
            sandbox::Setting::Auto => sandbox::available(),
            sandbox::Setting::Require => {
                if !sandbox::available() {
                    bail!("RSCH_SANDBOX=require is set but bwrap cannot create a sandbox here");
                }
                true
            }
        };
        let mut c = if use_sandbox {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let mut c = tokio::process::Command::new("bwrap");
            c.args(sandbox::bwrap_args(
                &ctx.root,
                home.as_deref(),
                sandbox::network_allowed(),
            ));
            c.args(["sh", "-c", cmd]);
            c
        } else {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(cmd).current_dir(&ctx.root);
            c
        };
        c.kill_on_drop(true).stdin(std::process::Stdio::null());
        for k in SECRET_ENV {
            c.env_remove(k);
        }
        let out = match tokio::time::timeout(Duration::from_secs(secs), c.output()).await {
            Ok(r) => r?,
            Err(_) => bail!("timed out after {secs}s"),
        };
        let mut s = String::from_utf8_lossy(&out.stdout).to_string();
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.is_empty() {
            s.push_str("\n[stderr]\n");
            s.push_str(&err);
        }
        s.push_str(&format!(
            "\n[exit {}]",
            out.status.code().map_or("signal".into(), |c| c.to_string())
        ));
        if use_sandbox {
            s.push_str(" [sandboxed]");
        }
        Ok(s)
    }
    fn preview(&self, ctx: &ToolContext, args: &Value) -> Option<String> {
        Some(format!(
            "$ {}\n(in {}; {})",
            args.get("command")?.as_str()?,
            ctx.root.display(),
            sandbox::describe()
        ))
    }
}

/// Credentials that must not reach commands the agent runs.
pub const SECRET_ENV: [&str; 12] = [
    "OPENAI_API_KEY",
    "RSCH_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENROUTER_API_KEY",
    "GEMINI_API_KEY",
    "GROQ_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
    "RSCH_SERVER_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "AWS_SECRET_ACCESS_KEY",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Mode;

    fn reg() -> ToolRegistry {
        let mut r = ToolRegistry::new();
        register_builtin(&mut r);
        r
    }

    #[tokio::test]
    async fn write_requires_permission_and_edit_is_exact() {
        let d = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        let r = reg();
        let denied = r
            .execute(
                &ctx,
                Mode::ReadOnly,
                "write_file",
                json!({"path":"a.txt","content":"x"}),
            )
            .await;
        assert!(!denied.ok && denied.output.contains("permission denied"));
        let ok = r
            .execute(
                &ctx,
                Mode::WorkspaceWrite,
                "write_file",
                json!({"path":"a.txt","content":"one two one"}),
            )
            .await;
        assert!(ok.ok, "{}", ok.output);
        let amb = r
            .execute(
                &ctx,
                Mode::WorkspaceWrite,
                "edit_file",
                json!({"path":"a.txt","old":"one","new":"1"}),
            )
            .await;
        assert!(!amb.ok && amb.output.contains("2 places"));
        let fine = r
            .execute(
                &ctx,
                Mode::WorkspaceWrite,
                "edit_file",
                json!({"path":"a.txt","old":"two","new":"2"}),
            )
            .await;
        assert!(fine.ok);
        let read = r
            .execute(&ctx, Mode::ReadOnly, "read_file", json!({"path":"a.txt"}))
            .await;
        assert_eq!(read.output, "1\tone 2 one");
        let ask = r
            .execute(
                &ctx,
                Mode::Ask,
                "write_file",
                json!({"path":"b.txt","content":"x"}),
            )
            .await;
        assert!(!ask.ok && ask.output.contains("approval"));
        assert!(!d.path().join("b.txt").exists());
    }

    #[test]
    fn previews_show_diffs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "alpha\nbeta\n").unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        let r = reg();
        let e = r
            .preview(
                &ctx,
                "edit_file",
                &json!({"path":"a.txt","old":"beta","new":"gamma"}),
            )
            .unwrap();
        assert!(e.contains("-beta") && e.contains("+gamma"));
        let w = r
            .preview(
                &ctx,
                "write_file",
                &json!({"path":"new.txt","content":"hi\n"}),
            )
            .unwrap();
        assert!(w.starts_with("create new.txt") && w.contains("+hi"));
        let bad = r
            .preview(
                &ctx,
                "edit_file",
                &json!({"path":"a.txt","old":"zzz","new":"y"}),
            )
            .unwrap();
        assert!(bad.starts_with("will fail"));
        assert!(r
            .preview(&ctx, "bash", &json!({"command":"ls"}))
            .unwrap()
            .starts_with("$ ls"));
    }

    #[tokio::test]
    async fn bash_needs_full_and_reports_exit() {
        let d = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        let r = reg();
        assert!(
            !r.execute(
                &ctx,
                Mode::WorkspaceWrite,
                "bash",
                json!({"command":"echo hi"})
            )
            .await
            .ok
        );
        let o = r
            .execute(
                &ctx,
                Mode::Full,
                "bash",
                json!({"command":"echo hi; exit 3"}),
            )
            .await;
        assert!(o.output.contains("hi") && o.output.contains("[exit 3]"));
    }

    #[tokio::test]
    async fn grep_finds_matches() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("f.rs"), "fn main() {}\n").unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        let o = reg()
            .execute(&ctx, Mode::ReadOnly, "grep", json!({"pattern":"fn \\w+"}))
            .await;
        assert_eq!(o.output, "f.rs:1:fn main() {}");
    }
}
