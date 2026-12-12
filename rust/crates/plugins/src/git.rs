//! Git tools. Commands run as argument lists (never through a shell), so values like commit
//! messages and paths cannot inject commands.

use anyhow::{bail, Result};
use async_trait::async_trait;
use rsch_core::tool::arg_str;
use rsch_core::{Risk, Tool, ToolContext, ToolSpec};
use serde_json::{json, Value};

fn spec(name: &str, desc: &str, params: Value, risk: Risk) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: desc.into(),
        parameters: params,
        plugin: Some("git".into()),
        risk,
    }
}

fn base(root: &std::path::Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new("git");
    // fsmonitor and pager are repository-controlled hooks for running programs; turn them off for reads.
    c.args(["-c", "core.fsmonitor=false", "-c", "core.pager=cat"])
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    c
}

async fn git(ctx: &ToolContext, args: &[&str]) -> Result<String> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        base(&ctx.root).args(args).output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("git timed out"))??;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(stdout)
}

pub struct GitStatus;
#[async_trait]
impl Tool for GitStatus {
    fn spec(&self) -> ToolSpec {
        spec(
            "git_status",
            "Branch and changed files (short format).",
            json!({"type":"object","properties":{}}),
            Risk::Read,
        )
    }
    async fn run(&self, ctx: &ToolContext, _a: Value) -> Result<String> {
        git(ctx, &["status", "--short", "--branch"]).await
    }
}

pub struct GitDiff;
#[async_trait]
impl Tool for GitDiff {
    fn spec(&self) -> ToolSpec {
        spec(
            "git_diff",
            "Show uncommitted changes. `staged` shows what is staged; `path` limits the diff to one file or folder.",
            json!({"type":"object","properties":{"staged":{"type":"boolean"},"path":{"type":"string"}}}),
            Risk::Read,
        )
    }
    async fn run(&self, ctx: &ToolContext, a: Value) -> Result<String> {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff"];
        if a.get("staged").and_then(Value::as_bool) == Some(true) {
            args.push("--cached");
        }
        let rel;
        if let Some(p) = a.get("path").and_then(Value::as_str) {
            rel = ctx.rel(&ctx.resolve(p)?);
            args.push("--");
            args.push(&rel);
        }
        let out = git(ctx, &args).await?;
        Ok(if out.trim().is_empty() {
            "no changes".into()
        } else {
            out
        })
    }
}

pub struct GitLog;
#[async_trait]
impl Tool for GitLog {
    fn spec(&self) -> ToolSpec {
        spec(
            "git_log",
            "Recent commits: hash, author, date, subject. `n` defaults to 15, maximum 100.",
            json!({"type":"object","properties":{"n":{"type":"integer"}}}),
            Risk::Read,
        )
    }
    async fn run(&self, ctx: &ToolContext, a: Value) -> Result<String> {
        let n = a
            .get("n")
            .and_then(Value::as_u64)
            .unwrap_or(15)
            .clamp(1, 100)
            .to_string();
        git(
            ctx,
            &["log", "-n", &n, "--date=short", "--format=%h %ad %an  %s"],
        )
        .await
    }
}

pub struct GitCommit;
#[async_trait]
impl Tool for GitCommit {
    fn spec(&self) -> ToolSpec {
        spec(
            "git_commit",
            "Commit. With `all` true, also commits modified tracked files (-a); untracked files are never added. Runs the repository's commit hooks.",
            json!({"type":"object","properties":{"message":{"type":"string"},"all":{"type":"boolean"}},"required":["message"]}),
            Risk::Exec,
        )
    }
    async fn run(&self, ctx: &ToolContext, a: Value) -> Result<String> {
        let msg = arg_str(&a, "message")?;
        if msg.trim().is_empty() {
            bail!("commit message must not be empty");
        }
        let mut args = vec!["commit", "--no-gpg-sign"];
        if a.get("all").and_then(Value::as_bool) == Some(true) {
            args.push("-a");
        }
        args.extend(["-m", msg]);
        // Commit hooks may run, so this uses the same environment as other git calls but without the read-only config.
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            tokio::process::Command::new("git")
                .args(&args)
                .current_dir(&ctx.root)
                .env("GIT_TERMINAL_PROMPT", "0")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| anyhow::anyhow!("git commit timed out"))??;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !out.status.success() {
            bail!("git commit failed: {}", text.trim());
        }
        Ok(text)
    }
    fn preview(&self, ctx: &ToolContext, a: &Value) -> Option<String> {
        let msg = a.get("message")?.as_str()?;
        let all = a.get("all").and_then(Value::as_bool) == Some(true);
        let stat = std::process::Command::new("git")
            .args([
                "-c",
                "core.fsmonitor=false",
                "diff",
                "--stat",
                if all { "HEAD" } else { "--cached" },
            ])
            .current_dir(&ctx.root)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let stat = if stat.trim().is_empty() {
            "(nothing to commit)".to_string()
        } else {
            stat
        };
        Some(format!(
            "git commit{} -m {msg:?}\n{stat}",
            if all { " -a" } else { "" }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn have_git() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok()
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "T"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(d.path())
                .status()
                .unwrap()
                .success());
        }
        d
    }

    #[tokio::test]
    async fn status_diff_commit_log() {
        if !have_git() {
            eprintln!("skipped: git not installed");
            return;
        }
        let d = repo();
        std::fs::write(d.path().join("a.txt"), "one\n").unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        assert!(GitStatus
            .run(&ctx, json!({}))
            .await
            .unwrap()
            .contains("?? a.txt"));
        std::process::Command::new("git")
            .args(["add", "a.txt"])
            .current_dir(d.path())
            .status()
            .unwrap();
        let prev = GitCommit
            .preview(&ctx, &json!({"message":"add a"}))
            .unwrap();
        assert!(prev.contains("a.txt"), "{prev}");
        GitCommit
            .run(&ctx, json!({"message":"add a; $(touch pwned)"}))
            .await
            .unwrap();
        assert!(
            !d.path().join("pwned").exists(),
            "message must not be interpreted by a shell"
        );
        std::fs::write(d.path().join("a.txt"), "one\ntwo\n").unwrap();
        assert!(GitDiff.run(&ctx, json!({})).await.unwrap().contains("+two"));
        assert_eq!(
            GitDiff.run(&ctx, json!({"staged":true})).await.unwrap(),
            "no changes"
        );
        assert!(GitDiff.run(&ctx, json!({"path":"../x"})).await.is_err());
        GitCommit
            .run(&ctx, json!({"message":"two","all":true}))
            .await
            .unwrap();
        let log = GitLog.run(&ctx, json!({"n":5})).await.unwrap();
        assert!(log.contains("two") && log.contains("add a; $(touch pwned)"));
        assert!(GitCommit.run(&ctx, json!({"message":"  "})).await.is_err());
    }
}
