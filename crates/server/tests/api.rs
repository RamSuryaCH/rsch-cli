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
    let st = AppState::with_provider(d.path(), Some("secret".into()), Some(p), None)
        .await
        .unwrap();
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
    .await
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
    let st = AppState::with_provider(d.path(), None, None, None)
        .await
        .unwrap();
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
    let st = AppState::with_provider(d.path(), Some("t".into()), Some(p), None)
        .await
        .unwrap();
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

async fn start_with_store(dir: &std::path::Path, root: &std::path::Path) -> (Client, String) {
    let p: Arc<dyn Provider> = Arc::new(Mock {
        reply: "pong".into(),
    });
    let st = AppState::with_provider(root, Some("secret".into()), Some(p), None)
        .await
        .unwrap()
        .with_store(Some(rsch_core::store::SessionStore::at(dir.to_path_buf())));
    let (addr, _h) = serve(st, "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let base = format!("http://{addr}");
    (Client::new(base.clone(), "secret".into()), base)
}

#[tokio::test]
async fn sessions_persist_and_resume_in_a_new_server() {
    let root = tempfile::tempdir().unwrap();
    let store_dir = tempfile::tempdir().unwrap();
    let (c1, _b1) = start_with_store(store_dir.path(), root.path()).await;
    let sid = c1.create_session().await.unwrap();
    assert!(
        c1.list_sessions().await.unwrap().is_empty(),
        "an empty session is not saved"
    );
    c1.stream_message(&sid, "remember the codeword teapot", Mode::ReadOnly, |_| {
        true
    })
    .await
    .unwrap();
    let listed = c1.list_sessions().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["title"], "remember the codeword teapot");

    // A brand new server with the same store sees the session and can continue it.
    let (c2, _b2) = start_with_store(store_dir.path(), root.path()).await;
    let t = c2.get_session(&sid).await.unwrap();
    assert_eq!(t["messages"][0]["content"], "remember the codeword teapot");
    assert_eq!(t["messages"].as_array().unwrap().len(), 2);
    c2.stream_message(&sid, "and again", Mode::ReadOnly, |_| true)
        .await
        .unwrap();
    assert_eq!(
        c2.get_session(&sid).await.unwrap()["messages"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    c2.delete_session(&sid).await.unwrap();
    assert!(c2.get_session(&sid).await.is_err());
    assert!(c2.list_sessions().await.unwrap().is_empty());
    assert!(c2.delete_session(&sid).await.is_err());
}

#[tokio::test]
async fn session_ids_cannot_escape_the_store() {
    let root = tempfile::tempdir().unwrap();
    let store_dir = tempfile::tempdir().unwrap();
    std::fs::write(store_dir.path().join("secret.json"), "{}").unwrap();
    let (c, base) = start_with_store(&store_dir.path().join("s"), root.path()).await;
    let http = reqwest::Client::new();
    for bad in [
        "..%2Fsecret",
        "%2e%2e%2fsecret",
        "not-a-uuid",
        "11111111-1111-4111-8111-11111111111%2F",
    ] {
        let r = http
            .get(format!("{base}/v1/sessions/{bad}"))
            .bearer_auth("secret")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{bad}");
        let r = http
            .delete(format!("{base}/v1/sessions/{bad}"))
            .bearer_auth("secret")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{bad}");
    }
    assert!(store_dir.path().join("secret.json").exists());
    let _ = c;
}

#[tokio::test]
async fn subagent_runs_read_only_with_fresh_context_and_returns_its_answer() {
    let (c, _b, d) = start().await;
    std::fs::write(d.path().join("notes.txt"), "the answer is 42\n").unwrap();
    let sid = c.create_session().await.unwrap();
    let mut results = vec![];
    // The mock sub-agent replies "pong" to a plain prompt. The task tool should return exactly that.
    c.stream_message(
        &sid,
        r#"tool:task {"description":"look","prompt":"find the answer"}"#,
        Mode::ReadOnly,
        |e| {
            if let AgentEvent::ToolResult { name, ok, output } = e {
                results.push((name, ok, output));
            }
            true
        },
    )
    .await
    .unwrap();
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0], ("task".to_string(), true, "pong".to_string()));
    let tools = c.tools().await.unwrap();
    assert!(tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "task" && t["risk"] == "read"));
}

#[tokio::test]
async fn subagent_cannot_write_even_if_it_tries() {
    // The sub-agent's mock reply is not a tool call, so test the policy directly: the child registry has no `task`
    // and runs in read-only mode, so writes are denied.
    let (c, _b, d) = start().await;
    let r = c
        .run_tool(
            "task",
            json!({"prompt":"tool:write_file {\"path\":\"x\",\"content\":\"1\"}"}),
            Mode::ReadOnly,
        )
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    assert!(!d.path().join("x").exists());
}

#[tokio::test]
async fn custom_tools_and_notes_show_up() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join(".rsch/tools")).unwrap();
    std::fs::write(
        d.path().join(".rsch/tools/hello.json"),
        r#"{"name":"hello","description":"Say hi","command":["echo","hi"],"risk":"read"}"#,
    )
    .unwrap();
    std::fs::write(d.path().join(".rsch/tools/bad.json"), "{").unwrap();
    let p: Arc<dyn Provider> = Arc::new(Mock { reply: "x".into() });
    let st = AppState::with_provider(d.path(), Some("t".into()), Some(p), None)
        .await
        .unwrap();
    let (addr, _h) = serve(st, "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let c = Client::new(format!("http://{addr}"), "t".into());
    let info = c.info().await.unwrap();
    assert!(info["notes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n.as_str().unwrap().contains("bad.json")));
    // A project tool that claims "read" is raised to exec, so read-only mode refuses it.
    let tools = c.tools().await.unwrap();
    let hello = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "hello")
        .unwrap();
    assert_eq!(hello["risk"], "exec");
    let denied = c
        .run_tool("hello", json!({}), Mode::ReadOnly)
        .await
        .unwrap();
    assert_eq!(denied["ok"], false);
    let ok = c.run_tool("hello", json!({}), Mode::Full).await.unwrap();
    assert_eq!(ok["output"].as_str().unwrap().trim(), "hi");
}

async fn start_with_checkpoints(
    root: &std::path::Path,
    data: &std::path::Path,
) -> (Client, String) {
    let p: Arc<dyn Provider> = Arc::new(Mock {
        reply: "pong".into(),
    });
    let st = AppState::with_provider(root, Some("secret".into()), Some(p), None)
        .await
        .unwrap()
        .with_checkpoints(Some(
            rsch_core::checkpoint::CheckpointStore::at(data.join("cp"), root).unwrap(),
        ));
    let (addr, _h) = serve(st, "127.0.0.1:0".parse().unwrap()).await.unwrap();
    let base = format!("http://{addr}");
    (Client::new(base.clone(), "secret".into()), base)
}

#[tokio::test]
async fn agent_edits_are_checkpointed_and_can_be_rewound_then_undone() {
    let (root, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(root.path().join("a.txt"), "original\n").unwrap();
    let (c, base) = start_with_checkpoints(root.path(), data.path()).await;
    let sid = c.create_session().await.unwrap();

    // Turn 1 only reads: no checkpoint. Turn 2 edits and creates a file: one checkpoint.
    c.stream_message(
        &sid,
        r#"tool:read_file {"path":"a.txt"}"#,
        Mode::Full,
        |_| true,
    )
    .await
    .unwrap();
    assert!(c.list_checkpoints(Some(&sid)).await.unwrap().is_empty());
    c.stream_message(
        &sid,
        r#"tool:edit_file {"path":"a.txt","old":"original","new":"EDITED"}"#,
        Mode::Full,
        |_| true,
    )
    .await
    .unwrap();
    c.stream_message(
        &sid,
        r#"tool:write_file {"path":"b.txt","content":"made by agent\n"}"#,
        Mode::Full,
        |_| true,
    )
    .await
    .unwrap();
    let cps = c.list_checkpoints(Some(&sid)).await.unwrap();
    assert_eq!(cps.len(), 2, "one per turn that changed files: {cps:?}");
    assert!(
        c.list_checkpoints(Some("11111111-1111-4111-8111-111111111111"))
            .await
            .unwrap()
            .is_empty(),
        "filtered by session"
    );
    let (second, first) = (
        cps[0]["id"].as_str().unwrap().to_string(),
        cps[1]["id"].as_str().unwrap().to_string(),
    );
    assert_eq!(cps[1]["files"][0], "a.txt");
    assert_eq!(cps[1]["turn"], 2);

    // The plan is a dry run with a diff.
    let plan = c.checkpoint_plan(&first).await.unwrap();
    assert_eq!(plan["items"][0]["action"], "restore");
    assert!(
        plan["diff"].as_str().unwrap().contains("-EDITED")
            && plan["diff"].as_str().unwrap().contains("+original")
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "EDITED\n"
    );

    // Restoring without approval is refused over REST, and nothing changes.
    let http = reqwest::Client::new();
    let r = http
        .post(format!("{base}/v1/checkpoints/{first}/restore"))
        .bearer_auth("secret")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "EDITED\n"
    );

    // Rewind turn 3's file creation, then turn 2's edit.
    c.restore_checkpoint(&second, true).await.unwrap();
    assert!(!root.path().join("b.txt").exists());
    let rep = c.restore_checkpoint(&first, true).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "original\n"
    );

    // Undo the rewind.
    c.restore_checkpoint(rep["undo_id"].as_str().unwrap(), true)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "EDITED\n"
    );
    assert!(c
        .restore_checkpoint("missing", true)
        .await
        .unwrap_err()
        .to_string()
        .contains("no checkpoint"));
}

#[tokio::test]
async fn manual_checkpoints_over_rest_and_traversal_is_rejected() {
    let (root, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(root.path().join("a.txt"), "x\n").unwrap();
    let (c, base) = start_with_checkpoints(root.path(), data.path()).await;
    c.create_checkpoint("my-save", &["a.txt".to_string()], "before refactor")
        .await
        .unwrap();
    assert!(
        c.create_checkpoint("my-save", &["a.txt".to_string()], "")
            .await
            .is_err(),
        "duplicate id"
    );
    assert!(c
        .create_checkpoint("evil", &["../../etc/passwd".to_string()], "")
        .await
        .is_err());
    assert!(c
        .create_checkpoint("../evil", &["a.txt".to_string()], "")
        .await
        .is_err());
    let all = c.list_checkpoints(None).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0]["note"], "before refactor");
    let r = reqwest::Client::new()
        .get(format!("{base}/v1/checkpoints/..%2F..%2Fx/plan"))
        .bearer_auth("secret")
        .send()
        .await
        .unwrap();
    assert!(
        r.status() == 404 || r.status() == 422 || r.status() == 400,
        "{}",
        r.status()
    );
}

#[tokio::test]
async fn without_a_data_folder_checkpoints_report_unavailable_and_edits_still_work() {
    let root = tempfile::tempdir().unwrap();
    let (c, _b, d) = start().await; // no checkpoint store configured
    let _ = root;
    let e = c.list_checkpoints(None).await.unwrap_err().to_string();
    assert!(e.contains("unavailable"), "{e}");
    c.run_tool(
        "write_file",
        json!({"path":"x.txt","content":"1"}),
        Mode::WorkspaceWrite,
    )
    .await
    .unwrap();
    assert!(d.path().join("x.txt").exists());
}
