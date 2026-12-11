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
}

/// Permission mode for a request. Defaults to the safest value.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    ReadOnly,
    WorkspaceWrite,
    Full,
}

impl Mode {
    pub fn allows(self, r: Risk) -> bool {
        match r {
            Risk::Read => true,
            Risk::Write => matches!(self, Mode::WorkspaceWrite | Mode::Full),
            Risk::Exec => self == Mode::Full,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::ReadOnly => "read-only",
            Mode::WorkspaceWrite => "workspace-write",
            Mode::Full => "full",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "read-only" | "ro" => Some(Mode::ReadOnly),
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

    /// Run a tool under a permission mode. Never panics on bad input; failures are returned as outcomes.
    pub async fn execute(
        &self,
        ctx: &ToolContext,
        mode: Mode,
        name: &str,
        args: Value,
    ) -> ToolOutcome {
        let Some(tool) = self.tools.get(name) else {
            return ToolOutcome {
                ok: false,
                output: format!("unknown tool: {name}"),
            };
        };
        let spec = tool.spec();
        if !mode.allows(spec.risk) {
            return ToolOutcome {
                ok: false,
                output: format!(
                    "permission denied: '{name}' needs {:?} access but the mode is {}. Ask the user to allow it with --mode or /mode.",
                    spec.risk,
                    mode.as_str()
                ),
            };
        }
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

pub fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing string argument '{key}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_gates_risk() {
        assert!(Mode::ReadOnly.allows(Risk::Read));
        assert!(!Mode::ReadOnly.allows(Risk::Write));
        assert!(Mode::WorkspaceWrite.allows(Risk::Write));
        assert!(!Mode::WorkspaceWrite.allows(Risk::Exec));
        assert!(Mode::Full.allows(Risk::Exec));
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
