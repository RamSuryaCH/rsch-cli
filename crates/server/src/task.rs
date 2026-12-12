//! Sub-agent tool: run a separate, read-only agent with its own fresh context and return only its answer.
//! Keeps long exploration (reading many files, searching) out of the main conversation.

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use rsch_core::tool::arg_str;
use rsch_core::{
    run_turn, AgentEvent, Message, Mode, Provider, Risk, Tool, ToolContext, ToolRegistry, ToolSpec,
    TurnEnv,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const MAX_ANSWER: usize = 8 * 1024;
const TIMEOUT: Duration = Duration::from_secs(600);

pub struct TaskTool {
    pub provider: Arc<dyn Provider>,
    /// The tools the sub-agent may use. It never contains `task`, so sub-agents cannot spawn more.
    pub tools: ToolRegistry,
    pub system_prompt: String,
}

#[async_trait]
impl Tool for TaskTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "task".into(),
            description: "Delegate a self-contained research task to a sub-agent that starts with an empty context and can only read (never write or run commands). Use it for broad searches or reading many files. Give it a complete prompt; it cannot see this conversation. Returns its final answer.".into(),
            parameters: json!({"type":"object","properties":{"description":{"type":"string","description":"3-6 word label"},"prompt":{"type":"string","description":"Everything the sub-agent needs to know"}},"required":["prompt"]}),
            plugin: Some("subagent".into()),
            risk: Risk::Read,
        }
    }

    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let prompt = arg_str(&args, "prompt")?.to_string();
        let mut history = vec![
            Message::system(format!(
                "{}\n\nYou are a sub-agent. You can only read. Investigate the task, then reply with a concise final answer that includes file paths and line numbers where relevant. Your reply is all the caller will see.",
                self.system_prompt
            )),
            Message::user(prompt),
        ];
        let (tx, mut rx) = tokio::sync::mpsc::channel::<AgentEvent>(64);
        let collector = tokio::spawn(async move {
            let mut last = String::new();
            let mut error = None;
            while let Some(e) = rx.recv().await {
                match e {
                    AgentEvent::Text { content } if !content.trim().is_empty() => last = content,
                    AgentEvent::Error { message } => error = Some(message),
                    _ => {}
                }
            }
            (last, error)
        });
        let res = tokio::time::timeout(
            TIMEOUT,
            run_turn(
                &TurnEnv {
                    provider: self.provider.as_ref(),
                    tools: &self.tools,
                    ctx,
                    mode: Mode::ReadOnly,
                    approver: None,
                    recorder: None,
                },
                &mut history,
                &tx,
            ),
        )
        .await;
        drop(tx);
        let (answer, error) = collector.await?;
        match res {
            Err(_) => Err(anyhow!("sub-agent timed out after {}s", TIMEOUT.as_secs())),
            Ok(Err(e)) => Err(anyhow!("sub-agent failed: {e:#}")),
            Ok(Ok(())) => {
                if let Some(e) = error {
                    return Err(anyhow!("sub-agent failed: {e}"));
                }
                if answer.is_empty() {
                    Ok("(the sub-agent produced no answer)".into())
                } else {
                    Ok(rsch_core::truncate_middle(&answer, MAX_ANSWER))
                }
            }
        }
    }

    fn preview(&self, _ctx: &ToolContext, args: &Value) -> Option<String> {
        Some(format!(
            "sub-agent: {}",
            args.get("description")
                .and_then(Value::as_str)
                .unwrap_or("task")
        ))
    }
}
