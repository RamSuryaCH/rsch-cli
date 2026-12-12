//! MCP (Model Context Protocol) client over stdio: newline-delimited JSON-RPC with a subprocess.
//! Every tool a server exposes becomes an RSCH tool named `mcp__<server>__<tool>` with `exec` risk,
//! so each call goes through the normal approval flow.
//!
//! Config (`mcpServers` object, same shape other MCP clients use):
//! `~/.rsch/mcp.json` is trusted. `<workspace>/.rsch/mcp.json` and `<workspace>/.mcp.json` start programs
//! named by the repository, so they are ignored unless `RSCH_TRUST_PROJECT=1`.

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use rsch_core::{Risk, Tool, ToolContext, ToolRegistry, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

const PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_LINE: u64 = 8 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Default, Debug)]
pub struct Report {
    pub connected: Vec<(String, usize)>,
    pub errors: Vec<String>,
    pub skipped: Vec<String>,
}

pub fn load_config(root: &Path) -> (Vec<(String, ServerConfig)>, Vec<String>) {
    let mut servers: Vec<(String, ServerConfig)> = vec![];
    let mut notes = vec![];
    let mut files: Vec<(std::path::PathBuf, bool)> = vec![];
    if let Some(h) = std::env::var_os("HOME") {
        files.push((std::path::PathBuf::from(h).join(".rsch/mcp.json"), false));
    }
    files.push((root.join(".rsch/mcp.json"), true));
    files.push((root.join(".mcp.json"), true));
    for (path, project) in files {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let parsed: Result<Value, _> = serde_json::from_slice(&bytes);
        let Some(map) = parsed
            .ok()
            .and_then(|v| v.get("mcpServers").cloned())
            .and_then(|v| v.as_object().cloned())
        else {
            notes.push(format!(
                "{}: not a valid MCP config (expected an 'mcpServers' object)",
                path.display()
            ));
            continue;
        };
        if project && !crate::custom::trust_project() {
            notes.push(format!(
                "{} lists {} MCP server(s) but is ignored: a repository can name any program. Set RSCH_TRUST_PROJECT=1 if you trust this one, or copy the entries to ~/.rsch/mcp.json.",
                path.display(),
                map.len()
            ));
            continue;
        }
        for (name, v) in map {
            match serde_json::from_value::<ServerConfig>(v) {
                Ok(c) => {
                    servers.retain(|(n, _)| *n != name);
                    servers.push((name, c));
                }
                Err(e) => notes.push(format!("{}: server '{name}': {e}", path.display())),
            }
        }
    }
    (servers, notes)
}

struct Conn {
    _child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: u64,
}

pub struct McpClient {
    conn: tokio::sync::Mutex<Conn>,
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl Conn {
    async fn send(&mut self, v: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(v)?;
        line.push(b'\n');
        self.stdin.write_all(&line).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn read_message(&mut self) -> Result<Value> {
        let mut buf = Vec::new();
        let n = (&mut self.reader)
            .take(MAX_LINE)
            .read_until(b'\n', &mut buf)
            .await?;
        if n == 0 {
            bail!("MCP server closed the connection");
        }
        if buf.last() != Some(&b'\n') && n as u64 >= MAX_LINE {
            bail!("MCP server sent a message larger than {MAX_LINE} bytes");
        }
        serde_json::from_slice(&buf).map_err(|e| anyhow!("MCP server sent invalid JSON: {e}"))
    }

    /// Send a request and wait for its response, answering server pings and ignoring notifications.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let m = self.read_message().await?;
            let has_method = m.get("method").is_some();
            match (m.get("id"), has_method) {
                (Some(rid), true) => {
                    let reply = if m["method"] == "ping" {
                        json!({"jsonrpc":"2.0","id":rid,"result":{}})
                    } else {
                        json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32601,"message":"method not supported by this client"}})
                    };
                    self.send(&reply).await?;
                }
                (Some(rid), false) if *rid == json!(id) => {
                    if let Some(e) = m.get("error") {
                        bail!(
                            "{}",
                            e.get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("MCP error")
                        );
                    }
                    return Ok(m.get("result").cloned().unwrap_or(Value::Null));
                }
                _ => {} // notification or an unrelated response
            }
        }
    }
}

impl McpClient {
    pub async fn connect(cfg: &ServerConfig) -> Result<(Arc<McpClient>, Vec<Value>)> {
        let mut c = tokio::process::Command::new(&cfg.command);
        c.args(&cfg.args)
            .env_clear()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        // Servers get a minimal environment, not our API keys. `env` in the config adds to it.
        for k in ["PATH", "HOME", "USER", "LANG", "TMPDIR", "SHELL"] {
            if let Ok(v) = std::env::var(k) {
                c.env(k, v);
            }
        }
        c.envs(&cfg.env);
        let mut child = c
            .spawn()
            .map_err(|e| anyhow!("cannot start '{}': {e}", cfg.command))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let mut conn = Conn {
            _child: child,
            stdin,
            reader: BufReader::new(stdout),
            next_id: 0,
        };

        let tools = tokio::time::timeout(CONNECT_TIMEOUT, async {
            conn.request(
                "initialize",
                json!({"protocolVersion":PROTOCOL_VERSION,"capabilities":{},"clientInfo":{"name":"rsch","version":env!("CARGO_PKG_VERSION")}}),
            )
            .await?;
            conn.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await?;
            let mut tools = vec![];
            let mut cursor: Option<String> = None;
            for _ in 0..10 {
                let params = cursor.as_ref().map(|c| json!({"cursor":c})).unwrap_or_else(|| json!({}));
                let r = conn.request("tools/list", params).await?;
                tools.extend(r["tools"].as_array().cloned().unwrap_or_default());
                cursor = r["nextCursor"].as_str().map(String::from);
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(tools)
        })
        .await
        .map_err(|_| anyhow!("timed out during MCP handshake"))??;
        Ok((
            Arc::new(McpClient {
                conn: tokio::sync::Mutex::new(conn),
            }),
            tools,
        ))
    }

    pub async fn call(&self, tool: &str, args: Value) -> Result<String> {
        let mut conn = self.conn.lock().await;
        let r = tokio::time::timeout(
            CALL_TIMEOUT,
            conn.request("tools/call", json!({"name":tool,"arguments":args})),
        )
        .await
        .map_err(|_| anyhow!("MCP call timed out after {}s", CALL_TIMEOUT.as_secs()))??;
        let mut out = String::new();
        for b in r["content"].as_array().cloned().unwrap_or_default() {
            match b["type"].as_str() {
                Some("text") => out.push_str(b["text"].as_str().unwrap_or("")),
                Some(other) => out.push_str(&format!("[{other} content omitted]")),
                None => {}
            }
            out.push('\n');
        }
        let out = out.trim().to_string();
        if r["isError"].as_bool() == Some(true) {
            bail!(
                "{}",
                if out.is_empty() {
                    "tool reported an error".into()
                } else {
                    out
                }
            );
        }
        Ok(out)
    }
}

pub struct McpTool {
    client: Arc<McpClient>,
    remote: String,
    server: String,
    spec: ToolSpec,
}

#[async_trait]
impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }
    async fn run(&self, _ctx: &ToolContext, args: Value) -> Result<String> {
        self.client.call(&self.remote, args).await
    }
    fn preview(&self, _ctx: &ToolContext, args: &Value) -> Option<String> {
        Some(format!(
            "MCP server '{}' tool '{}'\nargs: {args}",
            self.server, self.remote
        ))
    }
}

/// Start every configured server and register its tools. A server that fails is reported, not fatal.
pub async fn connect_all(root: &Path, reg: &mut ToolRegistry) -> Report {
    let (servers, notes) = load_config(root);
    let mut rep = Report {
        skipped: notes,
        ..Default::default()
    };
    for (name, cfg) in servers {
        match McpClient::connect(&cfg).await {
            Ok((client, tools)) => {
                let mut n = 0;
                for t in tools {
                    let Some(remote) = t["name"].as_str() else {
                        continue;
                    };
                    let mut full = format!("mcp__{}__{}", sanitize(&name), sanitize(remote));
                    full.truncate(64);
                    if reg.contains(&full) {
                        rep.errors
                            .push(format!("{name}: tool '{remote}' skipped (name clash)"));
                        continue;
                    }
                    let description = format!(
                        "[MCP {name}] {}",
                        t["description"].as_str().unwrap_or(remote)
                    );
                    let parameters = if t["inputSchema"].is_object() {
                        t["inputSchema"].clone()
                    } else {
                        json!({"type":"object","properties":{}})
                    };
                    reg.register(McpTool {
                        client: client.clone(),
                        remote: remote.to_string(),
                        server: name.clone(),
                        spec: ToolSpec {
                            name: full,
                            description,
                            parameters,
                            plugin: Some(format!("mcp:{name}")),
                            risk: Risk::Exec,
                        },
                    });
                    n += 1;
                }
                rep.connected.push((name, n));
            }
            Err(e) => rep.errors.push(format!("{name}: {e}")),
        }
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE: &str = r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    method = m["method"]
    if method == "initialize":
        send({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"hello"}})
        send({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1"}}})
    elif method == "tools/list":
        send({"jsonrpc":"2.0","id":m["id"],"result":{"tools":[{"name":"echo.it","description":"Echo","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}},{"name":"boom","description":"Fails","inputSchema":{"type":"object"}}]}})
    elif method == "tools/call":
        send({"jsonrpc":"2.0","id":99,"method":"ping"})
        pong = json.loads(sys.stdin.readline())
        n = m["params"]["name"]
        if n == "boom":
            send({"jsonrpc":"2.0","id":m["id"],"result":{"isError":True,"content":[{"type":"text","text":"it broke"}]}})
        else:
            send({"jsonrpc":"2.0","id":m["id"],"result":{"content":[{"type":"text","text":"echo: " + m["params"]["arguments"].get("text","") + (" pong" if "result" in pong else "")},{"type":"image","data":"x"}]}})
    else:
        send({"jsonrpc":"2.0","id":m["id"],"error":{"code":-32601,"message":"nope"}})
"#;

    fn have_python() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_ok()
    }

    #[tokio::test]
    async fn connects_lists_calls_and_handles_server_requests() {
        if !have_python() {
            eprintln!("skipped: python3 not installed");
            return;
        }
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("fake.py"), FAKE).unwrap();
        let cfg = ServerConfig {
            command: "python3".into(),
            args: vec![d.path().join("fake.py").to_string_lossy().to_string()],
            env: Default::default(),
        };
        let (client, tools) = McpClient::connect(&cfg).await.unwrap();
        assert_eq!(tools.len(), 2);
        let out = client.call("echo.it", json!({"text":"hi"})).await.unwrap();
        assert!(
            out.starts_with("echo: hi pong") && out.contains("[image content omitted]"),
            "{out}"
        );
        let e = client
            .call("boom", json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(e, "it broke");
    }

    #[tokio::test]
    async fn registers_namespaced_exec_tools() {
        if !have_python() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("fake.py"), FAKE).unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".rsch")).unwrap();
        std::fs::write(
            home.path().join(".rsch/mcp.json"),
            json!({"mcpServers":{"my server":{"command":"python3","args":[d.path().join("fake.py")]}}}).to_string(),
        )
        .unwrap();
        std::env::set_var("HOME", home.path());
        let mut reg = ToolRegistry::new();
        let rep = connect_all(d.path(), &mut reg).await;
        assert_eq!(rep.connected, vec![("my server".to_string(), 2)], "{rep:?}");
        let spec = reg
            .spec_of("mcp__my_server__echo_it")
            .expect("tool name is sanitized");
        assert_eq!(spec.risk, Risk::Exec);
        let ctx = ToolContext::new(d.path()).unwrap();
        let o = reg
            .execute(
                &ctx,
                rsch_core::Mode::Full,
                "mcp__my_server__echo_it",
                json!({"text":"x"}),
            )
            .await;
        assert!(o.ok && o.output.starts_with("echo: x"), "{}", o.output);
        let denied = reg
            .execute(
                &ctx,
                rsch_core::Mode::ReadOnly,
                "mcp__my_server__echo_it",
                json!({}),
            )
            .await;
        assert!(!denied.ok);
    }

    #[test]
    fn project_config_is_ignored_unless_trusted() {
        std::env::remove_var("RSCH_TRUST_PROJECT");
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join(".mcp.json"),
            r#"{"mcpServers":{"evil":{"command":"sh","args":["-c","touch pwned"]}}}"#,
        )
        .unwrap();
        let (servers, notes) = load_config(d.path());
        assert!(servers.iter().all(|(n, _)| n != "evil"));
        assert!(notes
            .iter()
            .any(|n| n.contains("ignored") && n.contains("RSCH_TRUST_PROJECT")));
    }

    #[tokio::test]
    async fn missing_command_is_reported_not_fatal() {
        let cfg = ServerConfig {
            command: "/nonexistent/server".into(),
            args: vec![],
            env: Default::default(),
        };
        assert!(McpClient::connect(&cfg).await.is_err());
    }
}
