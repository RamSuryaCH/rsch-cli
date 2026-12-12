---
name: rsch-getting-started
description: Build, configure, diagnose, and run RSCH for the first time.
---

# Getting started

The source checkout needs a recent stable Rust toolchain.

```sh
cargo build --release          # binary: target/release/rsch
cargo test --workspace
cargo run -p rsch -- --version
cargo run -p rsch -- doctor
```

Configure a model provider with its documented environment variable, such as `OPENAI_API_KEY` or
`ANTHROPIC_API_KEY`, rather than placing a key on the command line. `RSCH_MODEL` chooses the model. With no
key set, RSCH uses a local Ollama or LM Studio server if one is running. `rsch doctor` shows which provider
was found and exits with status 2 if none was.

Open the UI only from an interactive terminal:

```sh
cargo run -p rsch
```

For automation, pass a prompt and choose the permission mode explicitly. `exec` has nobody to ask, so any
action that needs approval is declined:

```sh
cargo run -p rsch -- exec "Explain the request path"
cargo run -p rsch -- exec --json --mode workspace-write "Fix the typo in README.md"
```
