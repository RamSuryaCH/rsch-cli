//! Model providers. One OpenAI-compatible client covers OpenAI, Ollama, LM Studio, vLLM,
//! OpenRouter, Groq and anything else that speaks `/chat/completions`. A mock provider
//! makes the agent loop testable offline.

use crate::types::*;
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::time::Duration;

#[async_trait]
pub trait Provider: Send + Sync {
    /// Human-readable description, e.g. `local (http://localhost:11434/v1) llama3`.
    fn label(&self) -> String;
    async fn complete(&self, messages: &[Message], tools: &[ToolSpec]) -> Result<Completion>;
}

pub struct OpenAiCompat {
    http: reqwest::Client,
    base: String,
    key: Option<String>,
    model: String,
    kind: String,
}

impl OpenAiCompat {
    pub fn new(kind: &str, base: &str, key: Option<String>, model: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').into(),
            key,
            model: model.into(),
            kind: kind.into(),
        })
    }
}

fn to_wire(m: &Message) -> Value {
    match m.role {
        Role::Tool => json!({"role":"tool","tool_call_id":m.tool_call_id,"content":m.content}),
        Role::Assistant if !m.tool_calls.is_empty() => json!({
            "role":"assistant",
            "content": if m.content.is_empty() { Value::Null } else { Value::String(m.content.clone()) },
            "tool_calls": m.tool_calls.iter().map(|c| json!({
                "id":c.id,"type":"function",
                "function":{"name":c.name,"arguments":c.arguments.to_string()}
            })).collect::<Vec<_>>()
        }),
        r => {
            json!({"role":match r {Role::System=>"system",Role::User=>"user",_=>"assistant"},"content":m.content})
        }
    }
}

#[async_trait]
impl Provider for OpenAiCompat {
    fn label(&self) -> String {
        format!("{} ({}) {}", self.kind, self.base, self.model)
    }

    async fn complete(&self, messages: &[Message], tools: &[ToolSpec]) -> Result<Completion> {
        let mut body =
            json!({"model":self.model,"messages":messages.iter().map(to_wire).collect::<Vec<_>>()});
        if !tools.is_empty() {
            body["tools"] = tools
                .iter()
                .map(|t| json!({"type":"function","function":{"name":t.name,"description":t.description,"parameters":t.parameters}}))
                .collect();
        }
        let mut req = self
            .http
            .post(format!("{}/chat/completions", self.base))
            .json(&body);
        if let Some(k) = &self.key {
            req = req.bearer_auth(k);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("cannot reach {}", self.base))?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!(
                "provider returned {status}: {}",
                crate::truncate_middle(&text, 600)
            );
        }
        let v: Value = serde_json::from_str(&text).context("provider returned invalid JSON")?;
        let msg = v
            .pointer("/choices/0/message")
            .ok_or_else(|| anyhow!("response has no choices"))?;
        let tool_calls = msg["tool_calls"]
            .as_array()
            .map(|a| {
                a.iter()
                    .enumerate()
                    .filter_map(|(i, c)| {
                        let name = c.pointer("/function/name")?.as_str()?.to_string();
                        let raw = c
                            .pointer("/function/arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("{}");
                        let arguments = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
                        let id = c["id"]
                            .as_str()
                            .map(String::from)
                            .unwrap_or_else(|| format!("call_{i}"));
                        Some(ToolCall {
                            id,
                            name,
                            arguments,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Completion {
            content: msg["content"].as_str().unwrap_or("").to_string(),
            tool_calls,
            usage: Usage {
                prompt_tokens: v
                    .pointer("/usage/prompt_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                completion_tokens: v
                    .pointer("/usage/completion_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            },
        })
    }
}

/// Deterministic offline provider. A user message `tool:<name> <json args>` makes it call that tool;
/// after a tool result it answers with a summary. Otherwise it returns `RSCH_MOCK_RESPONSE`.
pub struct Mock {
    pub reply: String,
}

#[async_trait]
impl Provider for Mock {
    fn label(&self) -> String {
        "mock (offline)".into()
    }
    async fn complete(&self, messages: &[Message], _tools: &[ToolSpec]) -> Result<Completion> {
        let last = messages.last().ok_or_else(|| anyhow!("no messages"))?;
        let usage = Usage {
            prompt_tokens: messages.iter().map(|m| m.content.len() as u64 / 4).sum(),
            completion_tokens: 8,
        };
        if last.role == Role::Tool {
            return Ok(Completion {
                content: format!("mock: tool returned {} bytes", last.content.len()),
                tool_calls: vec![],
                usage,
            });
        }
        if let Some(rest) = last.content.strip_prefix("tool:") {
            let (name, args) = rest.split_once(' ').unwrap_or((rest, "{}"));
            let arguments = serde_json::from_str(args).unwrap_or_else(|_| json!({}));
            let id = format!("call_{}", messages.len());
            return Ok(Completion {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id,
                    name: name.trim().into(),
                    arguments,
                }],
                usage,
            });
        }
        Ok(Completion {
            content: self.reply.clone(),
            tool_calls: vec![],
            usage,
        })
    }
}

async fn probe_local(client: &reqwest::Client, base: &str) -> Option<String> {
    let v: Value = client
        .get(format!("{base}/models"))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    v["data"]
        .as_array()?
        .iter()
        .filter_map(|m| m["id"].as_str())
        .find(|id| !id.to_lowercase().contains("embed"))
        .map(String::from)
}

/// Pick a provider from the environment:
/// 1. `RSCH_MOCK_RESPONSE` (tests)  2. `RSCH_BASE_URL` (+`RSCH_MODEL`, `RSCH_API_KEY`)
/// 3. `OPENAI_API_KEY`  4. `OPENROUTER_API_KEY` (needs `RSCH_MODEL`)  5. local Ollama / LM Studio.
pub async fn detect_provider() -> Result<Box<dyn Provider>> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    if let Some(reply) = env("RSCH_MOCK_RESPONSE") {
        return Ok(Box::new(Mock { reply }));
    }
    if let Some(base) = env("RSCH_BASE_URL") {
        let model = env("RSCH_MODEL")
            .ok_or_else(|| anyhow!("RSCH_BASE_URL is set; also set RSCH_MODEL"))?;
        return Ok(Box::new(OpenAiCompat::new(
            "custom",
            &base,
            env("RSCH_API_KEY"),
            &model,
        )?));
    }
    if let Some(key) = env("ANTHROPIC_API_KEY") {
        let model = env("RSCH_MODEL").unwrap_or_else(|| "claude-sonnet-4-5".into());
        return Ok(Box::new(crate::anthropic::Anthropic::new(
            env("ANTHROPIC_BASE_URL").as_deref(),
            key,
            &model,
        )?));
    }
    // Hosted providers that speak the OpenAI chat-completions format: (key variable, name, base URL, default model).
    const HOSTED: [(&str, &str, &str, &str); 4] = [
        (
            "GEMINI_API_KEY",
            "gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "gemini-2.5-flash",
        ),
        (
            "GROQ_API_KEY",
            "groq",
            "https://api.groq.com/openai/v1",
            "llama-3.3-70b-versatile",
        ),
        ("XAI_API_KEY", "xai", "https://api.x.ai/v1", "grok-4.7"),
        (
            "DEEPSEEK_API_KEY",
            "deepseek",
            "https://api.deepseek.com",
            "deepseek-chat",
        ),
    ];
    for (var, name, base, default_model) in HOSTED {
        if let Some(key) = env(var) {
            let model = env("RSCH_MODEL").unwrap_or_else(|| default_model.into());
            return Ok(Box::new(OpenAiCompat::new(name, base, Some(key), &model)?));
        }
    }
    if let Some(key) = env("OPENAI_API_KEY") {
        let model = env("RSCH_MODEL").unwrap_or_else(|| "gpt-4.1-mini".into());
        return Ok(Box::new(OpenAiCompat::new(
            "openai",
            "https://api.openai.com/v1",
            Some(key),
            &model,
        )?));
    }
    if let Some(key) = env("OPENROUTER_API_KEY") {
        let model = env("RSCH_MODEL")
            .ok_or_else(|| anyhow!("OPENROUTER_API_KEY is set; also set RSCH_MODEL"))?;
        return Ok(Box::new(OpenAiCompat::new(
            "openrouter",
            "https://openrouter.ai/api/v1",
            Some(key),
            &model,
        )?));
    }
    let probe = reqwest::Client::builder()
        .timeout(Duration::from_millis(1200))
        .build()?;
    for (kind, base) in [
        ("ollama", "http://localhost:11434/v1"),
        ("lmstudio", "http://localhost:1234/v1"),
    ] {
        if let Some(model) = probe_local(&probe, base).await {
            let model = env("RSCH_MODEL").unwrap_or(model);
            return Ok(Box::new(OpenAiCompat::new(kind, base, None, &model)?));
        }
    }
    bail!(
        "no model provider found. Start Ollama or LM Studio, or set OPENAI_API_KEY, or set RSCH_BASE_URL and RSCH_MODEL"
    )
}
