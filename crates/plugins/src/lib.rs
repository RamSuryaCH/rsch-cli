//! Built-in plugins, shipped as tools:
//! - `graph`: Graphify-style code knowledge graph (files, symbols, imports, references).
//! - `rea`: REA-style reverse-engineering helpers (binary headers, strings, Electron asar archives).
//! - `todos`, `loc`, `project_info`: everyday developer utilities.
//! - `git_status`, `git_diff`, `git_log`, `git_commit`: git without a shell.
//! - `web_fetch`: read a web page, with SSRF protection.
//! - `custom`: your own tools from JSON manifests. `mcp`: tools from MCP servers.

pub mod custom;
pub mod devtools;
pub mod git;
pub mod gitflow;
pub mod graph;
pub mod mcp;
pub mod rea;
pub mod web;

use rsch_core::ToolRegistry;

pub fn register_plugins(reg: &mut ToolRegistry) {
    reg.register(graph::GraphTool);
    reg.register(rea::ReaTool);
    reg.register(devtools::Todos);
    reg.register(devtools::Loc);
    reg.register(devtools::ProjectInfo);
    reg.register(git::GitStatus);
    reg.register(git::GitDiff);
    reg.register(git::GitLog);
    reg.register(git::GitCommit);
    reg.register(web::WebFetch);
}
