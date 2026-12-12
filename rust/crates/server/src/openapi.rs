use serde_json::{json, Value};

pub fn spec() -> Value {
    let auth = json!([{"bearer":[]}]);
    json!({
        "openapi": "3.1.0",
        "info": {"title": "RSCH API", "version": env!("CARGO_PKG_VERSION"),
                 "description": "Local REST API for the RSCH coding agent. Loopback by default; bearer token required except for /v1/health and this document."},
        "components": {"securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}},
        "paths": {
            "/v1/health": {"get": {"summary": "Liveness check", "responses": {"200": {"description": "ok"}}}},
            "/v1/openapi.json": {"get": {"summary": "This document", "responses": {"200": {"description": "OpenAPI 3.1"}}}},
            "/v1/info": {"get": {"summary": "Workspace, provider and tool count", "security": auth, "responses": {"200": {"description": "info"}}}},
            "/v1/tools": {"get": {"summary": "List tools, plugins and their risk level", "security": auth, "responses": {"200": {"description": "tool specs"}}}},
            "/v1/tools/{name}/run": {"post": {
                "summary": "Run one tool directly under a permission mode",
                "security": auth,
                "requestBody": {"content": {"application/json": {"schema": {"type": "object", "properties": {
                    "args": {"type": "object"}, "mode": {"type": "string", "enum": ["read-only", "ask", "workspace-write", "full"], "default": "read-only"}}}}}},
                "responses": {"200": {"description": "{ok, output}"}, "404": {"description": "unknown tool"}}}},
            "/v1/sessions": {
                "post": {"summary": "Create a session", "security": auth, "responses": {"201": {"description": "{id}"}}},
                "get": {"summary": "List saved sessions for this workspace, newest first (to resume one, GET it and keep sending messages)", "security": auth, "responses": {"200": {"description": "{sessions:[{id,created,updated,title,messages}]}"}}}},
            "/v1/sessions/{id}": {
                "get": {"summary": "Session transcript. Loads it from disk if it is not in memory.", "security": auth, "responses": {"200": {"description": "messages"}, "404": {"description": "no such session"}}},
                "delete": {"summary": "Delete a session from memory and disk", "security": auth, "responses": {"200": {"description": "deleted"}, "404": {"description": "no such session"}}}},
            "/v1/sessions/{id}/approvals/{approval_id}": {"post": {
                "summary": "Answer an `approval` event. Needed in modes `ask` and `workspace-write` (for commands); unanswered requests are denied after 10 minutes.",
                "security": auth,
                "requestBody": {"content": {"application/json": {"schema": {"type": "object", "required": ["approve"], "properties": {"approve": {"type": "boolean"}}}}}},
                "responses": {"200": {"description": "recorded"}, "404": {"description": "no pending approval with that id"}}}},
            "/v1/sessions/{id}/messages": {"post": {
                "summary": "Send a user message and run the agent. Streams Server-Sent Events; add ?stream=false for one JSON response.",
                "security": auth,
                "requestBody": {"content": {"application/json": {"schema": {"type": "object", "required": ["content"], "properties": {
                    "content": {"type": "string"}, "mode": {"type": "string", "enum": ["read-only", "ask", "workspace-write", "full"], "default": "read-only"}}}}}},
                "responses": {"200": {"description": "events: text, tool_call, tool_result, approval, usage, notice, done, error"},
                              "409": {"description": "session busy"}, "503": {"description": "no provider"}}}}
        }
    })
}
