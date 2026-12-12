//! REST + SSE API. Every capability of RSCH is reachable here; the TUI and CLI are clients.
//!
//! Security: all routes except `/v1/health` and `/v1/openapi.json` need `Authorization: Bearer <token>`.
//! Binding to a non-loopback address requires an explicit `RSCH_SERVER_TOKEN`.

pub mod client;
mod openapi;
mod task;

use anyhow::{bail, Result};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use rsch_core::builtin::register_builtin;
use rsch_core::checkpoint::{CheckpointStore, TurnRecorder, WriteRecorder};
use rsch_core::skills::{self, SkillTool};
use rsch_core::store::{self, SessionStore, StoredSession};
use rsch_core::{
    detect_provider, run_turn, AgentEvent, ApprovalRequest, Approver, Message, Mode, Provider,
    ToolContext, ToolRegistry, TurnEnv,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

const MAX_SESSIONS: usize = 256;

/// Everything the server needs from tool discovery.
pub struct Assembled {
    pub tools: ToolRegistry,
    pub system_prompt: String,
    /// Problems and notes worth showing the user: invalid skills or tool manifests, ignored project config, MCP failures.
    pub notes: Vec<String>,
    pub mcp_connected: Vec<(String, usize)>,
}

/// Built-in tools, plugins, skills, your custom tools and MCP servers, plus the sub-agent tool and the system prompt.
pub async fn assemble(
    root: &FsPath,
    provider: Option<Arc<dyn Provider>>,
    with_mcp: bool,
) -> Assembled {
    let mut r = ToolRegistry::new();
    register_builtin(&mut r);
    rsch_plugins::register_plugins(&mut r);
    let (found, mut notes) = skills::discover(root);
    let prompt = rsch_core::instructions::system_prompt(
        root,
        &skills::prompt_section(&found)
            .into_iter()
            .collect::<Vec<_>>(),
    );
    r.register(SkillTool { skills: found });
    notes.extend(rsch_plugins::custom::register(root, &mut r));
    let mut mcp_connected = vec![];
    if with_mcp {
        let rep = rsch_plugins::mcp::connect_all(root, &mut r).await;
        notes.extend(rep.skipped);
        notes.extend(rep.errors.into_iter().map(|e| format!("MCP: {e}")));
        mcp_connected = rep.connected;
    }
    if let Some(p) = provider {
        let child = r.clone();
        r.register(task::TaskTool {
            provider: p,
            tools: child,
            system_prompt: prompt.clone(),
        });
    }
    Assembled {
        tools: r,
        system_prompt: prompt,
        notes,
        mcp_connected,
    }
}

type Pending = Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<bool>>>>;

struct Session {
    created: u64,
    history: Arc<tokio::sync::Mutex<Vec<Message>>>,
    pending: Pending,
}

/// Asks the connected client. The answer arrives through `POST .../approvals/{id}`.
struct RestApprover {
    pending: Pending,
}

const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

#[async_trait::async_trait]
impl Approver for RestApprover {
    async fn approve(&self, req: ApprovalRequest, events: &mpsc::Sender<AgentEvent>) -> bool {
        let (otx, orx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(req.id.clone(), otx);
        let id = req.id.clone();
        let sent = events
            .send(AgentEvent::Approval {
                id: req.id,
                name: req.name,
                args: req.args,
                preview: req.preview,
            })
            .await;
        let answer = if sent.is_err() {
            false
        } else {
            tokio::select! {
                a = orx => a.unwrap_or(false),
                _ = events.closed() => false,
                _ = tokio::time::sleep(APPROVAL_TIMEOUT) => false,
            }
        };
        self.pending.lock().unwrap().remove(&id);
        answer
    }
}

#[derive(Clone)]
pub struct AppState {
    pub provider: Option<Arc<dyn Provider>>,
    pub provider_error: Option<String>,
    pub tools: Arc<ToolRegistry>,
    pub system_prompt: Arc<String>,
    pub notes: Arc<Vec<String>>,
    pub mcp_connected: Arc<Vec<(String, usize)>>,
    pub ctx: ToolContext,
    store: Option<SessionStore>,
    checkpoints: Option<Arc<CheckpointStore>>,
    token: Arc<String>,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
}

impl AppState {
    /// Detect a provider (failure is recorded, not fatal, so tool-only use still works), start MCP servers,
    /// and store sessions on disk.
    pub async fn new(root: &FsPath, token: Option<String>) -> Result<Self> {
        let (provider, provider_error) = match detect_provider().await {
            Ok(p) => (Some(Arc::from(p)), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let s = Self::build(root, token, provider, provider_error, true).await?;
        let store = SessionStore::for_workspace(&s.ctx.root);
        let checkpoints = CheckpointStore::for_workspace(&s.ctx.root);
        Ok(s.with_store(store).with_checkpoints(checkpoints))
    }

    /// For tests and embedding: no MCP, no persistence unless added with [`AppState::with_store`].
    pub async fn with_provider(
        root: &FsPath,
        token: Option<String>,
        provider: Option<Arc<dyn Provider>>,
        provider_error: Option<String>,
    ) -> Result<Self> {
        Self::build(root, token, provider, provider_error, false).await
    }

    async fn build(
        root: &FsPath,
        token: Option<String>,
        provider: Option<Arc<dyn Provider>>,
        provider_error: Option<String>,
        with_mcp: bool,
    ) -> Result<Self> {
        let token = token.unwrap_or_else(|| {
            format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )
        });
        let a = assemble(root, provider.clone(), with_mcp).await;
        Ok(Self {
            provider,
            provider_error,
            tools: Arc::new(a.tools),
            system_prompt: Arc::new(a.system_prompt),
            notes: Arc::new(a.notes),
            mcp_connected: Arc::new(a.mcp_connected),
            ctx: ToolContext::new(root)?,
            store: None,
            checkpoints: None,
            token: Arc::new(token),
            sessions: Default::default(),
        })
    }

    pub fn with_store(mut self, store: Option<SessionStore>) -> Self {
        self.store = store;
        self
    }

    pub fn with_checkpoints(mut self, store: Option<CheckpointStore>) -> Self {
        self.checkpoints = store.map(Arc::new);
        self
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

struct ApiError(StatusCode, String);

impl ApiError {
    fn new(code: u16, msg: impl Into<String>) -> Self {
        Self(
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            msg.into(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":{"message":self.1}}))).into_response()
    }
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

async fn auth(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let p = req.uri().path();
    if p == "/v1/health" || p == "/v1/openapi.json" {
        return next.run(req).await;
    }
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| ct_eq(t, &st.token));
    if ok {
        next.run(req).await
    } else {
        ApiError::new(401, "missing or invalid bearer token").into_response()
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/v1/health",
            get(|| async { Json(json!({"status":"ok","version":env!("CARGO_PKG_VERSION")})) }),
        )
        .route("/v1/openapi.json", get(|| async { Json(openapi::spec()) }))
        .route("/v1/info", get(info))
        .route("/v1/tools", get(list_tools))
        .route("/v1/tools/{name}/run", post(run_tool))
        .route("/v1/sessions", get(list_sessions).post(create_session))
        .route("/v1/sessions/{id}", get(get_session).delete(delete_session))
        .route("/v1/sessions/{id}/messages", post(send_message))
        .route(
            "/v1/checkpoints",
            get(list_checkpoints).post(create_checkpoint),
        )
        .route("/v1/checkpoints/{id}/plan", get(plan_checkpoint))
        .route("/v1/checkpoints/{id}/restore", post(restore_checkpoint))
        .route(
            "/v1/sessions/{id}/approvals/{approval_id}",
            post(answer_approval),
        )
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .with_state(state)
}

/// Bind and serve in the background. Returns the bound address.
pub async fn serve(
    state: AppState,
    addr: SocketAddr,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    if !addr.ip().is_loopback()
        && std::env::var("RSCH_SERVER_TOKEN")
            .unwrap_or_default()
            .is_empty()
    {
        bail!("refusing to listen on {addr} without RSCH_SERVER_TOKEN; use a loopback address or set a token");
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    let app = router(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((bound, handle))
}

/// Start a private server on a random loopback port and return a client for it.
pub async fn start_embedded(
    root: &FsPath,
) -> Result<(client::Client, AppState, tokio::task::JoinHandle<()>)> {
    let state = AppState::new(root, None).await?;
    let (addr, h) = serve(state.clone(), "127.0.0.1:0".parse()?).await?;
    Ok((
        client::Client::new(format!("http://{addr}"), state.token().to_string()),
        state,
        h,
    ))
}

async fn info(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "workspace": st.ctx.root,
        "provider": st.provider.as_ref().map(|p| p.label()),
        "provider_error": st.provider_error,
        "tools": st.tools.specs().len(),
        "notes": *st.notes,
        "mcp": st.mcp_connected.iter().map(|(n, c)| json!({"server":n,"tools":c})).collect::<Vec<_>>(),
        "bash_sandbox": rsch_core::sandbox::describe(),
        "sessions_dir": st.store.as_ref().map(|s| s.dir()),
        "checkpoints_dir": st.checkpoints.as_ref().map(|c| c.dir()),
    }))
}

async fn list_tools(State(st): State<AppState>) -> Json<Value> {
    Json(json!({"tools": st.tools.specs()}))
}

#[derive(Deserialize)]
struct RunToolBody {
    #[serde(default)]
    args: Value,
    #[serde(default)]
    mode: Mode,
}

async fn run_tool(
    State(st): State<AppState>,
    Path(name): Path<String>,
    Json(b): Json<RunToolBody>,
) -> Result<Json<Value>, ApiError> {
    if !st.tools.contains(&name) {
        return Err(ApiError::new(404, format!("unknown tool: {name}")));
    }
    let args = if b.args.is_null() { json!({}) } else { b.args };
    let o = st.tools.execute(&st.ctx, b.mode, &name, args).await;
    Ok(Json(json!({"ok":o.ok,"output":o.output})))
}

fn new_session(st: &AppState, created: u64, messages: Vec<Message>) -> Arc<Session> {
    let mut history = vec![Message::system(st.system_prompt.as_str())];
    history.extend(messages);
    Arc::new(Session {
        created,
        history: Arc::new(tokio::sync::Mutex::new(history)),
        pending: Default::default(),
    })
}

async fn create_session(State(st): State<AppState>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut map = st.sessions.lock().unwrap();
    if map.len() >= MAX_SESSIONS {
        return Err(ApiError::new(429, "too many sessions"));
    }
    let id = uuid::Uuid::new_v4().to_string();
    map.insert(id.clone(), new_session(&st, store::now(), vec![]));
    Ok((StatusCode::CREATED, Json(json!({"id":id}))))
}

/// Find a session in memory, or load it from disk (this is how `resume` works).
fn find(st: &AppState, id: &str) -> Result<Arc<Session>, ApiError> {
    if !SessionStore::valid_id(id) {
        return Err(ApiError::new(404, "no such session"));
    }
    if let Some(s) = st.sessions.lock().unwrap().get(id).cloned() {
        return Ok(s);
    }
    let stored = st
        .store
        .as_ref()
        .and_then(|s| s.load(id).ok().flatten())
        .ok_or_else(|| ApiError::new(404, "no such session"))?;
    let mut map = st.sessions.lock().unwrap();
    if map.len() >= MAX_SESSIONS {
        return Err(ApiError::new(429, "too many sessions"));
    }
    // Another request may have loaded it while we were reading the file.
    Ok(map
        .entry(id.to_string())
        .or_insert_with(|| new_session(st, stored.created, stored.messages))
        .clone())
}

async fn get_session(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let s = find(&st, &id)?;
    let h = s
        .history
        .try_lock()
        .map_err(|_| ApiError::new(409, "session is busy"))?;
    let msgs: Vec<&Message> = h.iter().skip(1).collect();
    Ok(Json(json!({"id":id,"created":s.created,"messages":msgs})))
}

fn checkpoints(st: &AppState) -> Result<Arc<CheckpointStore>, ApiError> {
    st.checkpoints.clone().ok_or_else(|| {
        ApiError::new(
            503,
            "checkpoints are unavailable (no data folder; set RSCH_HOME)",
        )
    })
}

fn api_err(e: anyhow::Error) -> ApiError {
    let m = format!("{e:#}");
    let code = if m.contains("no checkpoint named") {
        404
    } else if m.contains("needs approval") {
        400
    } else {
        422
    };
    ApiError::new(code, m)
}

#[derive(Deserialize)]
struct CheckpointQuery {
    session: Option<String>,
}

async fn list_checkpoints(
    State(st): State<AppState>,
    Query(q): Query<CheckpointQuery>,
) -> Result<Json<Value>, ApiError> {
    let cs = checkpoints(&st)?;
    let list = tokio::task::spawn_blocking(move || cs.list())
        .await
        .map_err(|e| ApiError::new(500, e.to_string()))?;
    let list: Vec<_> = list
        .into_iter()
        .filter(|c| {
            q.session
                .as_ref()
                .is_none_or(|s| c.session.as_ref() == Some(s))
        })
        .collect();
    Ok(Json(json!({"checkpoints":list})))
}

#[derive(Deserialize)]
struct CreateCheckpoint {
    id: String,
    paths: Vec<String>,
    #[serde(default)]
    note: String,
}

async fn create_checkpoint(
    State(st): State<AppState>,
    Json(b): Json<CreateCheckpoint>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let cs = checkpoints(&st)?;
    let m = tokio::task::spawn_blocking(move || cs.create(&b.id, &b.paths, &b.note))
        .await
        .map_err(|e| ApiError::new(500, e.to_string()))?
        .map_err(api_err)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":m.id,"files":m.files.len()})),
    ))
}

async fn plan_checkpoint(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let cs = checkpoints(&st)?;
    let plan = tokio::task::spawn_blocking(move || cs.plan(&id))
        .await
        .map_err(|e| ApiError::new(500, e.to_string()))?
        .map_err(api_err)?;
    Ok(Json(json!(plan)))
}

#[derive(Deserialize)]
struct RestoreBody {
    #[serde(default)]
    approve: bool,
}

/// Restoring overwrites files, so it only runs with an explicit `{"approve":true}` in the body.
async fn restore_checkpoint(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(b): Json<RestoreBody>,
) -> Result<Json<Value>, ApiError> {
    let cs = checkpoints(&st)?;
    let rep = tokio::task::spawn_blocking(move || cs.restore(&id, b.approve))
        .await
        .map_err(|e| ApiError::new(500, e.to_string()))?
        .map_err(api_err)?;
    Ok(Json(json!(rep)))
}

async fn list_sessions(State(st): State<AppState>) -> Json<Value> {
    let list = st.store.as_ref().map(|s| s.list(50)).unwrap_or_default();
    Json(json!({"sessions":list}))
}

async fn delete_session(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !SessionStore::valid_id(&id) {
        return Err(ApiError::new(404, "no such session"));
    }
    let in_memory = st.sessions.lock().unwrap().remove(&id).is_some();
    let on_disk = match &st.store {
        Some(s) => s
            .delete(&id)
            .map_err(|e| ApiError::new(500, e.to_string()))?,
        None => false,
    };
    if in_memory || on_disk {
        Ok(Json(json!({"ok":true})))
    } else {
        Err(ApiError::new(404, "no such session"))
    }
}

#[derive(Deserialize)]
struct SendBody {
    content: String,
    #[serde(default)]
    mode: Mode,
}

#[derive(Deserialize)]
struct SendQuery {
    #[serde(default = "yes")]
    stream: bool,
}
fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct ApprovalBody {
    approve: bool,
}

async fn answer_approval(
    State(st): State<AppState>,
    Path((id, approval_id)): Path<(String, String)>,
    Json(b): Json<ApprovalBody>,
) -> Result<Json<Value>, ApiError> {
    let s = find(&st, &id)?;
    let tx = s.pending.lock().unwrap().remove(&approval_id);
    match tx {
        Some(tx) => {
            let _ = tx.send(b.approve);
            Ok(Json(json!({"ok":true})))
        }
        None => Err(ApiError::new(404, "no pending approval with that id")),
    }
}

async fn send_message(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<SendQuery>,
    Json(b): Json<SendBody>,
) -> Result<Response, ApiError> {
    let provider = st.provider.clone().ok_or_else(|| {
        ApiError::new(
            503,
            st.provider_error
                .clone()
                .unwrap_or_else(|| "no model provider configured".into()),
        )
    })?;
    if b.content.trim().is_empty() {
        return Err(ApiError::new(400, "content must not be empty"));
    }
    let session = find(&st, &id)?;
    let mut history = session
        .history
        .clone()
        .try_lock_owned()
        .map_err(|_| ApiError::new(409, "session is busy"))?;
    let (tx, rx) = mpsc::channel::<AgentEvent>(64);
    let (tools, ctx, mode, content) = (st.tools.clone(), st.ctx.clone(), b.mode, b.content);
    let (store, sid, created) = (st.store.clone(), id.clone(), session.created);
    let turn = history
        .iter()
        .filter(|m| m.role == rsch_core::Role::User)
        .count() as u32
        + 1;
    let checkpoints = st.checkpoints.clone();
    let recorder = checkpoints
        .clone()
        .map(|cs| TurnRecorder::new(cs, &id, turn));
    // Without a streaming client nobody can answer a prompt, so non-streaming calls never ask.
    let approver = q.stream.then(|| RestApprover {
        pending: session.pending.clone(),
    });
    tokio::spawn(async move {
        history.push(Message::user(content));
        let env = TurnEnv {
            provider: provider.as_ref(),
            tools: &tools,
            ctx: &ctx,
            mode,
            approver: approver.as_ref().map(|a| a as &dyn Approver),
            recorder: recorder.as_ref().map(|r| r as &dyn WriteRecorder),
        };
        let r = run_turn(&env, &mut history, &tx).await;
        if let Some(cs) = checkpoints {
            let _ = tokio::task::spawn_blocking(move || cs.prune_auto(100)).await;
        }
        // Save before telling the client the turn is done, so `Done` means the transcript is on disk.
        if let Some(store) = store {
            let messages = history[1..].to_vec();
            let saved = tokio::task::spawn_blocking(move || {
                store.save(&StoredSession {
                    id: sid,
                    created,
                    updated: store::now(),
                    messages,
                })
            })
            .await;
            if let Ok(Err(e)) | Err(e) = saved.map_err(anyhow::Error::from) {
                let _ = tx
                    .send(AgentEvent::Notice {
                        message: format!("could not save this session: {e:#}"),
                    })
                    .await;
            }
        }
        let _ = tx
            .send(match r {
                Ok(()) => AgentEvent::Done,
                Err(e) => AgentEvent::Error {
                    message: format!("{e:#}"),
                },
            })
            .await;
    });
    let events = ReceiverStream::new(rx);
    if q.stream {
        let s = events.map(|e| {
            Ok::<_, Infallible>(
                Event::default()
                    .json_data(&e)
                    .unwrap_or_else(|_| Event::default().data("{}")),
            )
        });
        Ok(Sse::new(s).keep_alive(KeepAlive::default()).into_response())
    } else {
        let all: Vec<AgentEvent> = events.collect().await;
        Ok(Json(json!({"events":all})).into_response())
    }
}

/// The OpenAPI 3.1 document describing this API.
pub fn openapi_spec() -> Value {
    openapi::spec()
}
