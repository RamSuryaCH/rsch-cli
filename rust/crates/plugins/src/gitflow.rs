//! Git workflow helpers: a safe commit preview with a secret scan, and pull request preview and creation.
//!
//! Everything runs as argument lists, never through a shell. Nothing here pushes. Creating a pull request
//! needs the GitHub CLI (`gh`) and a branch that is already pushed.

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde::Serialize;
use std::path::Path;
use std::sync::OnceLock;

const MAX_DIFF_BYTES: usize = 200_000;

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("git")
        .args(["-c", "core.fsmonitor=false", "-c", "core.pager=cat"])
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| anyhow!("cannot run git: {e}"))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Finding {
    pub file: String,
    pub line: usize,
    pub kind: &'static str,
    /// The first characters only. The full value is never printed.
    pub sample: String,
}

struct Rule {
    kind: &'static str,
    re: Regex,
}

fn rules() -> &'static Vec<Rule> {
    static R: OnceLock<Vec<Rule>> = OnceLock::new();
    R.get_or_init(|| {
        let r = |kind, p: &str| Rule { kind, re: Regex::new(p).unwrap() };
        vec![
            r("AWS access key id", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
            r("private key block", r"-----BEGIN (?:RSA |EC |OPENSSH |DSA |PGP |ENCRYPTED )?PRIVATE KEY(?: BLOCK)?-----"),
            r("GitHub token", r"\bgh[pousr]_[A-Za-z0-9]{36,}\b"),
            r("GitHub fine-grained token", r"\bgithub_pat_[A-Za-z0-9_]{50,}\b"),
            r("Slack token", r"\bxox[abprs]-[A-Za-z0-9-]{10,}\b"),
            r("Google API key", r"\bAIza[0-9A-Za-z_\-]{35}\b"),
            r("OpenAI or Anthropic key", r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_\-]{32,}\b"),
            r("hard-coded credential", r#"(?i)\b(?:api[_-]?key|secret|token|passw(?:or)?d)\b["']?\s*[:=]\s*["'][^"'\s]{16,}["']"#),
        ]
    })
}

/// Look for secrets in the added lines of a unified diff.
pub fn scan_added_lines(diff: &str) -> Vec<Finding> {
    let hunk = Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)").unwrap();
    let mut out = vec![];
    let (mut file, mut line) = (String::new(), 0usize);
    for l in diff.lines() {
        if let Some(f) = l.strip_prefix("+++ ") {
            file = f.strip_prefix("b/").unwrap_or(f).to_string();
        } else if let Some(c) = hunk.captures(l) {
            line = c[1].parse().unwrap_or(0);
        } else if let Some(added) = l.strip_prefix('+') {
            for rule in rules() {
                if let Some(m) = rule.re.find(added) {
                    let sample: String = m.as_str().chars().take(6).collect();
                    out.push(Finding {
                        file: file.clone(),
                        line,
                        kind: rule.kind,
                        sample: format!("{sample}…"),
                    });
                    break;
                }
            }
            line += 1;
        } else if l.starts_with(' ') {
            line += 1;
        }
    }
    out
}

/// Files that should not be committed by an automated flow: dotenv files, keys, certificates, credentials.
pub fn sensitive_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.split('/').any(|c| c.starts_with(".env"))
        || lower.contains("secret")
        || lower.contains("credential")
        || [".pem", ".key", ".p12", ".pfx", ".keystore"]
            .iter()
            .any(|e| lower.ends_with(e))
        || lower.ends_with("id_rsa")
        || lower.ends_with("id_ed25519")
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitPreview {
    pub files: Vec<String>,
    pub stat: String,
    pub message: String,
    pub sensitive_paths: Vec<String>,
    pub findings: Vec<Finding>,
    #[serde(skip)]
    pub diff: String,
}

impl CommitPreview {
    pub fn blocked(&self) -> Option<String> {
        if !self.sensitive_paths.is_empty() {
            return Some(format!(
                "refusing to commit sensitive paths: {}",
                self.sensitive_paths.join(", ")
            ));
        }
        if !self.findings.is_empty() {
            let f: Vec<String> = self
                .findings
                .iter()
                .take(5)
                .map(|f| format!("{}:{} ({}, {})", f.file, f.line, f.kind, f.sample))
                .collect();
            return Some(format!(
                "refusing to commit: possible secrets in the staged changes: {}",
                f.join("; ")
            ));
        }
        None
    }
}

/// Preview what `git commit` would record. `tracked` also includes unstaged changes to tracked files (`commit -a`).
pub fn preview_commit(root: &Path, tracked: bool) -> Result<CommitPreview> {
    let range: &[&str] = if tracked { &["HEAD"] } else { &["--cached"] };
    let has_head = git(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    let range: &[&str] = if tracked && !has_head {
        &["--cached"]
    } else {
        range
    };
    let mut names_args = vec!["diff", "--name-only", "-z"];
    names_args.extend(range);
    let names = git(root, &names_args)?;
    let mut files: Vec<String> = names
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    files.sort();
    if files.is_empty() {
        bail!(
            "nothing to commit{}",
            if tracked {
                ""
            } else {
                " (no staged changes; stage files with `git add`)"
            }
        );
    }
    let mut stat_args = vec!["diff", "--stat"];
    stat_args.extend(range);
    let mut diff_args = vec!["diff", "--no-color", "--no-ext-diff", "-U0"];
    diff_args.extend(range);
    let mut diff = git(root, &diff_args)?;
    if diff.len() > MAX_DIFF_BYTES {
        let mut cut = MAX_DIFF_BYTES;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        diff.truncate(cut);
    }
    Ok(CommitPreview {
        sensitive_paths: files
            .iter()
            .filter(|f| sensitive_path(f))
            .cloned()
            .collect(),
        findings: scan_added_lines(&diff),
        message: infer_message(&files),
        stat: git(root, &stat_args)?.trim().to_string(),
        files,
        diff,
    })
}

/// A conventional-commit style message guessed from file names. A model-written message is usually better;
/// this is the offline fallback.
pub fn infer_message(files: &[String]) -> String {
    let mut kind = "feat";
    for f in files {
        let l = f.to_lowercase();
        if l.contains("test") {
            kind = "test";
        } else if l.ends_with(".md") || l.contains("docs") {
            kind = "docs";
        } else if l.contains("fix") || l.contains("bug") {
            kind = "fix";
        } else if l.contains("config")
            || l.contains("dependenc")
            || l.ends_with("cargo.toml")
            || l.ends_with("package.json")
        {
            kind = "chore";
        }
    }
    let first: Vec<&str> = files[0].split('/').collect();
    let scope = if first.len() > 1 {
        let s = if matches!(first[0], "cmd" | "internal" | "src" | "crates") && first.len() > 2 {
            first[1]
        } else {
            first[0]
        };
        Some(s)
    } else {
        None
    };
    let what = if files.len() == 1 {
        format!("update {}", files[0])
    } else {
        format!("update {} files", files.len())
    };
    match scope {
        Some(s) => format!("{kind}({s}): {what}"),
        None => format!("{kind}: {what}"),
    }
}

/// Commit what was previewed. Re-checks for secrets, so a changed index cannot slip past the preview.
pub fn commit(root: &Path, tracked: bool, message: &str) -> Result<String> {
    if message.trim().is_empty() {
        bail!("commit message must not be empty");
    }
    let p = preview_commit(root, tracked)?;
    if let Some(b) = p.blocked() {
        bail!("{b}");
    }
    let mut args = vec!["commit", "--no-gpg-sign"];
    if tracked {
        args.push("-a");
    }
    args.extend(["-m", message]);
    git(root, &args)
}

#[derive(Debug, Clone, Serialize)]
pub struct PrPreview {
    pub branch: String,
    pub base: String,
    pub remote: Option<String>,
    pub commits: Vec<String>,
    pub stat: String,
    pub title: String,
    pub body: String,
    pub pushed: bool,
}

fn default_base(root: &Path) -> String {
    if let Ok(h) = git(
        root,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) {
        if let Some(b) = h.trim().strip_prefix("origin/") {
            return b.to_string();
        }
    }
    for b in ["main", "master"] {
        if git(root, &["rev-parse", "--verify", "-q", b]).is_ok() {
            return b.to_string();
        }
    }
    "main".into()
}

pub fn preview_pr(root: &Path, base: Option<&str>, title: Option<&str>) -> Result<PrPreview> {
    let branch = git(root, &["branch", "--show-current"])?.trim().to_string();
    if branch.is_empty() {
        bail!("not on a branch (detached HEAD)");
    }
    let base = base.map(String::from).unwrap_or_else(|| default_base(root));
    if branch == base {
        bail!("you are on '{base}'; switch to a feature branch first");
    }
    let remote = git(root, &["remote", "get-url", "origin"])
        .ok()
        .map(|s| s.trim().to_string());
    let range = format!("{base}..HEAD");
    let log = git(root, &["log", "--reverse", "--format=%s", &range])
        .map_err(|_| anyhow!("cannot compare with base branch '{base}'; pass --base <branch>"))?;
    let commits: Vec<String> = log
        .lines()
        .map(String::from)
        .filter(|s| !s.is_empty())
        .collect();
    if commits.is_empty() {
        bail!("no commits on '{branch}' that are not already in '{base}'");
    }
    let stat = git(root, &["diff", "--stat", &format!("{base}...HEAD")])
        .unwrap_or_default()
        .trim()
        .to_string();
    let title = title.map(String::from).unwrap_or_else(|| {
        if commits.len() == 1 {
            commits[0].clone()
        } else {
            branch.replace(['-', '_', '/'], " ")
        }
    });
    let mut body = String::from("## Summary\n\n");
    for c in &commits {
        body.push_str(&format!("- {c}\n"));
    }
    if !stat.is_empty() {
        body.push_str(&format!("\n## Changes\n\n```\n{stat}\n```\n"));
    }
    let pushed = git(
        root,
        &["rev-parse", "--verify", "-q", &format!("origin/{branch}")],
    )
    .is_ok();
    Ok(PrPreview {
        branch,
        base,
        remote,
        commits,
        stat,
        title,
        body,
        pushed,
    })
}

/// Open the pull request with the GitHub CLI. Refuses if the branch has not been pushed (this never pushes).
pub fn create_pr(root: &Path, p: &PrPreview) -> Result<String> {
    if p.remote.is_none() {
        bail!("no 'origin' remote is configured");
    }
    if !p.pushed {
        bail!(
            "branch '{}' is not on origin yet. Push it first: git push -u origin {}",
            p.branch,
            p.branch
        );
    }
    let out = std::process::Command::new("gh")
        .args([
            "pr", "create", "--base", &p.base, "--head", &p.branch, "--title", &p.title, "--body",
            &p.body,
        ])
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| anyhow!("the GitHub CLI (gh) is required to create pull requests: {e}"))?;
    if !out.status.success() {
        bail!(
            "gh pr create failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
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

    fn run(d: &Path, args: &[&str]) {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(d)
                .output()
                .unwrap()
                .status
                .success(),
            "{args:?}"
        );
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for a in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "t@e.com"],
            vec!["config", "user.name", "T"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            run(d.path(), &a);
        }
        std::fs::write(d.path().join("README.md"), "hi\n").unwrap();
        run(d.path(), &["add", "."]);
        run(d.path(), &["commit", "-q", "-m", "init"]);
        d
    }

    #[test]
    fn finds_secrets_in_added_lines_only_and_never_prints_them_whole() {
        let aws = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
        let diff = format!(
            "+++ b/src/a.rs\n@@ -1,2 +10,3 @@\n context\n-removed AKIAZZZZZZZZZZZZZZZZ\n+let k = \"{aws}\";\n+ok line\n+++ b/c.txt\n@@ -0,0 +1 @@\n+token = \"abcdefghijklmnop1234\"\n+-----BEGIN RSA PRIVATE KEY-----\n"
        );
        let f = scan_added_lines(&diff);
        assert_eq!(f.len(), 3, "{f:?}");
        assert_eq!(
            (f[0].file.as_str(), f[0].line, f[0].kind),
            ("src/a.rs", 11, "AWS access key id")
        );
        assert!(f[0].sample.starts_with("AKIAAB") && !f[0].sample.contains(&aws));
        assert_eq!(
            (f[1].file.as_str(), f[1].line, f[1].kind),
            ("c.txt", 1, "hard-coded credential")
        );
        assert_eq!(f[2].kind, "private key block");
        assert!(
            scan_added_lines("+++ b/x\n@@ -1 +1 @@\n-AKIAZZZZZZZZZZZZZZZZ\n+clean\n").is_empty(),
            "removed lines are not findings"
        );
    }

    #[test]
    fn sensitive_paths() {
        for p in [
            ".env",
            "app/.env.local",
            "id_rsa",
            "certs/server.pem",
            "config/secrets.yml",
            "aws_credentials",
        ] {
            assert!(sensitive_path(p), "{p}");
        }
        for p in ["src/main.rs", "docs/environment.md", "README.md"] {
            assert!(!sensitive_path(p), "{p}");
        }
    }

    #[test]
    fn infers_conventional_messages() {
        assert_eq!(
            infer_message(&["docs/guide.md".into()]),
            "docs(docs): update docs/guide.md"
        );
        assert_eq!(
            infer_message(&["crates/core/src/a.rs".into(), "crates/core/src/b.rs".into()]),
            "feat(core): update 2 files"
        );
        assert_eq!(infer_message(&["main.go".into()]), "feat: update main.go");
        assert!(infer_message(&["x/tests/a.rs".into()]).starts_with("test("));
    }

    #[test]
    fn commit_preview_blocks_secrets_and_sensitive_files_then_commits_clean_changes() {
        if !have_git() {
            return;
        }
        let d = repo();
        assert!(preview_commit(d.path(), false)
            .unwrap_err()
            .to_string()
            .contains("nothing to commit"));
        std::fs::write(
            d.path().join("config.rs"),
            format!("const K: &str = \"AKIA{}\";\n", "ABCDEFGHIJKLMNOP"),
        )
        .unwrap();
        std::fs::write(d.path().join(".env"), "A=1\n").unwrap();
        run(d.path(), &["add", "-f", "."]);
        let p = preview_commit(d.path(), false).unwrap();
        assert_eq!(p.sensitive_paths, vec![".env"]);
        assert_eq!(p.findings.len(), 1);
        assert!(p.blocked().is_some());
        assert!(commit(d.path(), false, "oops")
            .unwrap_err()
            .to_string()
            .contains("refusing"));
        run(d.path(), &["reset", "-q"]);
        std::fs::remove_file(d.path().join(".env")).unwrap();
        std::fs::write(d.path().join("config.rs"), "const K: u8 = 1;\n").unwrap();
        run(d.path(), &["add", "config.rs"]);
        let p = preview_commit(d.path(), false).unwrap();
        assert!(
            p.blocked().is_none() && p.files == vec!["config.rs"],
            "{p:?}"
        );
        assert!(p.stat.contains("config.rs"));
        commit(d.path(), false, "add config; $(touch pwned)").unwrap();
        assert!(!d.path().join("pwned").exists());
        assert!(git(d.path(), &["log", "-1", "--format=%s"])
            .unwrap()
            .contains("$(touch pwned)"));
        assert!(commit(d.path(), false, "  ").is_err());
    }

    #[test]
    fn pr_preview_builds_title_body_and_create_needs_a_pushed_branch() {
        if !have_git() {
            return;
        }
        let d = repo();
        assert!(preview_pr(d.path(), None, None)
            .unwrap_err()
            .to_string()
            .contains("feature branch"));
        run(d.path(), &["checkout", "-q", "-b", "add-widget"]);
        assert!(preview_pr(d.path(), None, None)
            .unwrap_err()
            .to_string()
            .contains("no commits"));
        std::fs::write(d.path().join("w.rs"), "fn w(){}\n").unwrap();
        run(d.path(), &["add", "."]);
        run(d.path(), &["commit", "-q", "-m", "feat: add widget"]);
        let p = preview_pr(d.path(), None, None).unwrap();
        assert_eq!(
            (p.branch.as_str(), p.base.as_str(), p.title.as_str()),
            ("add-widget", "main", "feat: add widget")
        );
        assert!(p.body.contains("- feat: add widget") && p.body.contains("w.rs"));
        assert!(!p.pushed && p.remote.is_none());
        assert!(create_pr(d.path(), &p)
            .unwrap_err()
            .to_string()
            .contains("origin"));
        run(
            d.path(),
            &["remote", "add", "origin", "https://example.invalid/r.git"],
        );
        let p = preview_pr(d.path(), None, Some("Custom title")).unwrap();
        assert_eq!(p.title, "Custom title");
        assert!(create_pr(d.path(), &p)
            .unwrap_err()
            .to_string()
            .contains("git push -u origin add-widget"));
        assert!(preview_pr(d.path(), Some("nope"), None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn create_pr_calls_gh_with_an_argument_list() {
        use std::os::unix::fs::PermissionsExt;
        if !have_git() {
            return;
        }
        let d = repo();
        run(d.path(), &["checkout", "-q", "-b", "feat-x"]);
        std::fs::write(d.path().join("x.rs"), "x").unwrap();
        run(d.path(), &["add", "."]);
        run(d.path(), &["commit", "-q", "-m", "feat: x; $(touch pwned)"]);
        run(
            d.path(),
            &["remote", "add", "origin", "https://example.invalid/r.git"],
        );
        run(
            d.path(),
            &["update-ref", "refs/remotes/origin/feat-x", "HEAD"],
        );
        let p = preview_pr(d.path(), None, None).unwrap();
        assert!(p.pushed);
        // A fake `gh` that records its arguments, one per line.
        let bin = tempfile::tempdir().unwrap();
        let log = bin.path().join("args.txt");
        let gh = bin.path().join("gh");
        std::fs::write(&gh, format!("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> {}; done\necho https://github.com/o/r/pull/7\n", log.display())).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old = std::env::var("PATH").unwrap();
        std::env::set_var("PATH", format!("{}:{old}", bin.path().display()));
        let url = create_pr(d.path(), &p);
        std::env::set_var("PATH", old);
        assert_eq!(url.unwrap(), "https://github.com/o/r/pull/7");
        let args = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = args.lines().collect();
        assert_eq!(
            &lines[..6],
            ["pr", "create", "--base", "main", "--head", "feat-x"]
        );
        assert!(lines.contains(&"feat: x; $(touch pwned)"));
        assert!(!d.path().join("pwned").exists());
    }
}
