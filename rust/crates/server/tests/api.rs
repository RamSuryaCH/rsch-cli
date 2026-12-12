use rsch_core::provider::Mock;
use rsch_core::{AgentEvent, Mode, Provider};
use rsch_server::{client::Client, serve, AppState};
use serde_json::json;
use std::sync::Arc;

async fn start() -> (Client, String, tempfile::TempDir) {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.txt"), "hello\n").unwrap();
    std::fs::write(d.path().join("lib.rs"), "pub fn alpha_fn() {}\n").unwrap();
    let p: Arc<dyn Provider> = Arc::new(Mock {
        reply: "pong".into(),
    });
    let st = AppState::with_provider(d.path(), Some("secret".into()), Some(p), None).unwrap();
    let (addr, _h) = serve(st, "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let base = format!("http://{addr}");
    (Client::new(base.clone(), "secret".into()), base, d)
}

#[tokio::test]
async fn auth_is_enforced_and_health_is_open() {
    let (_c, base, _d) = start().await;
    let http = reqwest::Client::new();
    assert_eq!(
        http.get(format!("{base}/v1/health"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        http.get(format!("{base}/v1/openapi.json"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        http.get(format!("{base}/v1/tools"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let bad = http
        .get(format!("{base}/v1/tools"))
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 401);
}

#[tokio::test]
async fn lists_builtin_plugins() {
    let (c, _b, _d) = start().await;
    let v = c.tools().await.unwrap();
    let names: Vec<&str> = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for n in [
        "read_file",
        "bash",
        "graph",
        "rea",
        "todos",
        "loc",
        "project_info",
    ] {
        assert!(names.contains(&n), "missing {n}");
    }
}

#[tokio::test]
async fn direct_tool_run_respects_mode() {
    let (c, _b, d) = start().await;
    let r = c
        .run_tool(
            "graph",
            json!({"action":"query","symbol":"alpha_fn"}),
            Mode::ReadOnly,
        )
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    assert!(r["output"].as_str().unwrap().contains("lib.rs:1"));
    let w = c
        .run_tool(
            "write_file",
            json!({"path":"x.txt","content":"1"}),
            Mode::ReadOnly,
        )
        .await
        .unwrap();
    assert_eq!(w["ok"], false);
    assert!(!d.path().join("x.txt").exists());
    assert!(c.run_tool("nope", json!({}), Mode::ReadOnly).await.is_err());
}

#[tokio::test]
async fn streams_agent_events_over_sse() {
    let (c, _b, _d) = start().await;
    let sid = c.create_session().await.unwrap();
    let mut ev = vec![];
    c.stream_message(
        &sid,
        r#"tool:read_file {"path":"a.txt"}"#,
        Mode::ReadOnly,
        |e| {
            ev.push(e);
            true
        },
    )
    .await
    .unwrap();
    assert!(ev
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "read_file")));
    assert!(ev
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolResult { ok: true, .. })));
    assert!(matches!(ev.last(), Some(AgentEvent::Done)));
    let s: serde_json::Value = reqwest::Client::new()
        .get(format!("{}/v1/sessions/{sid}", _b))
        .bearer_auth("secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["messages"].as_array().unwrap().len(), 4); // user, assistant(tool call), tool, assistant
}

#[tokio::test]
async fn no_provider_returns_503_and_empty_message_400() {
    let d = tempfile::tempdir().unwrap();
    let st = AppState::with_provider(
        d.path(),
        Some("t".into()),
        None,
        Some("no provider found".into()),
    )
    .unwrap();
    let (addr, _h) = serve(st, "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let c = Client::new(format!("http://{addr}"), "t".into());
    let sid = c.create_session().await.unwrap();
    let err = c
        .stream_message(&sid, "hi", Mode::ReadOnly, |_| true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no provider found"));
    let (c2, _b, _d) = start().await;
    let sid2 = c2.create_session().await.unwrap();
    assert!(c2
        .stream_message(&sid2, "  ", Mode::ReadOnly, |_| true)
        .await
        .is_err());
}

#[tokio::test]
async fn refuses_remote_bind_without_token() {
    std::env::remove_var("RSCH_SERVER_TOKEN");
    let d = tempfile::tempdir().unwrap();
    let st = AppState::with_provider(d.path(), None, None, None).unwrap();
    assert!(serve(st, "0.0.0.0:0".parse().unwrap()).await.is_err());
}

#[tokio::test]
async fn approval_flow_over_rest() {
    let (c, _b, d) = start().await;
    let sid = c.create_session().await.unwrap();
    let c2 = c.clone();
    let sid2 = sid.clone();
    let mut seen_preview = String::new();
    let mut done = false;
    c.stream_message(
        &sid,
        r#"tool:write_file {"path":"out.txt","content":"approved\n"}"#,
        Mode::Ask,
        |e| {
            match &e {
                AgentEvent::Approval { id, preview, .. } => {
                    seen_preview = preview.clone().unwrap_or_default();
                    let (c3, s3, i3) = (c2.clone(), sid2.clone(), id.clone());
                    tokio::spawn(async move { c3.answer_approval(&s3, &i3, true).await.unwrap() });
                }
                AgentEvent::Done => done = true,
                _ => {}
            }
            true
        },
    )
    .await
    .unwrap();
    assert!(done);
    assert!(seen_preview.contains("+approved"), "{seen_preview}");
    assert_eq!(
        std::fs::read_to_string(d.path().join("out.txt")).unwrap(),
        "approved\n"
    );
}

#[tokio::test]
async fn declined_approval_leaves_files_alone_and_unknown_id_is_404() {
    let (c, _b, d) = start().await;
    let sid = c.create_session().await.unwrap();
    let (c2, sid2) = (c.clone(), sid.clone());
    c.stream_message(
        &sid,
        r#"tool:bash {"command":"touch pwned"}"#,
        Mode::Ask,
        |e| {
            if let AgentEvent::Approval { id, .. } = &e {
                let (c3, s3, i3) = (c2.clone(), sid2.clone(), id.clone());
                tokio::spawn(async move { c3.answer_approval(&s3, &i3, false).await.unwrap() });
            }
            true
        },
    )
    .await
    .unwrap();
    assert!(!d.path().join("pwned").exists());
    assert!(c.answer_approval(&sid, "nope", true).await.is_err());
}

#[tokio::test]
async fn skills_and_project_instructions_reach_the_agent() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("AGENTS.md"), "Always run cargo test.").unwrap();
    let p: Arc<dyn Provider> = Arc::new(Mock { reply: "x".into() });
    let st = AppState::with_provider(d.path(), Some("t".into()), Some(p), None).unwrap();
    assert!(st.system_prompt.contains("Always run cargo test."));
    assert!(st.system_prompt.contains("- code-review:"));
    let (addr, _h) = serve(st, "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let c = Client::new(format!("http://{addr}"), "t".into());
    let r = c
        .run_tool("skill", json!({"name":"debugging"}), Mode::ReadOnly)
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    assert!(r["output"].as_str().unwrap().contains("Reproduce first"));
}
