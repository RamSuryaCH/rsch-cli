use anyhow::Result;
use async_trait::async_trait;
use regex::Regex;
use rsch_core::{Risk, Tool, ToolContext, ToolSpec};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn spec(name: &str, desc: &str, params: Value) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: desc.into(),
        parameters: params,
        plugin: Some("devtools".into()),
        risk: Risk::Read,
    }
}

fn text_files(ctx: &ToolContext) -> Vec<(String, String)> {
    let mut out = vec![];
    for e in ignore::WalkBuilder::new(&ctx.root).build().flatten() {
        if !e.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if e.metadata().map(|m| m.len() > 1024 * 1024).unwrap_or(true) {
            continue;
        }
        let Ok(bytes) = std::fs::read(e.path()) else {
            continue;
        };
        if bytes.iter().take(8192).any(|b| *b == 0) {
            continue;
        }
        out.push((
            ctx.rel(e.path()),
            String::from_utf8_lossy(&bytes).into_owned(),
        ));
    }
    out
}

pub struct Todos;
#[async_trait]
impl Tool for Todos {
    fn spec(&self) -> ToolSpec {
        spec(
            "todos",
            "List TODO/FIXME/HACK/XXX comments with file and line (max 200).",
            json!({"type":"object","properties":{}}),
        )
    }
    async fn run(&self, ctx: &ToolContext, _args: Value) -> Result<String> {
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            let re = Regex::new(r"\b(TODO|FIXME|HACK|XXX)\b[:\s(]*(.*)").unwrap();
            let mut out = vec![];
            'outer: for (path, text) in text_files(&ctx) {
                for (i, line) in text.lines().enumerate() {
                    if let Some(c) = re.captures(line) {
                        out.push(json!({"file":path,"line":i+1,"kind":&c[1],"text":c[2].trim()}));
                        if out.len() >= 200 {
                            break 'outer;
                        }
                    }
                }
            }
            Ok(serde_json::to_string_pretty(
                &json!({"count":out.len(),"items":out}),
            )?)
        })
        .await?
    }
}

pub struct Loc;
#[async_trait]
impl Tool for Loc {
    fn spec(&self) -> ToolSpec {
        spec(
            "loc",
            "Count lines of text by file extension.",
            json!({"type":"object","properties":{}}),
        )
    }
    async fn run(&self, ctx: &ToolContext, _args: Value) -> Result<String> {
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            let mut by: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            for (path, text) in text_files(&ctx) {
                let ext = path
                    .rsplit_once('.')
                    .map(|x| x.1.to_string())
                    .unwrap_or_else(|| "(none)".into());
                let e = by.entry(ext).or_default();
                e.0 += 1;
                e.1 += text.lines().count();
            }
            let mut rows: Vec<_> = by.into_iter().collect();
            rows.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
            let total: usize = rows.iter().map(|r| r.1 .1).sum();
            let rows: Vec<Value> = rows
                .iter()
                .map(|(k, v)| json!({"ext":k,"files":v.0,"lines":v.1}))
                .collect();
            Ok(serde_json::to_string_pretty(
                &json!({"total_lines":total,"by_extension":rows}),
            )?)
        })
        .await?
    }
}

pub struct ProjectInfo;
#[async_trait]
impl Tool for ProjectInfo {
    fn spec(&self) -> ToolSpec {
        spec(
            "project_info",
            "Detect project type from manifests and suggest build/test commands.",
            json!({"type":"object","properties":{}}),
        )
    }
    async fn run(&self, ctx: &ToolContext, _args: Value) -> Result<String> {
        let table = [
            ("Cargo.toml", "rust", "cargo build", "cargo test"),
            ("go.mod", "go", "go build ./...", "go test ./..."),
            ("package.json", "node", "npm run build", "npm test"),
            ("pyproject.toml", "python", "python -m build", "pytest"),
            ("pom.xml", "java-maven", "mvn package", "mvn test"),
            ("build.gradle", "java-gradle", "gradle build", "gradle test"),
            ("Makefile", "make", "make", "make test"),
        ];
        let found: Vec<Value> = table
            .iter()
            .filter(|t| ctx.root.join(t.0).exists())
            .map(|t| json!({"manifest":t.0,"kind":t.1,"build":t.2,"test":t.3}))
            .collect();
        let git = ctx.root.join(".git").exists();
        Ok(serde_json::to_string_pretty(
            &json!({"root":ctx.root,"git":git,"projects":found}),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn todos_and_project_info() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "// TODO: fix me\nfn x(){}\n").unwrap();
        std::fs::write(d.path().join("Cargo.toml"), "").unwrap();
        let ctx = ToolContext::new(d.path()).unwrap();
        let t: Value = serde_json::from_str(&Todos.run(&ctx, json!({})).await.unwrap()).unwrap();
        assert_eq!(t["items"][0]["file"], "a.rs");
        assert_eq!(t["items"][0]["text"], "fix me");
        let p: Value =
            serde_json::from_str(&ProjectInfo.run(&ctx, json!({})).await.unwrap()).unwrap();
        assert_eq!(p["projects"][0]["test"], "cargo test");
    }
}
