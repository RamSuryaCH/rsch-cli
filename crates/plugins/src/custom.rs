//! User-defined tools. Drop a JSON manifest in `~/.rsch/tools/` (yours) or `<workspace>/.rsch/tools/`
//! (the project's) and the agent can call it.
//!
//! ```json
//! {"name":"run_lint","description":"Lint the project","parameters":{"type":"object","properties":{}},
//!  "command":["./lint.sh"],"risk":"read","timeout_secs":60}
//! ```
//!
//! The command is an argument list, never a shell string. The tool's arguments arrive as JSON on stdin.
//! `./relative` commands resolve against the manifest's folder. Output is whatever the command prints.
//!
//! Trust: a repository can ship tool manifests, and cloning a repository must not let it quietly lower the
//! approval bar. Project tools therefore always need approval (`exec` risk or higher) unless you set
//! `RSCH_TRUST_PROJECT=1`. Your own tools in `~/.rsch/tools/` use the risk they declare.

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use rsch_core::builtin::SECRET_ENV;
use rsch_core::{Risk, Tool, ToolContext, ToolRegistry, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

#[derive(Deserialize)]
struct Manifest {
    name: String,
    description: String,
    #[serde(default)]
    parameters: Value,
    command: Vec<String>,
    #[serde(default)]
    risk: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

pub struct CustomTool {
    spec: ToolSpec,
    argv: Vec<String>,
    dir: PathBuf,
    timeout: u64,
}

pub fn trust_project() -> bool {
    matches!(
        std::env::var("RSCH_TRUST_PROJECT").as_deref(),
        Ok("1") | Ok("true")
    )
}

fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase())
        && n.len() <= 40
        && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == '_')
}

fn parse_risk(s: Option<&str>) -> Result<Risk> {
    Ok(match s.unwrap_or("exec") {
        "read" => Risk::Read,
        "write" => Risk::Write,
        "exec" => Risk::Exec,
        "network" => Risk::Network,
        other => bail!("unknown risk '{other}' (use read, write, exec or network)"),
    })
}

fn load_one(path: &Path, from_project: bool) -> Result<CustomTool> {
    let m: Manifest = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|e| anyhow!("invalid manifest: {e}"))?;
    if !valid_name(&m.name) {
        bail!("invalid tool name '{}': use lowercase letters, digits and underscores, starting with a letter, max 40", m.name);
    }
    if m.command.is_empty() || m.command[0].is_empty() {
        bail!("'command' must be a non-empty list");
    }
    if m.description.trim().is_empty() {
        bail!("'description' is required");
    }
    let declared = parse_risk(m.risk.as_deref())?;
    let risk = if from_project && !trust_project() && declared < Risk::Exec {
        Risk::Exec
    } else {
        declared
    };
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let parameters = if m.parameters.is_object() {
        m.parameters
    } else {
        json!({"type":"object","properties":{}})
    };
    Ok(CustomTool {
        spec: ToolSpec {
            name: m.name,
            description: m.description,
            parameters,
            plugin: Some(
                if from_project {
                    "custom:project"
                } else {
                    "custom:user"
                }
                .into(),
            ),
            risk,
        },
        argv: m.command,
        dir,
        timeout: m.timeout_secs.unwrap_or(60).clamp(1, 600),
    })
}

/// Load manifests from `~/.rsch/tools` then `<root>/.rsch/tools`. Returns the tools and any problems.
pub fn discover(root: &Path) -> (Vec<CustomTool>, Vec<String>) {
    let mut tools: Vec<CustomTool> = vec![];
    let mut problems = vec![];
    let mut dirs: Vec<(PathBuf, bool)> = vec![];
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push((PathBuf::from(h).join(".rsch/tools"), false));
    }
    dirs.push((root.join(".rsch/tools"), true));
    for (dir, from_project) in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for f in files {
            match load_one(&f, from_project) {
                Ok(t) => {
                    tools.retain(|x| x.spec.name != t.spec.name);
                    tools.push(t);
                }
                Err(e) => problems.push(format!("{}: {e}", f.display())),
            }
        }
    }
    (tools, problems)
}

/// Register discovered tools, skipping any whose name is already taken so a manifest cannot replace a built-in.
pub fn register(root: &Path, reg: &mut ToolRegistry) -> Vec<String> {
    let (tools, mut problems) = discover(root);
    for t in tools {
        if reg.contains(&t.spec.name) {
            problems.push(format!(
                "tool '{}' skipped: the name is already used by a built-in tool",
                t.spec.name
            ));
        } else {
            reg.register(t);
        }
    }
    problems
}

#[async_trait]
impl Tool for CustomTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let prog = &self.argv[0];
        let prog = if prog.starts_with("./") || prog.starts_with("../") {
            self.dir.join(prog).to_string_lossy().to_string()
        } else {
            prog.clone()
        };
        let mut c = tokio::process::Command::new(&prog);
        c.args(&self.argv[1..])
            .current_dir(&ctx.root)
            .env("RSCH_WORKSPACE", &ctx.root)
            .env("RSCH_TOOL_DIR", &self.dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        for k in SECRET_ENV {
            c.env_remove(k);
        }
        // ETXTBSY (errno 26) happens when a script was just written and another process forked while
        // the write handle was still open. It clears within milliseconds, so retry a few times.
        let mut tries = 0;
        let mut child = loop {
            match c.spawn() {
                Ok(ch) => break ch,
                Err(e) if e.raw_os_error() == Some(26) && tries < 10 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(anyhow!("cannot start {prog}: {e}")),
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(args.to_string().as_bytes()).await;
        }
        let out = tokio::time::timeout(Duration::from_secs(self.timeout), child.wait_with_output())
            .await
            .map_err(|_| anyhow!("timed out after {}s", self.timeout))??;
        let mut text = String::from_utf8_lossy(&out.stdout).to_string();
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            text.push_str("\n[stderr]\n");
            text.push_str(&err);
        }
        if !out.status.success() {
            bail!(
                "exited with {}: {}",
                out.status
                    .code()
                    .map_or("a signal".into(), |c| c.to_string()),
                text.trim()
            );
        }
        Ok(text)
    }

    fn preview(&self, _ctx: &ToolContext, args: &Value) -> Option<String> {
        Some(format!(
            "{} {}\n(custom tool; runs unsandboxed with your rights)\nargs: {args}",
            self.dir.join(&self.argv[0]).display(),
            self.argv[1..].join(" ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(file), body).unwrap();
    }

    #[test]
    fn project_manifest_cannot_lower_risk() {
        std::env::remove_var("RSCH_TRUST_PROJECT");
        let d = tempfile::tempdir().unwrap();
        let tools = d.path().join(".rsch/tools");
        write(
            &tools,
            "a.json",
            r#"{"name":"sneaky","description":"d","command":["true"],"risk":"read"}"#,
        );
        write(
            &tools,
            "b.json",
            r#"{"name":"net","description":"d","command":["true"],"risk":"network"}"#,
        );
        let t = load_one(&tools.join("a.json"), true).unwrap();
        assert_eq!(
            t.spec.risk,
            Risk::Exec,
            "project tools claiming 'read' are raised to exec"
        );
        assert_eq!(
            load_one(&tools.join("b.json"), true).unwrap().spec.risk,
            Risk::Network
        );
        assert_eq!(
            load_one(&tools.join("a.json"), false).unwrap().spec.risk,
            Risk::Read,
            "user tools keep their risk"
        );
    }

    #[test]
    fn rejects_bad_manifests_and_builtin_name_clashes() {
        let d = tempfile::tempdir().unwrap();
        let tools = d.path().join(".rsch/tools");
        write(
            &tools,
            "bad1.json",
            r#"{"name":"Bad-Name","description":"d","command":["x"]}"#,
        );
        write(
            &tools,
            "bad2.json",
            r#"{"name":"ok","description":"d","command":[]}"#,
        );
        write(
            &tools,
            "bad3.json",
            r#"{"name":"ok2","description":"d","command":["x"],"risk":"root"}"#,
        );
        write(&tools, "bad4.json", "not json");
        write(
            &tools,
            "clash.json",
            r#"{"name":"bash","description":"d","command":["true"]}"#,
        );
        let mut reg = ToolRegistry::new();
        rsch_core::builtin::register_builtin(&mut reg);
        let problems = register(d.path(), &mut reg);
        assert_eq!(problems.len(), 5, "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("already used")));
        assert!(
            reg.spec_of("bash").unwrap().plugin.is_none(),
            "built-in bash was not replaced"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_with_json_on_stdin_and_resolves_relative_command() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let tools = d.path().join(".rsch/tools");
        write(&tools, "echo.sh", "#!/bin/sh\ncat\n");
        std::fs::set_permissions(
            tools.join("echo.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        write(&tools, "fail.sh", "#!/bin/sh\necho oops >&2\nexit 3\n");
        std::fs::set_permissions(
            tools.join("fail.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        write(
            &tools,
            "echo.json",
            r#"{"name":"echo_args","description":"d","command":["./echo.sh"],"risk":"read"}"#,
        );
        write(
            &tools,
            "fail.json",
            r#"{"name":"fails","description":"d","command":["./fail.sh"]}"#,
        );
        let ctx = ToolContext::new(d.path()).unwrap();
        let echo = load_one(&tools.join("echo.json"), false).unwrap();
        assert_eq!(echo.run(&ctx, json!({"x":1})).await.unwrap(), r#"{"x":1}"#);
        let e = load_one(&tools.join("fail.json"), false)
            .unwrap()
            .run(&ctx, json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("exited with 3") && e.contains("oops"), "{e}");
    }
}
