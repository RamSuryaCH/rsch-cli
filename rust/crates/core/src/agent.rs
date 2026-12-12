//! The agent loop: ask the model, run tool calls under a permission mode, feed results back.

use crate::guard::{LoopGuard, Verdict};
use crate::provider::Provider;
use crate::tool::{denial, Decision, Mode, ToolContext, ToolRegistry};
use crate::types::*;
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::Sender;

pub const SYSTEM_PROMPT: &str = "You are RSCH, a coding assistant running in the user's terminal. \
Work inside the current workspace. Read code before changing it. Prefer small, verifiable steps and run the project's tests when you can. \
Tools may be denied by the permission mode or by the user; if so, tell the user what you need instead of retrying. Be brief.";

const MAX_STEPS: usize = 40;
const EVENT_OUTPUT_MAX: usize = 4096;
/// Default size, in bytes of text, at which old tool output starts being shortened (about 75k tokens).
const DEFAULT_CONTEXT_BYTES: usize = 300_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Text {
        content: String,
    },
    ToolCall {
        name: String,
        args: Value,
    },
    ToolResult {
        name: String,
        ok: bool,
        output: String,
    },
    /// The agent wants to run a tool that needs the user's approval.
    Approval {
        id: String,
        name: String,
        args: Value,
        preview: Option<String>,
    },
    Usage {
        prompt_tokens: u64,
        completion_tokens: u64,
    },
    Notice {
        message: String,
    },
    Done,
    Error {
        message: String,
    },
}

#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub id: String,
    pub name: String,
    pub args: Value,
    pub preview: Option<String>,
}

/// Decides approval requests. The implementation must emit the `Approval` event itself, after it can
/// receive the answer, so a fast client cannot answer before anyone is listening. It must return
/// `false` if the user declines, the turn is cancelled, or no answer arrives in time.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, req: ApprovalRequest, events: &Sender<AgentEvent>) -> bool;
}

fn context_budget() -> usize {
    std::env::var("RSCH_CONTEXT_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CONTEXT_BYTES)
}

/// Run one user turn to completion. `history` must already end with the user message.
/// Returns early (without error) if the event receiver is dropped, which is how a client cancels.
pub async fn run_turn(
    provider: &dyn Provider,
    tools: &ToolRegistry,
    ctx: &ToolContext,
    mode: Mode,
    approver: Option<&dyn Approver>,
    history: &mut Vec<Message>,
    tx: &Sender<AgentEvent>,
) -> Result<()> {
    let specs = tools.specs();
    let mut guard = LoopGuard::new();
    let budget = context_budget();
    for _ in 0..MAX_STEPS {
        if tx.is_closed() {
            return Ok(());
        }
        let shrunk = crate::compact::compact(history, budget);
        if shrunk > 0 {
            let _ = tx
                .send(AgentEvent::Notice {
                    message: format!("Context is large: shortened {shrunk} older tool outputs."),
                })
                .await;
        }
        let c = provider.complete(history, &specs).await?;
        let _ = tx
            .send(AgentEvent::Usage {
                prompt_tokens: c.usage.prompt_tokens,
                completion_tokens: c.usage.completion_tokens,
            })
            .await;
        if !c.content.is_empty() {
            let _ = tx
                .send(AgentEvent::Text {
                    content: c.content.clone(),
                })
                .await;
        }
        history.push(Message::assistant(c.content, c.tool_calls.clone()));
        if c.tool_calls.is_empty() {
            return Ok(());
        }

        let (mut sigs, mut outs, mut oks) = (vec![], vec![], vec![]);
        let mut cancelled = false;
        for call in &c.tool_calls {
            // Every tool call needs a matching result, even when cancelled, or the history becomes invalid.
            if cancelled || tx.is_closed() {
                cancelled = true;
                history.push(Message::tool(&call.id, "cancelled by user"));
                continue;
            }
            let _ = tx
                .send(AgentEvent::ToolCall {
                    name: call.name.clone(),
                    args: call.arguments.clone(),
                })
                .await;
            let outcome = match tools.spec_of(&call.name) {
                None => crate::tool::ToolOutcome {
                    ok: false,
                    output: format!("unknown tool: {}", call.name),
                },
                Some(spec) => match mode.decide(spec.risk) {
                    Decision::Allow => {
                        tools
                            .execute_approved(ctx, &call.name, call.arguments.clone())
                            .await
                    }
                    Decision::Ask => {
                        let approved = match approver {
                            Some(a) => {
                                let req = ApprovalRequest {
                                    id: call.id.clone(),
                                    name: call.name.clone(),
                                    args: call.arguments.clone(),
                                    preview: tools.preview(ctx, &call.name, &call.arguments),
                                };
                                a.approve(req, tx).await
                            }
                            None => false,
                        };
                        if approved {
                            tools
                                .execute_approved(ctx, &call.name, call.arguments.clone())
                                .await
                        } else if approver.is_some() {
                            crate::tool::ToolOutcome {
                                ok: false,
                                output: "the user declined this action. Do not retry it; ask what they want instead.".into(),
                            }
                        } else {
                            crate::tool::ToolOutcome {
                                ok: false,
                                output: denial(&call.name, spec.risk, mode, Decision::Ask),
                            }
                        }
                    }
                    Decision::Deny => crate::tool::ToolOutcome {
                        ok: false,
                        output: denial(&call.name, spec.risk, mode, Decision::Deny),
                    },
                },
            };
            let shown = crate::truncate_middle(&outcome.output, EVENT_OUTPUT_MAX);
            let _ = tx
                .send(AgentEvent::ToolResult {
                    name: call.name.clone(),
                    ok: outcome.ok,
                    output: shown,
                })
                .await;
            sigs.push(format!("{}:{}", call.name, call.arguments));
            outs.push(outcome.output.clone());
            oks.push(outcome.ok);
            history.push(Message::tool(&call.id, outcome.output));
        }
        if cancelled {
            return Ok(());
        }
        match guard.record(&sigs, &outs, &oks) {
            Verdict::Ok => {}
            Verdict::Hint(h) => {
                let _ = tx.send(AgentEvent::Notice { message: h.clone() }).await;
                history.push(Message::user(h));
            }
            Verdict::Stop(m) => {
                let _ = tx.send(AgentEvent::Notice { message: m }).await;
                return Ok(());
            }
        }
    }
    let _ = tx
        .send(AgentEvent::Notice {
            message: format!("Stopped after {MAX_STEPS} steps."),
        })
        .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::register_builtin;
    use crate::provider::Mock;
    use tokio::sync::mpsc;

    struct Yes(bool);
    #[async_trait]
    impl Approver for Yes {
        async fn approve(&self, req: ApprovalRequest, events: &Sender<AgentEvent>) -> bool {
            let _ = events
                .send(AgentEvent::Approval {
                    id: req.id,
                    name: req.name,
                    args: req.args,
                    preview: req.preview,
                })
                .await;
            self.0
        }
    }

    async fn collect(
        prompt: &str,
        mode: Mode,
        approver: Option<&dyn Approver>,
    ) -> (Vec<AgentEvent>, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "hello\n").unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        let mut reg = ToolRegistry::new();
        register_builtin(&mut reg);
        let (tx, mut rx) = mpsc::channel(64);
        let mut hist = vec![Message::system(SYSTEM_PROMPT), Message::user(prompt)];
        run_turn(
            &Mock { reply: "hi".into() },
            &reg,
            &ctx,
            mode,
            approver,
            &mut hist,
            &tx,
        )
        .await
        .unwrap();
        drop(tx);
        let mut v = vec![];
        while let Some(e) = rx.recv().await {
            v.push(e);
        }
        (v, d)
    }

    #[tokio::test]
    async fn plain_reply() {
        let (ev, _d) = collect("hello", Mode::ReadOnly, None).await;
        assert!(ev
            .iter()
            .any(|e| matches!(e, AgentEvent::Text { content } if content == "hi")));
    }

    #[tokio::test]
    async fn tool_roundtrip() {
        let (ev, _d) = collect(r#"tool:read_file {"path":"a.txt"}"#, Mode::ReadOnly, None).await;
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::ToolResult { ok: true, output, .. } if output.contains("hello"))));
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Text { content } if content.starts_with("mock: tool returned"))));
    }

    #[tokio::test]
    async fn denied_tool_is_reported_not_run() {
        let (ev, d) = collect(
            r#"tool:write_file {"path":"x","content":"1"}"#,
            Mode::ReadOnly,
            None,
        )
        .await;
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::ToolResult { ok: false, output, .. } if output.contains("permission denied"))));
        assert!(!d.path().join("x").exists());
    }

    #[tokio::test]
    async fn approved_write_runs_with_preview() {
        let (ev, d) = collect(
            r#"tool:write_file {"path":"x.txt","content":"new\n"}"#,
            Mode::Ask,
            Some(&Yes(true)),
        )
        .await;
        assert!(ev.iter().any(
            |e| matches!(e, AgentEvent::Approval { preview: Some(p), .. } if p.contains("+new"))
        ));
        assert_eq!(
            std::fs::read_to_string(d.path().join("x.txt")).unwrap(),
            "new\n"
        );
    }

    #[tokio::test]
    async fn declined_write_does_not_run() {
        let (ev, d) = collect(
            r#"tool:write_file {"path":"x.txt","content":"new\n"}"#,
            Mode::Ask,
            Some(&Yes(false)),
        )
        .await;
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::ToolResult { ok: false, output, .. } if output.contains("declined"))));
        assert!(!d.path().join("x.txt").exists());
    }

    #[tokio::test]
    async fn ask_mode_without_approver_fails_closed() {
        let (_ev, d) = collect(r#"tool:bash {"command":"touch pwned"}"#, Mode::Ask, None).await;
        assert!(!d.path().join("pwned").exists());
    }

    #[tokio::test]
    async fn workspace_write_asks_before_exec_but_not_before_write() {
        let (ev, d) = collect(
            r#"tool:write_file {"path":"w.txt","content":"1"}"#,
            Mode::WorkspaceWrite,
            Some(&Yes(false)),
        )
        .await;
        assert!(!ev.iter().any(|e| matches!(e, AgentEvent::Approval { .. })));
        assert!(d.path().join("w.txt").exists());
        let (ev, _d) = collect(
            r#"tool:bash {"command":"true"}"#,
            Mode::WorkspaceWrite,
            Some(&Yes(false)),
        )
        .await;
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Approval { .. })));
    }
}
