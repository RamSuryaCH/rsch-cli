# RSCH in Rust

This is a Rust rewrite of RSCH. Typing `rsch` opens a full-screen terminal UI. Every capability is
also exposed as a local REST API, and the UI and CLI are clients of that API.

**Status: early.** It covers the core agent loop, six coding tools, five built-in plugin tools, the REST
API and the TUI. It does not yet replace the Go version (`../cmd`, `../internal`); see
[What is not ported yet](#what-is-not-ported-yet).

## Build and run

```sh
cd rust
cargo build --release          # binary: target/release/rsch
cargo install --path crates/cli  # puts `rsch` on PATH
rsch                            # open the UI in the current directory
```

Or from the repository root: `make rust-build`, `make rust-install`, `make rust-test`.

## Model providers

RSCH picks the first available provider, in this order:

| Setting | Provider |
| --- | --- |
| `RSCH_BASE_URL` + `RSCH_MODEL` (+ `RSCH_API_KEY`) | Any OpenAI-compatible endpoint (vLLM, llama.cpp, LiteLLM, Groq and others) |
| `OPENAI_API_KEY` (model: `RSCH_MODEL`, default `gpt-4.1-mini`) | OpenAI |
| `OPENROUTER_API_KEY` + `RSCH_MODEL` | OpenRouter |
| nothing set | Local Ollama (`:11434`), then LM Studio (`:1234`), skipping embedding models |
| `RSCH_MOCK_RESPONSE` | Offline mock, used for tests |

`rsch doctor` shows which provider is in use. It exits with status 2 if none is found.

## The UI

| Key or command | Action |
| --- | --- |
| Enter | Send the message |
| Ctrl+C | Interrupt the running turn. With nothing running, the first press clears the input and the next one quits |
| Ctrl+D, `/exit` | Quit |
| PgUp, PgDn | Scroll the transcript |
| ↑, ↓ | Step through input history |
| `/mode ro`, `/mode write`, `/mode full` | Set the permission mode (shown in the header) |
| `/tools` | List tools and plugins |
| `/new`, `/clear` | Start a new session, or clear the screen |

The status line shows the prompt size and the output tokens reported by the provider.

## Permissions

Each tool has a risk level, and the mode decides which levels may run. The default mode is
**read-only**.

| Mode | read | write (`write_file`, `edit_file`) | exec (`bash`) |
| --- | --- | --- | --- |
| `read-only` | yes | no | no |
| `workspace-write` | yes | yes | no |
| `full` | yes | yes | yes |

The agent receives a denied call as a tool error, so it can tell you what it needs. File paths are
resolved against the workspace root. Paths that escape it, through `..`, absolute paths or symlinks, are
refused. `bash` is **not sandboxed**. It runs with your user's rights and only has provider API keys
removed from its environment. Use `full` mode only in workspaces where you accept that.

## Built-in plugins

| Tool | Plugin | What it does |
| --- | --- | --- |
| `graph` | graphify | Builds a code knowledge graph for Rust, Go, Python, JS/TS and Java/Kotlin, with `summary`, `query`, `deps`, `path` and `dot` actions. Each edge is marked `extracted` or `inferred` |
| `rea` | rea | Static reverse engineering. `inspect` reports format, architecture, entry point, sections, linked libraries and SHA-256 for ELF, PE and Mach-O files. `strings` extracts printable strings and URLs. `asar_list` lists an Electron `app.asar` archive. It never runs the target |
| `todos` | devtools | Lists TODO, FIXME, HACK and XXX comments |
| `loc` | devtools | Counts lines by file extension |
| `project_info` | devtools | Detects the project type and suggests build and test commands |

The design follows two open-source projects: [Graphify](https://github.com/Graphify-Labs/graphify)
(local parsing and explained edges) and [REA](https://github.com/morluto/rea) (local analysis, with
evidence and limitations attached to each result). Both plugins are independent, much smaller
implementations and share no code with those projects. The graph finds definitions with line patterns
rather than a full parser. It resolves references by name, so those edges are marked `inferred`.

The agent can call any of these tools, and you can also run them directly:

```sh
rsch graph summary
rsch graph query run_turn
rsch graph deps src/main.rs
rsch graph path src/main.rs Config
rsch graph dot > deps.dot
rsch rea inspect ./some-binary
rsch rea strings ./some-binary
rsch run todos
rsch run read_file '{"path":"Cargo.toml","limit":20}'
```

## Scripting

```sh
rsch exec "explain src/lib.rs"                         # answer on stdout, tool log on stderr
rsch exec --json --mode workspace-write "fix the typo"  # one JSON event per line
echo "summarise the README" | rsch exec
```

## REST API

`rsch serve --addr 127.0.0.1:7878` starts the API server. Clients authenticate with a bearer token. If
`RSCH_SERVER_TOKEN` is not set, the server generates a token and prints it to stderr. The server refuses
non-loopback addresses unless `RSCH_SERVER_TOKEN` is set. `rsch openapi` prints the OpenAPI 3.1
document, which is also served at `/v1/openapi.json`.

| Method and path | Purpose |
| --- | --- |
| `GET /v1/health` | Liveness check, no auth |
| `GET /v1/info` | Workspace, provider and tool count |
| `GET /v1/tools` | Tool specs with risk level and plugin |
| `POST /v1/tools/{name}/run` | Run one tool: `{"args":{…},"mode":"read-only"}` |
| `POST /v1/sessions` | Create a session |
| `GET /v1/sessions/{id}` | Session transcript |
| `POST /v1/sessions/{id}/messages` | Run the agent: `{"content":"…","mode":"…"}`. Streams SSE events (`text`, `tool_call`, `tool_result`, `usage`, `notice`, `done`, `error`); add `?stream=false` for one JSON response |

```sh
export RSCH_SERVER_TOKEN=$(openssl rand -hex 32)
rsch serve &
curl -s -H "Authorization: Bearer $RSCH_SERVER_TOKEN" localhost:7878/v1/tools
SID=$(curl -s -XPOST -H "Authorization: Bearer $RSCH_SERVER_TOKEN" localhost:7878/v1/sessions | jq -r .id)
curl -N -H "Authorization: Bearer $RSCH_SERVER_TOKEN" -H 'content-type: application/json' \
  -d '{"content":"list the TODOs"}' localhost:7878/v1/sessions/$SID/messages
```

Sessions are held in memory and are lost when the server stops.

## Loop guard

Small local models often get stuck. The guard checks each batch of tool calls for three patterns: the
same calls with the same results three times, A-B-A-B alternation, and three failed batches in a row.
The first trip sends the model a corrective hint. A second trip ends the turn. Each turn is also capped
at 40 steps.

## Layout

| Crate | Contents |
| --- | --- |
| `crates/core` | Message types, provider trait (OpenAI-compatible and mock), tool registry, permission modes, path confinement, built-in tools, loop guard, agent loop |
| `crates/plugins` | `graph`, `rea`, `todos`, `loc`, `project_info` |
| `crates/server` | axum REST and SSE server, bearer auth, OpenAPI document, typed client |
| `crates/tui` | ratatui interface (REST client only) |
| `crates/cli` | The `rsch` binary |

## What is not ported yet

The Go version also has the following. None of it exists in this Rust tree yet:

- **Providers:** native Anthropic, Gemini, Bedrock, Vertex AI, Azure and Copilot, and Sign in with ChatGPT.
- **Execution:** OS sandboxing (Linux and macOS Seatbelt), an interactive per-call approval dialog, and checkpoints and restore.
- **Context and storage:** persistent sessions (SQLite), the token optimiser and compaction, and an MCP client and server.
- **Editor and project integration:** LSP integration, hooks, skills, steering, memory and `AGENTS.md` loading.
- **Commands:** the `git smart-commit` and `pr` commands, and the inspection commands (`analyze`, `security`, `dependencies` and the rest).

## Tests

`cargo test` runs 29 tests, covering path confinement and symlink escape, permission gating, edit
exactness, every loop-guard pattern, the agent loop through the mock provider, graph building and
queries, asar, strings and ELF parsing, and REST auth, SSE streaming and error codes.
