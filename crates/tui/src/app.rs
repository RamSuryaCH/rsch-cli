use crate::ui;
use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;
use rsch_core::{AgentEvent, Mode};
use rsch_server::client::Client;
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::JoinHandle;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Banner,
    User,
    Assistant,
    ToolCall,
    ToolOk,
    ToolErr,
    Notice,
    Error,
}

pub struct Entry {
    pub kind: Kind,
    pub text: String,
}

pub struct Approval {
    /// Set when this dialog is a checkpoint restore, not a tool call: the checkpoint id.
    pub rewind: Option<String>,
    pub id: String,
    pub name: String,
    pub args: String,
    pub preview: Option<String>,
}

pub struct App {
    /// Session ids from the last `/resume` listing, so `/resume 2` means the second one.
    pub listing: Vec<String>,
    /// Checkpoint ids from the last `/rewind` listing.
    pub rewind_listing: Vec<String>,
    pub approval: Option<Approval>,
    pub entries: Vec<Entry>,
    pub input: String,
    pub busy: bool,
    pub mode: Mode,
    pub scroll: usize,
    pub tick: usize,
    pub provider: String,
    pub workspace: String,
    pub last_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub quit: bool,
    pub history: Vec<String>,
    pub hist_pos: Option<usize>,
}

enum AppEvent {
    Term(Event),
    Tick,
    Agent(AgentEvent),
    TurnEnded,
}

impl App {
    pub fn push(&mut self, kind: Kind, text: impl Into<String>) {
        self.entries.push(Entry {
            kind,
            text: text.into(),
        });
        self.scroll = 0;
    }
}

const HELP: &str =
    "Enter send · Ctrl+C cancel/quit · Ctrl+D quit · PgUp/PgDn scroll · ↑/↓ history\n\
/mode ro|ask|write|full  set permissions (shown in the header)\n                     ro: reads only · ask: approve each change · write: edits auto, commands ask · full: no prompts\n\
/tools               list tools and plugins\n\
/status              provider, sandbox, MCP servers and notes\n\
/resume [n|id]       list saved sessions, or continue one\n\
/rewind [n]          list file checkpoints, or restore one (shows a diff first)\n\
/new                 start a fresh session\n\
/clear               clear the screen\n\
/exit                quit";

pub async fn run(client: Client, resume: Option<String>) -> Result<()> {
    let info = client.info().await?;
    let provider = info["provider"].as_str().unwrap_or("none").to_string();
    let mut app = App {
        listing: vec![],
        rewind_listing: vec![],
        approval: None,
        entries: vec![],
        input: String::new(),
        busy: false,
        mode: Mode::Ask,
        scroll: 0,
        tick: 0,
        provider,
        workspace: info["workspace"].as_str().unwrap_or("").to_string(),
        last_prompt_tokens: 0,
        total_completion_tokens: 0,
        quit: false,
        history: vec![],
        hist_pos: None,
    };
    app.push(
        Kind::Banner,
        format!(
            "RSCH {}  ·  type a request, or /help",
            info["version"].as_str().unwrap_or("")
        ),
    );
    match info["provider_error"].as_str() {
        Some(e) => app.push(Kind::Error, format!("No model provider: {e}\nTools still work: try /tools")),
        None => app.push(Kind::Notice, "Ask mode: reads run freely; you approve every file change and command (y/n). /mode ro locks it to read-only, /mode full approves everything."),
    }
    for n in info["notes"].as_array().into_iter().flatten().take(4) {
        app.push(Kind::Notice, n.as_str().unwrap_or("").to_string());
    }
    let mut terminal = ratatui::init();
    let res = event_loop(&mut terminal, &client, &mut app, resume).await;
    ratatui::restore();
    res
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    client: &Client,
    app: &mut App,
    resume: Option<String>,
) -> Result<()> {
    let (tx, mut rx) = unbounded_channel::<AppEvent>();
    let key_tx = tx.clone();
    std::thread::spawn(move || loop {
        let msg = if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(e) => AppEvent::Term(e),
                Err(_) => break,
            }
        } else {
            AppEvent::Tick
        };
        if key_tx.send(msg).is_err() {
            break;
        }
    });

    let mut session = match resume {
        Some(id) => match load_transcript(app, client, &id).await {
            Ok(()) => id,
            Err(e) => {
                app.push(Kind::Error, format!("cannot resume: {e:#}"));
                client.create_session().await?
            }
        },
        None => client.create_session().await?,
    };
    let mut task: Option<JoinHandle<()>> = None;
    terminal.draw(|f| ui::draw(f, app))?;
    while let Some(ev) = rx.recv().await {
        match ev {
            AppEvent::Tick => app.tick = app.tick.wrapping_add(1),
            AppEvent::Agent(a) => apply_agent_event(app, a),
            AppEvent::TurnEnded => {
                app.busy = false;
                task = None;
            }
            AppEvent::Term(Event::Key(k)) if k.kind == KeyEventKind::Press => {
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                if let Some(a) = app.approval.take() {
                    let answer = match k.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => Some(true),
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(false),
                        KeyCode::Char('c') if ctrl => Some(false),
                        _ => None,
                    };
                    match answer {
                        None => app.approval = Some(a), // ignore other keys while a decision is pending
                        Some(yes) => {
                            app.push(
                                Kind::Notice,
                                format!(
                                    "{} {}",
                                    if yes { "Approved:" } else { "Declined:" },
                                    a.name
                                ),
                            );
                            let (c, sid, t2) = (client.clone(), session.clone(), tx.clone());
                            tokio::spawn(async move {
                                match a.rewind {
                                    Some(cid) if yes => {
                                        let msg = match c.restore_checkpoint(&cid, true).await {
                                            Ok(r) => format!(
                                                "Rewound: {} restored, {} removed. To undo this, run: /rewind then pick the newest 'undo-' entry ({}).",
                                                r["restored"].as_array().map_or(0, |v| v.len()),
                                                r["deleted"].as_array().map_or(0, |v| v.len()),
                                                r["undo_id"].as_str().unwrap_or("none"),
                                            ),
                                            Err(e) => format!("Rewind failed: {e:#}"),
                                        };
                                        let _ = t2.send(AppEvent::Agent(AgentEvent::Notice {
                                            message: msg,
                                        }));
                                    }
                                    Some(_) => {}
                                    None => {
                                        let _ = c.answer_approval(&sid, &a.id, yes).await;
                                    }
                                }
                            });
                        }
                    }
                    if !(ctrl && matches!(k.code, KeyCode::Char('c'))) {
                        terminal.draw(|f| ui::draw(f, app))?;
                        continue;
                    }
                }
                match k.code {
                    KeyCode::Char('c') if ctrl => {
                        if app.busy {
                            if let Some(t) = task.take() {
                                t.abort();
                            }
                            app.busy = false;
                            app.push(Kind::Notice, "Interrupted.");
                        } else if !app.input.is_empty() {
                            app.input.clear();
                        } else {
                            app.quit = true;
                        }
                    }
                    KeyCode::Char('d') if ctrl => app.quit = true,
                    KeyCode::Char('u') if ctrl => app.input.clear(),
                    KeyCode::Char(c) if !ctrl => {
                        app.input.push(c);
                        app.hist_pos = None;
                    }
                    KeyCode::Backspace => {
                        app.input.pop();
                    }
                    KeyCode::Esc => app.input.clear(),
                    KeyCode::PageUp => app.scroll = app.scroll.saturating_add(10),
                    KeyCode::PageDown => app.scroll = app.scroll.saturating_sub(10),
                    KeyCode::Up => history_step(app, true),
                    KeyCode::Down => history_step(app, false),
                    KeyCode::Enter => {
                        let line = std::mem::take(&mut app.input);
                        let line = line.trim().to_string();
                        if line.is_empty() {
                            continue;
                        }
                        if app.history.last() != Some(&line) {
                            app.history.push(line.clone());
                        }
                        app.hist_pos = None;
                        if let Some(cmd) = line.strip_prefix('/') {
                            if let Some(new_session) = slash(app, client, &tx, cmd).await {
                                session = new_session;
                            }
                        } else if app.busy {
                            app.push(
                                Kind::Notice,
                                "Still working. Press Ctrl+C to interrupt first.",
                            );
                        } else {
                            app.push(Kind::User, line.clone());
                            app.busy = true;
                            task = Some(spawn_turn(
                                client.clone(),
                                session.clone(),
                                line,
                                app.mode,
                                tx.clone(),
                            ));
                        }
                    }
                    _ => {}
                }
            }
            AppEvent::Term(_) => {}
        }
        if app.quit {
            break;
        }
        terminal.draw(|f| ui::draw(f, app))?;
    }
    if let Some(t) = task {
        t.abort();
    }
    Ok(())
}

fn history_step(app: &mut App, up: bool) {
    if app.history.is_empty() {
        return;
    }
    let n = app.history.len();
    let pos = match (app.hist_pos, up) {
        (None, true) => n - 1,
        (Some(p), true) => p.saturating_sub(1),
        (Some(p), false) if p + 1 < n => p + 1,
        (Some(_), false) => {
            app.hist_pos = None;
            app.input.clear();
            return;
        }
        (None, false) => return,
    };
    app.hist_pos = Some(pos);
    app.input = app.history[pos].clone();
}

fn spawn_turn(
    client: Client,
    session: String,
    text: String,
    mode: Mode,
    tx: UnboundedSender<AppEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let t2 = tx.clone();
        let r = client
            .stream_message(&session, &text, mode, move |e| {
                t2.send(AppEvent::Agent(e)).is_ok()
            })
            .await;
        if let Err(e) = r {
            let _ = tx.send(AppEvent::Agent(AgentEvent::Error {
                message: format!("{e:#}"),
            }));
        }
        let _ = tx.send(AppEvent::TurnEnded);
    })
}

fn apply_agent_event(app: &mut App, ev: AgentEvent) {
    match ev {
        AgentEvent::Text { content } => app.push(Kind::Assistant, content),
        AgentEvent::ToolCall { name, args } => {
            let a = args.to_string();
            let a = if a.chars().count() > 160 {
                format!("{}…", a.chars().take(160).collect::<String>())
            } else {
                a
            };
            app.push(Kind::ToolCall, format!("{name} {a}"));
        }
        AgentEvent::ToolResult { ok, output, name } => {
            let lines: Vec<&str> = output.lines().collect();
            let mut shown = lines.iter().take(8).copied().collect::<Vec<_>>().join("\n");
            if lines.len() > 8 {
                shown.push_str(&format!("\n… {} more lines", lines.len() - 8));
            }
            app.push(
                if ok { Kind::ToolOk } else { Kind::ToolErr },
                format!("{name}: {shown}"),
            );
        }
        AgentEvent::Usage {
            prompt_tokens,
            completion_tokens,
        } => {
            app.last_prompt_tokens = prompt_tokens;
            app.total_completion_tokens += completion_tokens;
        }
        AgentEvent::Approval {
            id,
            name,
            args,
            preview,
        } => {
            app.approval = Some(Approval {
                rewind: None,
                id,
                name,
                args: args.to_string(),
                preview,
            });
        }
        AgentEvent::Notice { message } => app.push(Kind::Notice, message),
        AgentEvent::Error { message } => app.push(Kind::Error, message),
        AgentEvent::Done => {}
    }
}

/// Returns a new session id if the command replaced the session.
async fn slash(
    app: &mut App,
    client: &Client,
    tx: &UnboundedSender<AppEvent>,
    cmd: &str,
) -> Option<String> {
    let mut parts = cmd.split_whitespace();
    match parts.next().unwrap_or("") {
        "exit" | "quit" | "q" => app.quit = true,
        "help" | "?" => app.push(Kind::Notice, HELP),
        "clear" => app.entries.clear(),
        "mode" => match parts.next().and_then(Mode::parse) {
            Some(m) => {
                app.mode = m;
                app.push(Kind::Notice, format!("Mode: {}", m.as_str()));
            }
            None => app.push(Kind::Error, "usage: /mode ro | ask | write | full"),
        },
        "tools" => {
            let (c, t) = (client.clone(), tx.clone());
            tokio::spawn(async move {
                let msg = match c.tools().await {
                    Ok(v) => v["tools"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|t| {
                                    format!(
                                        "{:<13} {:<6} {}{}",
                                        t["name"].as_str().unwrap_or(""),
                                        t["risk"].as_str().unwrap_or(""),
                                        t["plugin"]
                                            .as_str()
                                            .map(|p| format!("[{p}] "))
                                            .unwrap_or_default(),
                                        t["description"]
                                            .as_str()
                                            .unwrap_or("")
                                            .chars()
                                            .take(70)
                                            .collect::<String>()
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default(),
                    Err(e) => format!("{e:#}"),
                };
                let _ = t.send(AppEvent::Agent(AgentEvent::Notice { message: msg }));
            });
        }
        "status" => {
            match client.info().await {
                Ok(i) => {
                    let mcp: Vec<String> = i["mcp"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|m| {
                            format!(
                                "{} ({} tools)",
                                m["server"].as_str().unwrap_or("?"),
                                m["tools"]
                            )
                        })
                        .collect();
                    let mut t =
                        format!(
                    "provider   {}\nworkspace  {}\nbash       {}\nmcp        {}\nsessions   {}",
                    i["provider"].as_str().unwrap_or("none"),
                    i["workspace"].as_str().unwrap_or(""),
                    i["bash_sandbox"].as_str().unwrap_or(""),
                    if mcp.is_empty() { "none".into() } else { mcp.join(", ") },
                    i["sessions_dir"].as_str().unwrap_or("not saved"),
                );
                    for n in i["notes"].as_array().into_iter().flatten() {
                        t.push_str(&format!("\nnote       {}", n.as_str().unwrap_or("")));
                    }
                    app.push(Kind::Notice, t);
                }
                Err(e) => app.push(Kind::Error, format!("{e:#}")),
            }
        }
        "resume" | "sessions" => match parts.next() {
            None => match client.list_sessions().await {
                Ok(list) if list.is_empty() => {
                    app.push(Kind::Notice, "No saved sessions for this workspace yet.")
                }
                Ok(list) => {
                    app.listing = list
                        .iter()
                        .filter_map(|s| s["id"].as_str().map(String::from))
                        .collect();
                    let now = rsch_core::store::now();
                    let lines: Vec<String> = list
                        .iter()
                        .enumerate()
                        .map(|(i, s)| {
                            format!(
                                "{:>2}  {:<9} {:>3} msgs  {}",
                                i + 1,
                                ago(now.saturating_sub(s["updated"].as_u64().unwrap_or(0))),
                                s["messages"],
                                s["title"].as_str().unwrap_or("")
                            )
                        })
                        .collect();
                    app.push(
                        Kind::Notice,
                        format!("{}\n/resume <number> to continue one", lines.join("\n")),
                    );
                }
                Err(e) => app.push(Kind::Error, format!("{e:#}")),
            },
            Some(arg) => {
                let id = match arg.parse::<usize>() {
                    Ok(n) if n >= 1 => app.listing.get(n - 1).cloned(),
                    _ => Some(arg.to_string()),
                };
                match id {
                    None => app.push(
                        Kind::Error,
                        "run /resume first to list sessions, then /resume <number>",
                    ),
                    Some(id) => {
                        app.entries.clear();
                        match load_transcript(app, client, &id).await {
                            Ok(()) => {
                                app.push(
                                    Kind::Notice,
                                    "Resumed. Your next message continues this conversation.",
                                );
                                return Some(id);
                            }
                            Err(e) => app.push(Kind::Error, format!("cannot resume: {e:#}")),
                        }
                    }
                }
            }
        },
        "rewind" | "undo" => match parts.next() {
            None => match client.list_checkpoints(None).await {
                Ok(list) if list.is_empty() => app.push(Kind::Notice, "No checkpoints yet. One is saved automatically before the agent edits or writes a file."),
                Ok(list) => {
                    app.rewind_listing = list.iter().filter_map(|c| c["id"].as_str().map(String::from)).collect();
                    let now = rsch_core::store::now();
                    let lines: Vec<String> = list
                        .iter()
                        .take(15)
                        .enumerate()
                        .map(|(i, c)| {
                            let files: Vec<&str> = c["files"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).take(3).collect();
                            let label = match c["turn"].as_u64() {
                                Some(t) => format!("turn {t}"),
                                None => c["id"].as_str().unwrap_or("").chars().take(24).collect(),
                            };
                            format!("{:>2}  {:<9} {:<26} {}", i + 1, ago(now.saturating_sub(c["created"].as_u64().unwrap_or(0))), label, files.join(", "))
                        })
                        .collect();
                    app.push(Kind::Notice, format!("{}\n/rewind <number> shows what would change", lines.join("\n")));
                }
                Err(e) => app.push(Kind::Error, format!("{e:#}")),
            },
            Some(arg) => {
                let id = match arg.parse::<usize>() {
                    Ok(n) if n >= 1 => app.rewind_listing.get(n - 1).cloned(),
                    _ => Some(arg.to_string()),
                };
                match id {
                    None => app.push(Kind::Error, "run /rewind first to list checkpoints, then /rewind <number>"),
                    Some(id) => match client.checkpoint_plan(&id).await {
                        Ok(plan) => {
                            let changes = plan["items"].as_array().into_iter().flatten().filter(|i| i["action"] != "unchanged").count();
                            if changes == 0 {
                                app.push(Kind::Notice, "Nothing to restore: the files already match this checkpoint.");
                            } else {
                                let mut preview = format!("{changes} file(s) will change. A copy of the current state is saved first, so this can be undone.\n");
                                if let Some(u) = plan["uncommitted"].as_array().filter(|u| !u.is_empty()) {
                                    preview.push_str(&format!("Uncommitted Git changes that would be overwritten: {}\n", u.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")));
                                }
                                preview.push('\n');
                                preview.push_str(plan["diff"].as_str().unwrap_or(""));
                                app.approval = Some(Approval { rewind: Some(id.clone()), id, name: "rewind".into(), args: String::new(), preview: Some(preview) });
                            }
                        }
                        Err(e) => app.push(Kind::Error, format!("{e:#}")),
                    },
                }
            }
        },
        "new" => match client.create_session().await {
            Ok(id) => {
                app.entries.clear();
                app.push(Kind::Notice, "New session.");
                return Some(id);
            }
            Err(e) => app.push(Kind::Error, format!("{e:#}")),
        },
        other => app.push(Kind::Error, format!("unknown command /{other}. Try /help")),
    }
    None
}

fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

/// Fetch a saved session and show its messages as the transcript.
async fn load_transcript(app: &mut App, client: &Client, id: &str) -> Result<()> {
    let s = client.get_session(id).await?;
    for m in s["messages"].as_array().into_iter().flatten() {
        let text = m["content"].as_str().unwrap_or("").to_string();
        match m["role"].as_str() {
            Some("user") => app.push(Kind::User, text),
            Some("assistant") => {
                if !text.is_empty() {
                    app.push(Kind::Assistant, text);
                }
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    app.push(
                        Kind::ToolCall,
                        format!("{} {}", c["name"].as_str().unwrap_or(""), c["arguments"]),
                    );
                }
            }
            Some("tool") => {
                let first: Vec<&str> = text.lines().take(3).collect();
                app.push(Kind::ToolOk, first.join("\n"));
            }
            _ => {}
        }
    }
    Ok(())
}
