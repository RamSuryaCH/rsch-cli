//! Native Anthropic Messages API provider (tool use via `tool_use` / `tool_result` blocks).

use crate::provider::Provider;
use crate::types::*;
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::time::Duration;

pub struct Anthropic {
    http: reqwest::Client,
    base: String,
    key: String,
    model: String,
    max_tokens: u64,
}

impl Anthropic {
    pub fn new(base: Option<&str>, key: String, model: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()?;
        let max_tokens = std::env::var("RSCH_MAX_TOKENS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8192);
        Ok(Self {
            http,
            base: base
                .unwrap_or("https://api.anthropic.com")
                .trim_end_matches('/')
                .into(),
            key,
            model: model.into(),
            max_tokens,
        })
    }
}

/// Split history into the top-level `system` string and the alternating user/assistant `messages`.
/// Consecutive tool results (and any user text that follows them) share one user message, with
/// the `tool_result` blocks first, as the API requires.
pub fn to_wire(history: &[Message]) -> (String, Vec<Value>) {
    let mut system = String::new();
    let mut out: Vec<Value> = vec![];
    let mut pending: Vec<Value> = vec![]; // blocks of the user message being built
    let flush = |pending: &mut Vec<Value>, out: &mut Vec<Value>| {
        if !pending.is_empty() {
            out.push(json!({"role":"user","content":std::mem::take(pending)}));
        }
    };
    for m in history {
        match m.role {
            Role::System => {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(&m.content);
            }
            Role::User => pending.push(json!({"type":"text","text":m.content})),
            Role::Tool => {
                // tool_result blocks must precede any text in the same user message.
                let at = pending
                    .iter()
                    .take_while(|b| b["type"] == "tool_result")
                    .count();
                pending.insert(
                    at,
                    json!({"type":"tool_result","tool_use_id":m.tool_call_id,"content":m.content}),
                );
            }
            Role::Assistant => {
                flush(&mut pending, &mut out);
                let mut blocks = vec![];
                if !m.content.is_empty() {
                    blocks.push(json!({"type":"text","text":m.content}));
                }
                for c in &m.tool_calls {
                    blocks.push(
                        json!({"type":"tool_use","id":c.id,"name":c.name,"input":c.arguments}),
                    );
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type":"text","text":"(no output)"}));
                }
                out.push(json!({"role":"assistant","content":blocks}));
            }
        }
    }
    flush(&mut pending, &mut out);
    (system, out)
}

pub fn parse_response(v: &Value) -> Result<Completion> {
    let blocks = v["content"]
        .as_array()
        .ok_or_else(|| anyhow!("response has no content"))?;
    let mut text = String::new();
    let mut calls = vec![];
    for b in blocks {
        match b["type"].as_str() {
            Some("text") => text.push_str(b["text"].as_str().unwrap_or("")),
            Some("tool_use") => calls.push(ToolCall {
                id: b["id"].as_str().unwrap_or_default().to_string(),
                name: b["name"].as_str().unwrap_or_default().to_string(),
                arguments: b["input"].clone(),
            }),
            _ => {}
        }
    }
    Ok(Completion {
        content: text,
        tool_calls: calls,
        usage: Usage {
            prompt_tokens: v
                .pointer("/usage/input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                + v.pointer("/usage/cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            completion_tokens: v
                .pointer("/usage/output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        },
    })
}

#[async_trait]
impl Provider for Anthropic {
    fn label(&self) -> String {
        format!("anthropic {}", self.model)
    }

    async fn complete(&self, messages: &[Message], tools: &[ToolSpec]) -> Result<Completion> {
        let (system, msgs) = to_wire(messages);
        let mut body = json!({"model":self.model,"max_tokens":self.max_tokens,"messages":msgs});
        if !system.is_empty() {
            body["system"] = Value::String(system);
        }
        if !tools.is_empty() {
            body["tools"] = tools.iter().map(|t| json!({"name":t.name,"description":t.description,"input_schema":t.parameters})).collect();
        }
        let resp = self
            .http
            .post(format!("{}/v1/messages", self.base))
            .header("x-api-key", &self.key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .with_context(|| format!("cannot reach {}", self.base))?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_else(|| crate::truncate_middle(&text, 400));
            bail!("anthropic returned {status}: {msg}");
        }
        parse_response(&serde_json::from_str(&text).context("invalid JSON from anthropic")?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_tool_round_trip_with_results_first() {
        let h = vec![
            Message::system("sys"),
            Message::user("do it"),
            Message::assistant(
                "ok",
                vec![
                    ToolCall {
                        id: "a".into(),
                        name: "grep".into(),
                        arguments: json!({"pattern":"x"}),
                    },
                    ToolCall {
                        id: "b".into(),
                        name: "ls".into(),
                        arguments: json!({}),
                    },
                ],
            ),
            Message::tool("a", "found"),
            Message::tool("b", "listing"),
            Message::user("hint: stop looping"),
        ];
        let (system, m) = to_wire(&h);
        assert_eq!(system, "sys");
        assert_eq!(m.len(), 3, "user, assistant, merged user");
        assert_eq!(m[1]["content"][1]["type"], "tool_use");
        let last = m[2]["content"].as_array().unwrap();
        assert_eq!(last.len(), 3);
        assert_eq!(last[0]["tool_use_id"], "a");
        assert_eq!(last[1]["tool_use_id"], "b");
        assert_eq!(last[2]["type"], "text");
    }

    #[test]
    fn tool_result_goes_before_hint_even_if_hint_came_first() {
        let h = vec![
            Message::user("q"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "a".into(),
                    name: "t".into(),
                    arguments: json!({}),
                }],
            ),
            Message::user("note"),
            Message::tool("a", "r"),
        ];
        let (_, m) = to_wire(&h);
        assert_eq!(m[2]["content"][0]["type"], "tool_result");
    }

    #[test]
    fn parses_text_and_tool_use() {
        let v = json!({"content":[{"type":"text","text":"hi "},{"type":"tool_use","id":"t1","name":"grep","input":{"pattern":"p"}},{"type":"text","text":"there"}],
            "usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":2}});
        let c = parse_response(&v).unwrap();
        assert_eq!(c.content, "hi there");
        assert_eq!(c.tool_calls[0].id, "t1");
        assert_eq!(c.tool_calls[0].arguments["pattern"], "p");
        assert_eq!((c.usage.prompt_tokens, c.usage.completion_tokens), (12, 5));
    }
}
