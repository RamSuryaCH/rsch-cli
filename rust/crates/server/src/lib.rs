//! REST + SSE API. Every capability of RSCH is reachable here; the TUI and CLI are clients.
//!
//! Security: all routes except `/v1/health` and `/v1/openapi.json` need `Authorization: Bearer <token>`.
//! Binding to a non-loopback address requires an explicit `RSCH_SERVER_TOKEN`.

pub mod client;
mod openapi;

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
use rsch_core::{
    detect_provider, run_turn, AgentEvent, Message, Mode, Provider, ToolContext, ToolRegistry,
    SYSTEM_PROMPT,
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

pub fn default_registry() -> ToolRegistry {
    let mut r = ToolRegistry::new();
    register_builtin(&mut r);
    rsch_plugins::register_plugins(&mut r);
    r
}

struct Session {
    created: u64,
    history: Arc<tokio::sync::Mutex<Vec<Message>>>,
}

#[derive(Clone)]
pub struct AppState {
    pub provider: Option<Arc<dyn Provider>>,
    pub provider_error: Option<String>,
    pub tools: Arc<ToolRegistry>,
    pub ctx: ToolContext,
    token: Arc<String>,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
}

impl AppState {
    /// Detect a provider (failure is recorded, not fatal, so tool-only use still works).
    pub async fn new(root: &FsPath, token: Option<String>) -> Result<Self> {
        let (provider, provider_error) = match detect_provider().await {
            Ok(p) => (Some(Arc::from(p)), None),
            Err(e) => (None, Some(e.to_string())),
        };
        Self::with_provider(root, token, provider, provider_error)
    }

    pub fn with_provider(
        root: &FsPath,
        token: Option<String>,
        provider: Option<Arc<dyn Provider>>,
        provider_error: Option<String>,
    ) -> Result<Self> {
        let token = token.unwrap_or_else(|| {
            format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )
        });
        Ok(Self {
            provider,
            provider_error,
            tools: Arc::new(default_registry()),
            ctx: ToolContext::new(root)?,
            token: Arc::new(token),
            sessions: Default::default(),
        })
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
        .route("/v1/sessions", post(create_session))
        .route("/v1/sessions/{id}", get(get_session))
        .route("/v1/sessions/{id}/messages", post(send_message))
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

async fn create_session(State(st): State<AppState>) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut map = st.sessions.lock().unwrap();
    if map.len() >= MAX_SESSIONS {
        return Err(ApiError::new(429, "too many sessions"));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    map.insert(
        id.clone(),
        Arc::new(Session {
            created,
            history: Arc::new(tokio::sync::Mutex::new(vec![Message::system(
                SYSTEM_PROMPT,
            )])),
        }),
    );
    Ok((StatusCode::CREATED, Json(json!({"id":id}))))
}

fn find(st: &AppState, id: &str) -> Result<Arc<Session>, ApiError> {
    st.sessions
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .ok_or_else(|| ApiError::new(404, "no such session"))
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
    tokio::spawn(async move {
        history.push(Message::user(content));
        let r = run_turn(provider.as_ref(), &tools, &ctx, mode, &mut history, &tx).await;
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
