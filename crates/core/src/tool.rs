use crate::types::ToolSpec;
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// What a tool may do to the machine.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    Read,
    Write,
    Exec,
    /// Reaches out to the network (web fetch).
    Network,
}

/// Permission mode for a request. Defaults to the safest value.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Reads only; writes and commands are denied.
    #[default]
    ReadOnly,
    /// Reads run; every write and command needs the user's approval.
    Ask,
    /// Reads and workspace writes run; commands need approval.
    WorkspaceWrite,
    /// Everything runs without asking.
    Full,
}

/// What the policy says about one tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Mode {
    pub fn decide(self, r: Risk) -> Decision {
        use Decision::*;
        match (self, r) {
            (_, Risk::Read) | (Mode::Full, _) => Allow,
            (Mode::ReadOnly, _) => Deny,
            (Mode::Ask, _) => Ask,
            (Mode::WorkspaceWrite, Risk::Write) => Allow,
            (Mode::WorkspaceWrite, Risk::Exec | Risk::Network) => Ask,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::ReadOnly => "read-only",
            Mode::Ask => "ask",
            Mode::WorkspaceWrite => "workspace-write",
            Mode::Full => "full",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "read-only" | "ro" => Some(Mode::ReadOnly),
            "ask" => Some(Mode::Ask),
            "workspace-write" | "write" => Some(Mode::WorkspaceWrite),
            "full" => Some(Mode::Full),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub root: PathBuf,
}

impl ToolContext {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            root: root.as_ref().canonicalize()?,
        })
    }

    /// Resolve `p` against the workspace root and refuse anything that escapes it,
    /// including through `..` and symlinks. The target need not exist.
    pub fn resolve(&self, p: &str) -> Result<PathBuf> {
        let joined = if Path::new(p).is_absolute() {
            PathBuf::from(p)
        } else {
            self.root.join(p)
        };
        let mut norm = PathBuf::new();
        for c in joined.components() {
            match c {
                Component::ParentDir => {
                    if !norm.pop() {
                        bail!("path escapes the workspace: {p}");
                    }
                }
                Component::CurDir => {}
                other => norm.push(other.as_os_str()),
            }
        }
        // Canonicalize the deepest existing ancestor so symlinks are resolved.
        let mut existing = norm.clone();
        let mut rest: Vec<std::ffi::OsString> = vec![];
        while !existing.exists() {
            match existing.file_name() {
                Some(n) => rest.push(n.to_os_string()),
                None => bail!("invalid path: {p}"),
            }
            if !existing.pop() {
                bail!("invalid path: {p}");
            }
        }
        let mut full = existing.canonicalize()?;
        for r in rest.into_iter().rev() {
            full.push(r);
        }
        if !full.starts_with(&self.root) {
            bail!("path is outside the workspace: {p}");
        }
        Ok(full)
    }

    pub fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String>;
    /// Files this call will change, so they can be checkpointed first. Empty for tools that do not edit files.
    fn touches(&self, _ctx: &ToolContext, _args: &Value) -> Vec<PathBuf> {
        vec![]
    }
    /// What the call would do, shown to the user before approval (for example a diff).
    fn preview(&self, _ctx: &ToolContext, _args: &Value) -> Option<String> {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolOutcome {
    pub ok: bool,
    pub output: String,
}

const MAX_OUTPUT: usize = 32 * 1024;

#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn register(&mut self, t: impl Tool + 'static) {
        let t: Arc<dyn Tool> = Arc::new(t);
        self.tools.insert(t.spec().name, t);
    }
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec()).collect()
    }
    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    pub fn spec_of(&self, name: &str) -> Option<ToolSpec> {
        self.tools.get(name).map(|t| t.spec())
    }

    pub fn touches(&self, ctx: &ToolContext, name: &str, args: &Value) -> Vec<PathBuf> {
        self.tools
            .get(name)
            .map(|t| t.touches(ctx, args))
            .unwrap_or_default()
    }

    pub fn preview(&self, ctx: &ToolContext, name: &str, args: &Value) -> Option<String> {
        self.tools.get(name).and_then(|t| t.preview(ctx, args))
    }

    /// Run a tool under a permission mode with no way to ask the user: calls that would need
    /// approval are denied (fail closed). Never panics on bad input.
    pub async fn execute(
        &self,
        ctx: &ToolContext,
        mode: Mode,
        name: &str,
        args: Value,
    ) -> ToolOutcome {
        let Some(spec) = self.spec_of(name) else {
            return ToolOutcome {
                ok: false,
                output: format!("unknown tool: {name}"),
            };
        };
        match mode.decide(spec.risk) {
            Decision::Allow => self.execute_approved(ctx, name, args).await,
            d => ToolOutcome {
                ok: false,
                output: denial(name, spec.risk, mode, d),
            },
        }
    }

    /// Run a tool whose permission has already been settled (allowed by policy or approved by the user).
    pub async fn execute_approved(
        &self,
        ctx: &ToolContext,
        name: &str,
        args: Value,
    ) -> ToolOutcome {
        let Some(tool) = self.tools.get(name) else {
            return ToolOutcome {
                ok: false,
                output: format!("unknown tool: {name}"),
            };
        };
        match tool.run(ctx, args).await {
            Ok(out) => ToolOutcome {
                ok: true,
                output: crate::truncate_middle(&out, MAX_OUTPUT),
            },
            Err(e) => ToolOutcome {
                ok: false,
                output: format!("error: {e:#}"),
            },
        }
    }
}

pub fn denial(name: &str, risk: Risk, mode: Mode, d: Decision) -> String {
    match d {
        Decision::Ask => format!(
            "permission denied: '{name}' needs the user's approval ({risk:?} access, mode {}) and none was given. Tell the user what you want to do instead of retrying.",
            mode.as_str()
        ),
        _ => format!(
            "permission denied: '{name}' needs {risk:?} access but the mode is {}. Ask the user to change the mode with --mode or /mode.",
            mode.as_str()
        ),
    }
}

pub fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing string argument '{key}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_policy_table() {
        use Decision::*;
        let table = [
            (Mode::ReadOnly, [Allow, Deny, Deny, Deny]),
            (Mode::Ask, [Allow, Ask, Ask, Ask]),
            (Mode::WorkspaceWrite, [Allow, Allow, Ask, Ask]),
            (Mode::Full, [Allow, Allow, Allow, Allow]),
        ];
        for (m, want) in table {
            assert_eq!(
                [
                    m.decide(Risk::Read),
                    m.decide(Risk::Write),
                    m.decide(Risk::Exec),
                    m.decide(Risk::Network)
                ],
                want,
                "{m:?}"
            );
        }
    }

    #[test]
    fn resolve_blocks_escape_and_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        assert!(ctx.resolve("a/b.txt").is_ok());
        assert!(ctx.resolve("../x").is_err());
        assert!(ctx.resolve("/etc/passwd").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", d.path().join("link")).unwrap();
            assert!(ctx.resolve("link/passwd").is_err());
        }
    }
}
