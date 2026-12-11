//! The agent loop: ask the model, run tool calls under a permission mode, feed results back.

use crate::guard::{LoopGuard, Verdict};
use crate::provider::Provider;
use crate::tool::{Mode, ToolContext, ToolRegistry};
use crate::types::*;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::Sender;

pub const SYSTEM_PROMPT: &str = "You are RSCH, a coding assistant running in the user's terminal. \
Work inside the current workspace. Read code before changing it. Prefer small, verifiable steps and run the project's tests when you can. \
Tools may be denied by the permission mode; if so, tell the user what you need instead of retrying. Be brief.";

const MAX_STEPS: usize = 40;
const EVENT_OUTPUT_MAX: usize = 4096;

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

/// Run one user turn to completion. `history` must already end with the user message.
/// Returns early (without error) if the event receiver is dropped, which is how a client cancels.
pub async fn run_turn(
    provider: &dyn Provider,
    tools: &ToolRegistry,
    ctx: &ToolContext,
    mode: Mode,
    history: &mut Vec<Message>,
    tx: &Sender<AgentEvent>,
) -> Result<()> {
    let specs = tools.specs();
    let mut guard = LoopGuard::new();
    for _ in 0..MAX_STEPS {
        if tx.is_closed() {
            return Ok(());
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
            let outcome = tools
                .execute(ctx, mode, &call.name, call.arguments.clone())
                .await;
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

    async fn collect(prompt: &str, mode: Mode) -> Vec<AgentEvent> {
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
        v
    }

    #[tokio::test]
    async fn plain_reply() {
        let ev = collect("hello", Mode::ReadOnly).await;
        assert!(ev
            .iter()
            .any(|e| matches!(e, AgentEvent::Text { content } if content == "hi")));
    }

    #[tokio::test]
    async fn tool_roundtrip() {
        let ev = collect(r#"tool:read_file {"path":"a.txt"}"#, Mode::ReadOnly).await;
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::ToolResult { ok: true, output, .. } if output.contains("hello"))));
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Text { content } if content.starts_with("mock: tool returned"))));
    }

    #[tokio::test]
    async fn denied_tool_is_reported_not_run() {
        let ev = collect(r#"tool:bash {"command":"touch pwned"}"#, Mode::ReadOnly).await;
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::ToolResult { ok: false, output, .. } if output.contains("permission denied"))));
    }
}
