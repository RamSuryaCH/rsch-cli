//! Typed HTTP client for the RSCH REST API. The TUI and CLI use this exclusively.

use anyhow::{anyhow, bail, Context, Result};
use rsch_core::{AgentEvent, Mode};
use serde_json::{json, Value};

#[derive(Clone)]
pub struct Client {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl Client {
    pub fn new(base: String, token: String) -> Self {
        Self {
            base,
            token,
            http: reqwest::Client::new(),
        }
    }

    fn url(&self, p: &str) -> String {
        format!("{}{}", self.base, p)
    }

    async fn json(&self, r: reqwest::RequestBuilder) -> Result<Value> {
        let resp = r
            .bearer_auth(&self.token)
            .send()
            .await
            .context("request to RSCH server failed")?;
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!(
                "{}",
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed")
            );
        }
        Ok(v)
    }

    pub async fn info(&self) -> Result<Value> {
        self.json(self.http.get(self.url("/v1/info"))).await
    }
    pub async fn tools(&self) -> Result<Value> {
        self.json(self.http.get(self.url("/v1/tools"))).await
    }
    pub async fn run_tool(&self, name: &str, args: Value, mode: Mode) -> Result<Value> {
        self.json(
            self.http
                .post(self.url(&format!("/v1/tools/{name}/run")))
                .json(&json!({"args":args,"mode":mode})),
        )
        .await
    }
    pub async fn create_session(&self) -> Result<String> {
        let v = self.json(self.http.post(self.url("/v1/sessions"))).await?;
        v["id"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| anyhow!("server returned no session id"))
    }

    pub async fn list_sessions(&self) -> Result<Vec<Value>> {
        let v = self.json(self.http.get(self.url("/v1/sessions"))).await?;
        Ok(v["sessions"].as_array().cloned().unwrap_or_default())
    }
    pub async fn get_session(&self, id: &str) -> Result<Value> {
        self.json(self.http.get(self.url(&format!("/v1/sessions/{id}"))))
            .await
    }
    pub async fn delete_session(&self, id: &str) -> Result<()> {
        self.json(self.http.delete(self.url(&format!("/v1/sessions/{id}"))))
            .await
            .map(|_| ())
    }

    pub async fn list_checkpoints(&self, session: Option<&str>) -> Result<Vec<Value>> {
        let mut r = self.http.get(self.url("/v1/checkpoints"));
        if let Some(s) = session {
            r = r.query(&[("session", s)]);
        }
        let v = self.json(r).await?;
        Ok(v["checkpoints"].as_array().cloned().unwrap_or_default())
    }
    pub async fn create_checkpoint(&self, id: &str, paths: &[String], note: &str) -> Result<Value> {
        self.json(
            self.http
                .post(self.url("/v1/checkpoints"))
                .json(&json!({"id":id,"paths":paths,"note":note})),
        )
        .await
    }
    pub async fn checkpoint_plan(&self, id: &str) -> Result<Value> {
        self.json(
            self.http
                .get(self.url(&format!("/v1/checkpoints/{id}/plan"))),
        )
        .await
    }
    pub async fn restore_checkpoint(&self, id: &str, approve: bool) -> Result<Value> {
        self.json(
            self.http
                .post(self.url(&format!("/v1/checkpoints/{id}/restore")))
                .json(&json!({"approve":approve})),
        )
        .await
    }

    /// Answer a pending approval request. Returns an error if it already timed out or was cancelled.
    pub async fn answer_approval(
        &self,
        session: &str,
        approval_id: &str,
        approve: bool,
    ) -> Result<()> {
        self.json(
            self.http
                .post(self.url(&format!("/v1/sessions/{session}/approvals/{approval_id}")))
                .json(&json!({"approve":approve})),
        )
        .await
        .map(|_| ())
    }

    /// Send a message and stream events to `on_event` until the turn ends.
    /// Return `false` from `on_event` to stop early (this closes the connection and cancels the turn).
    pub async fn stream_message(
        &self,
        session: &str,
        content: &str,
        mode: Mode,
        mut on_event: impl FnMut(AgentEvent) -> bool,
    ) -> Result<()> {
        let mut resp = self
            .http
            .post(self.url(&format!("/v1/sessions/{session}/messages")))
            .bearer_auth(&self.token)
            .json(&json!({"content":content,"mode":mode}))
            .send()
            .await
            .context("request to RSCH server failed")?;
        if !resp.status().is_success() {
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            bail!(
                "{}",
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed")
            );
        }
        let mut buf: Vec<u8> = vec![];
        while let Some(chunk) = resp.chunk().await? {
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
                let block: Vec<u8> = buf.drain(..pos + 2).collect();
                let text = String::from_utf8_lossy(&block);
                for line in text.lines() {
                    if let Some(d) = line.strip_prefix("data:") {
                        if let Ok(ev) = serde_json::from_str::<AgentEvent>(d.trim()) {
                            let end = matches!(ev, AgentEvent::Done | AgentEvent::Error { .. });
                            if !on_event(ev) || end {
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
