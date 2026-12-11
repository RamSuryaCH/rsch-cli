//! Built-in plugins, shipped as tools:
//! - `graph`: Graphify-style code knowledge graph (files, symbols, imports, references).
//! - `rea`: REA-style reverse-engineering helpers (binary headers, strings, Electron asar archives).
//! - `todos`, `loc`, `project_info`: everyday developer utilities.

pub mod devtools;
pub mod graph;
pub mod rea;

use rsch_core::ToolRegistry;

pub fn register_plugins(reg: &mut ToolRegistry) {
    reg.register(graph::GraphTool);
    reg.register(rea::ReaTool);
    reg.register(devtools::Todos);
    reg.register(devtools::Loc);
    reg.register(devtools::ProjectInfo);
}
