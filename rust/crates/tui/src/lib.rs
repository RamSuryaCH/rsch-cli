//! Full-screen terminal UI. It talks to the RSCH server only through the REST client.
//!
//! Keys: Enter send, Ctrl+C cancel the running turn / clear input / quit, Ctrl+D quit,
//! PageUp/PageDown scroll, Ctrl+U clear input. Slash commands: /help /mode /tools /clear /new /exit.

mod app;
mod ui;

pub use app::run;
