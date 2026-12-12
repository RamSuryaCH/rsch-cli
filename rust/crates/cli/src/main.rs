//! `rsch`: with no arguments, opens the interactive UI. Subcommands are scriptable.
//! Everything goes through the REST API (an embedded loopback server unless you run `rsch serve`).

use anyhow::{anyhow, bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use rsch_core::{AgentEvent, Mode};
use rsch_server::{client::Client, start_embedded};
use serde_json::{json, Value};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "rsch",
    version,
    about = "RSCH: a terminal coding agent with a REST API and built-in plugins"
)]
struct Cli {
    /// Workspace root (default: current directory)
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    /// Permission mode for tool use
    #[arg(long, global = true, value_enum, default_value = "read-only")]
    mode: ModeArg,
    /// Reopen the most recent saved session in the UI
    #[arg(short = 'c', long = "continue")]
    resume_last: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    ReadOnly,
    /// Ask before every write or command (declined automatically by `exec`, which has nobody to ask)
    Ask,
    WorkspaceWrite,
    Full,
}

impl From<ModeArg> for Mode {
    fn from(m: ModeArg) -> Mode {
        match m {
            ModeArg::ReadOnly => Mode::ReadOnly,
            ModeArg::Ask => Mode::Ask,
            ModeArg::WorkspaceWrite => Mode::WorkspaceWrite,
            ModeArg::Full => Mode::Full,
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one prompt non-interactively (reads stdin if no prompt is given)
    Exec {
        prompt: Vec<String>,
        /// Emit one JSON event per line
        #[arg(long)]
        json: bool,
    },
    /// Run the REST API server
    Serve {
        #[arg(long, default_value = "127.0.0.1:7878")]
        addr: String,
    },
    /// List tools and plugins
    Tools,
    /// Run any tool directly: rsch run <tool> '<json args>'
    Run { name: String, args: Option<String> },
    /// Code knowledge graph: summary | query <symbol> | deps <file> | path <from> <to> | dot
    Graph { action: String, rest: Vec<String> },
    /// Reverse-engineering helper: inspect | strings | asar_list <path>
    Rea { action: String, path: String },
    /// List saved sessions, or delete one with `rsch sessions delete <id>`
    Sessions {
        action: Option<String>,
        id: Option<String>,
    },
    /// Show MCP servers that are connected and any config problems
    Mcp,
    /// List skills (built-in, user and project) and any that failed validation
    Skills,
    /// Show provider, workspace and server status
    Doctor,
    /// Print the OpenAPI document of the REST API
    Openapi,
}

#[tokio::main]
async fn main() {
    if let Err(e) = real_main().await {
        eprintln!("rsch: {e:#}");
        std::process::exit(1);
    }
}

async fn real_main() -> Result<()> {
    let cli = Cli::parse();
    let root = match cli.root {
        Some(r) => r,
        None => std::env::current_dir()?,
    };
    let mode: Mode = cli.mode.into();

    match cli.cmd {
        None => {
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                bail!("the interactive UI needs a terminal. Use `rsch exec <prompt>` in scripts, or `rsch --help`");
            }
            let (client, _s, _h) = start_embedded(&root).await?;
            let resume = if cli.resume_last {
                client
                    .list_sessions()
                    .await?
                    .first()
                    .and_then(|s| s["id"].as_str().map(String::from))
            } else {
                None
            };
            rsch_tui::run(client, resume).await
        }
        Some(Cmd::Serve { addr }) => {
            let token = std::env::var("RSCH_SERVER_TOKEN")
                .ok()
                .filter(|t| !t.is_empty());
            let generated = token.is_none();
            let state = rsch_server::AppState::new(&root, token).await?;
            let tok = state.token().to_string();
            let (bound, handle) =
                rsch_server::serve(state, addr.parse().map_err(|e| anyhow!("bad --addr: {e}"))?)
                    .await?;
            eprintln!("rsch API listening on http://{bound}  (spec: /v1/openapi.json)");
            if generated {
                eprintln!("bearer token: {tok}");
            }
            handle.await?;
            Ok(())
        }
        Some(Cmd::Openapi) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&rsch_server::openapi_spec())?
            );
            Ok(())
        }
        Some(Cmd::Exec { prompt, json }) => {
            let mut text = prompt.join(" ");
            if text.trim().is_empty() {
                std::io::stdin().read_to_string(&mut text)?;
            }
            if text.trim().is_empty() {
                bail!("no prompt given");
            }
            let (client, _s, _h) = start_embedded(&root).await?;
            let sid = client.create_session().await?;
            let mut failed: Option<String> = None;
            let answerer = client.clone();
            client
                .stream_message(&sid, &text, mode, |ev| {
                    if let AgentEvent::Approval { id, name, .. } = &ev {
                        // exec is non-interactive: decline anything that needs approval (fail closed).
                        eprintln!("[declined] {name} needs approval; use --mode full to allow it unattended");
                        let (c, sid, id) = (answerer.clone(), sid.clone(), id.clone());
                        tokio::spawn(async move {
                            let _ = c.answer_approval(&sid, &id, false).await;
                        });
                    }
                    if json {
                        println!("{}", serde_json::to_string(&ev).unwrap_or_default());
                    } else {
                        match &ev {
                            AgentEvent::Text { content } => println!("{content}"),
                            AgentEvent::ToolCall { name, args } => {
                                eprintln!("[tool] {name} {args}")
                            }
                            AgentEvent::ToolResult { name, ok, .. } => {
                                eprintln!("[tool] {name} {}", if *ok { "ok" } else { "failed" })
                            }
                            AgentEvent::Notice { message } => eprintln!("[notice] {message}"),
                            AgentEvent::Error { message } => eprintln!("[error] {message}"),
                            _ => {}
                        }
                    }
                    if let AgentEvent::Error { message } = ev {
                        failed = Some(message);
                    }
                    let _ = std::io::stdout().flush();
                    true
                })
                .await?;
            match failed {
                Some(m) => Err(anyhow!(m)),
                None => Ok(()),
            }
        }
        Some(Cmd::Tools) => {
            let (client, _s, _h) = start_embedded(&root).await?;
            for t in client.tools().await?["tools"]
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                println!(
                    "{:<13} {:<6} {:<10} {}",
                    t["name"].as_str().unwrap_or(""),
                    t["risk"].as_str().unwrap_or(""),
                    t["plugin"].as_str().unwrap_or("-"),
                    t["description"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(80)
                        .collect::<String>()
                );
            }
            Ok(())
        }
        Some(Cmd::Run { name, args }) => {
            let args: Value = match args {
                Some(a) => {
                    serde_json::from_str(&a).map_err(|e| anyhow!("args must be JSON: {e}"))?
                }
                None => json!({}),
            };
            run_tool(&root, &name, args, mode).await
        }
        Some(Cmd::Graph { action, rest }) => {
            let a = |i: usize, what: &str| {
                rest.get(i)
                    .cloned()
                    .ok_or_else(|| anyhow!("graph {action} needs <{what}>"))
            };
            let args = match action.as_str() {
                "summary" | "dot" => json!({"action":action}),
                "query" => json!({"action":action,"symbol":a(0,"symbol")?}),
                "deps" => json!({"action":action,"file":a(0,"file")?}),
                "path" => json!({"action":action,"from":a(0,"from")?,"to":a(1,"to")?}),
                _ => bail!("unknown graph action; use summary, query, deps, path or dot"),
            };
            run_tool(&root, "graph", args, Mode::ReadOnly).await
        }
        Some(Cmd::Rea { action, path }) => {
            run_tool(
                &root,
                "rea",
                json!({"action":action,"path":path}),
                Mode::ReadOnly,
            )
            .await
        }
        Some(Cmd::Sessions { action, id }) => {
            let (client, _s, _h) = start_embedded(&root).await?;
            match (action.as_deref(), id) {
                (None, _) | (Some("list"), _) => {
                    for s in client.list_sessions().await? {
                        println!(
                            "{}  {:>3} msgs  {}",
                            s["id"].as_str().unwrap_or(""),
                            s["messages"],
                            s["title"].as_str().unwrap_or("")
                        );
                    }
                    Ok(())
                }
                (Some("delete"), Some(id)) => {
                    client.delete_session(&id).await?;
                    println!("deleted {id}");
                    Ok(())
                }
                _ => bail!("usage: rsch sessions [list] | rsch sessions delete <id>"),
            }
        }
        Some(Cmd::Mcp) => {
            let (client, _s, _h) = start_embedded(&root).await?;
            let info = client.info().await?;
            let mcp = info["mcp"].as_array().cloned().unwrap_or_default();
            if mcp.is_empty() {
                println!("no MCP servers connected (config: ~/.rsch/mcp.json)");
            }
            for m in mcp {
                println!(
                    "{:<16} {} tools",
                    m["server"].as_str().unwrap_or(""),
                    m["tools"]
                );
            }
            for n in info["notes"].as_array().cloned().unwrap_or_default() {
                let n = n.as_str().unwrap_or("");
                if n.contains("MCP") || n.contains("mcp") {
                    eprintln!("note: {n}");
                }
            }
            Ok(())
        }
        Some(Cmd::Skills) => {
            let (skills, problems) = rsch_core::skills::discover(&root);
            for s in &skills {
                println!(
                    "{:<16} {:<9} {}",
                    s.name,
                    s.source,
                    s.description.chars().take(90).collect::<String>()
                );
            }
            for p in &problems {
                eprintln!("invalid skill: {p}");
            }
            Ok(())
        }
        Some(Cmd::Doctor) => {
            let (client, state, _h) = start_embedded(&root).await?;
            let info = client.info().await?;
            println!("version    {}", info["version"].as_str().unwrap_or(""));
            println!("workspace  {}", info["workspace"].as_str().unwrap_or(""));
            println!("tools      {}", info["tools"]);
            println!("bash       {}", info["bash_sandbox"].as_str().unwrap_or(""));
            println!(
                "sessions   {}",
                info["sessions_dir"].as_str().unwrap_or("not saved")
            );
            for n in info["notes"].as_array().cloned().unwrap_or_default() {
                println!("note       {}", n.as_str().unwrap_or(""));
            }
            match (&info["provider"], &state.provider_error) {
                (Value::String(p), _) => println!("provider   ok: {p}"),
                (_, Some(e)) => {
                    println!("provider   MISSING: {e}");
                    std::process::exit(2);
                }
                _ => println!("provider   unknown"),
            }
            Ok(())
        }
    }
}

async fn run_tool(root: &std::path::Path, name: &str, args: Value, mode: Mode) -> Result<()> {
    let (client, _s, _h): (Client, _, _) = start_embedded(root).await?;
    let r = client.run_tool(name, args, mode).await?;
    let out = r["output"].as_str().unwrap_or("");
    if r["ok"].as_bool() == Some(true) {
        println!("{out}");
        Ok(())
    } else {
        Err(anyhow!("{out}"))
    }
}
