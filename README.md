# RSCH

**A terminal coding agent written in Rust.** Type `rsch` and it opens a full-screen UI. Every capability is
also a local REST API, and the UI and CLI are clients of that API.

It runs against a local model (Ollama or LM Studio, no key needed) or a hosted one you bring a key for. Every
file change and command asks first, shows what it will do, and can be undone.

It covers the agent loop, six coding tools, built-in plugins (code graph, reverse engineering, git, web,
developer utilities), your own tools, MCP servers, skills, a read-only sub-agent, approvals with diff
previews, file checkpoints and rewind, safe commit and pull request helpers, saved sessions, a Linux command
sandbox, the REST API and the UI.

## Build and run

```sh
cargo build --release            # binary: target/release/rsch
cargo install --path crates/cli  # puts `rsch` on PATH (or: make install)
rsch                             # open the UI in the current directory
```

`make check` runs the same formatting, lint and test steps CI runs.

### Install a release (when one is published)

```sh
curl -fsSL https://raw.githubusercontent.com/RamSuryaCH/rsch-cli/main/scripts/install.sh | sh
```

This installs the latest published release to `~/.local/bin` (set `RSCH_INSTALL_DIR` to change it, or
`RSCH_VERSION` to pick one). It supports Linux x86_64, macOS on Apple silicon and macOS on Intel. It checks
the archive against the SHA-256 file published next to it, which catches a damaged download but does not
prove who built it. **No release has been published yet**, so for now build from source as above.

### Making a release

Set the version in `Cargo.toml`, merge it, then push a tag that matches it exactly:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The `release` workflow checks that the tag matches `Cargo.toml`, runs the format, lint and test checks,
builds the three binaries, and creates a **draft** GitHub release with the archives and a `SHA256SUMS`
file. Nothing is public until you review the draft and publish it. `scripts/package.sh` and
`scripts/install.sh` are tested by `scripts/test_release.sh`. The workflow itself has not run yet, because
GitHub Actions is currently locked on this account by a billing issue. Expect to fix small problems on its
first run.

## Model providers

RSCH picks the first available provider, in this order:

| Setting | Provider |
| --- | --- |
| `RSCH_BASE_URL` + `RSCH_MODEL` (+ `RSCH_API_KEY`) | Any OpenAI-compatible endpoint (vLLM, llama.cpp, LiteLLM, Groq and others) |
| `ANTHROPIC_API_KEY` (model: `RSCH_MODEL`, default `claude-sonnet-4-5`; `ANTHROPIC_BASE_URL` optional) | Anthropic, through the native Messages API |
| `GEMINI_API_KEY`, `GROQ_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY` (model: `RSCH_MODEL`, with a default for each) | Gemini, Groq, xAI and DeepSeek, through their OpenAI-compatible endpoints |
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
| `y` / `n` (or Esc) | Approve or decline the action shown in the approval dialog |
| `/mode ro`, `/mode ask`, `/mode write`, `/mode full` | Set the permission mode (shown in the header). The UI starts in `ask` |
| `/tools` | List tools and plugins |
| `/status` | Provider, command sandbox, MCP servers, sessions folder and notes |
| `/resume`, `/resume <n>` | List saved sessions, or continue one |
| `/rewind`, `/rewind <n>` | List file checkpoints, or restore one. It shows a diff and asks first |
| `/new`, `/clear` | Start a new session, or clear the screen |

`rsch -c` reopens the most recent session for the current folder.

The status line shows the prompt size and the output tokens reported by the provider.

## Permissions and approvals

Each tool has a risk level, and the mode decides what happens to a call. The UI starts in `ask`. Every
other entry point (`exec`, `run`, the REST API) defaults to `read-only`.

| Mode | read | write (`write_file`, `edit_file`) | exec (`bash`, `git_commit`, MCP and custom tools) | network (`web_fetch`) |
| --- | --- | --- | --- | --- |
| `read-only` | runs | denied | denied | denied |
| `ask` | runs | asks you | asks you | asks you |
| `workspace-write` | runs | runs | asks you | asks you |
| `full` | runs | runs | runs | runs |

When a call needs approval, the UI shows a dialog with a preview: a unified diff for `write_file` and
`edit_file`, or the command line for `bash`. Press `y` to approve or `n` to decline. A declined call is
reported to the model as declined, and it is told not to retry. An approval request that gets no answer
within 10 minutes is declined. Without a way to ask (`rsch exec`, or a REST call with `?stream=false`), a call that
needs approval is declined, so these paths fail closed.

File paths are resolved against the workspace root. Paths that escape it, through `..`, absolute paths or
symlinks, are refused.

### Command sandbox (Linux)

`bash` runs inside [bubblewrap](https://github.com/containers/bubblewrap) when it works on your machine:
the whole filesystem is read-only except the workspace and a private `/tmp`, there is no network, `~/.ssh`,
`~/.aws`, `~/.gnupg`, `~/.config/gh`, `~/.kube` and `~/.docker` are hidden, and the command dies with RSCH.
The approval dialog and `/status` say whether the sandbox is active. If `bwrap` is missing or cannot
create a sandbox (for example inside another container), RSCH runs the command **unsandboxed with your
user's rights** and says so.

| Setting | Effect |
| --- | --- |
| `RSCH_SANDBOX=auto` (default) | Use the sandbox when it works, otherwise run unsandboxed |
| `RSCH_SANDBOX=require` | Refuse to run commands without the sandbox |
| `RSCH_SANDBOX=off` | Never sandbox |
| `RSCH_SANDBOX_NET=1` | Keep the network inside the sandbox (for `npm install`, `cargo fetch`) |

Commands never see provider API keys, `GITHUB_TOKEN`, `GH_TOKEN` or `RSCH_SERVER_TOKEN`. macOS and Windows
have no sandbox yet. MCP servers and custom tools run outside the sandbox.

## Saved sessions

Each conversation is saved after every turn to `$RSCH_HOME/sessions/<workspace>/<id>.json`, or
`~/.local/share/rsch/sessions/...` by default. The folder is mode 0700 and the files 0600, because a
transcript can contain anything a tool printed. Continue one with `rsch -c`, `/resume`, or the REST API
(`GET /v1/sessions`, then keep sending messages to that id). `rsch sessions` lists them and
`rsch sessions delete <id>` removes one. Session ids are checked to be UUIDs before they touch the disk. The
system prompt is rebuilt on resume, so it picks up changes to `AGENTS.md` and skills.

## Checkpoints and rewind

Before the agent edits or writes a file, RSCH saves the file's previous state. One checkpoint is kept per
user turn, holding each file as it was before the first change in that turn (a file that did not exist is
recorded as "did not exist", so rewinding removes it). If the copy cannot be saved, for example because the
file is over 20 MB, the write is **refused** rather than made without a way back. The newest 100 automatic
checkpoints are kept.

In the UI, `/rewind` lists checkpoints and `/rewind <n>` shows a diff of what would change, then asks.
From the shell:

```sh
rsch checkpoint create before-refactor src/ Cargo.toml --note "pre refactor"
rsch checkpoint list
rsch checkpoint plan before-refactor          # what a restore would do; changes nothing
rsch checkpoint restore before-refactor       # prints the plan and stops
rsch checkpoint restore before-refactor --approve
```

A restore needs explicit approval (`--approve`, `y` in the UI, or `{"approve":true}` over REST). Before it
changes anything it checks every saved copy against its SHA-256, saves the current files as an
`undo-...` checkpoint, and rolls back if a write fails part-way. Restoring that `undo-...` checkpoint
undoes the restore. Files in a checkpoint are always inside the workspace. Links that leave it are refused,
and a link inside it is followed to the real file. Copies live in `$RSCH_HOME/checkpoints/<workspace>/` with
private permissions.

**What is not covered:** only files changed by `write_file`, `edit_file` or named in `checkpoint create`.
Changes made by `bash`, `git`, MCP servers and custom tools are not recorded. A checkpoint is not a
replacement for Git history.

## Commit and pull request helpers

```sh
rsch git smart-commit                  # preview the staged changes: files, secret scan, message
rsch git smart-commit --commit         # create the commit if the checks pass
rsch git smart-commit --ai --commit    # let the model write the message from the diff
rsch git smart-commit --all            # include modified tracked files, like `git commit -a`
rsch git pr                            # preview: branch, commits, diffstat, title and description
rsch git pr --create                   # open it with the GitHub CLI (`gh`)
```

Both commands only preview unless you pass `--commit` or `--create`. Before a commit, the staged changes are
checked. The commit is refused if a file looks sensitive (`.env*`, `*.pem`, `*.key`, paths containing
`secret` or `credential`, SSH keys) or if an added line looks like a secret (AWS keys, private key blocks,
GitHub, Slack, OpenAI and Anthropic tokens, Google API keys, quoted `password = "..."` style values). Findings
show only the first characters of the value. This is pattern matching, so it can miss a secret and can flag
a harmless one. The agent's `git_commit` tool applies the same checks. `--create` never pushes: if the
branch is not on `origin` it tells you the `git push` command to run. With `--ai`, the diff is sent to
your model provider, and the model's text is treated as data: you still see it before anything is committed.

## Project instructions

If the workspace root has an `AGENTS.md` (or `AGENTS.override.md`, or `CLAUDE.md` as a fallback), the first
one found is added to the system prompt, up to 32 KB. Only the workspace root is read.

## Skills

Skills follow the open [Agent Skills format](https://agentskills.io/specification): a folder with a
`SKILL.md` that has `name` and `description` frontmatter. Only each skill's name and description go into
the system prompt. The model loads the full instructions, and any file inside the skill folder, with the
`skill` tool when a task matches. A folder `name` must match the skill's `name`. Invalid skills are
skipped and reported by `rsch skills` and `/v1/info`.

| Source | Location | Priority |
| --- | --- | --- |
| built-in | `code-review`, `debugging`, `commit-message`, `refactor` | lowest |
| user | `~/.rsch/skills/<name>/SKILL.md` | |
| project | `.claude/skills/`, `.agents/skills/`, `.rsch/skills/` under the workspace root | highest; later entries replace earlier ones of the same name |

The `allowed-tools` field is read as part of the format but is not enforced. Skill scripts are not run
automatically. The model can run them only through `bash`, which needs your approval.

## Built-in plugins

| Tool | Plugin | What it does |
| --- | --- | --- |
| `graph` | graphify | Builds a code knowledge graph for Rust, Go, Python, JS/TS and Java/Kotlin, with `summary`, `query`, `deps`, `path` and `dot` actions. Each edge is marked `extracted` or `inferred` |
| `rea` | rea | Static reverse engineering. `inspect` reports format, architecture, entry point, sections, linked libraries and SHA-256 for ELF, PE and Mach-O files. `strings` extracts printable strings and URLs. `asar_list` lists an Electron `app.asar` archive. It never runs the target |
| `todos` | devtools | Lists TODO, FIXME, HACK and XXX comments |
| `loc` | devtools | Counts lines by file extension |
| `project_info` | devtools | Detects the project type and suggests build and test commands |
| `git_status`, `git_diff`, `git_log` | git | Read the repository state. `git_diff` takes `staged` and `path` |
| `git_commit` | git | Commit staged changes, or tracked changes with `all`. Needs approval, shows the diffstat first, refuses likely secrets and sensitive files, and the message is never run through a shell |
| `web_fetch` | web | Fetch a page or API response as text (GET, max 2 MB, HTML converted). Needs approval in every mode except `full` |
| `task` | subagent | Runs a separate read-only agent with a fresh context and returns only its answer, so broad searches do not fill your conversation. It cannot write, run commands, or start more sub-agents |
| `skill` | skills | Loads a skill (see Skills) |

The design follows two open-source projects: [Graphify](https://github.com/Graphify-Labs/graphify)
(local parsing and explained edges) and [REA](https://github.com/morluto/rea) (local analysis, with
evidence and limitations attached to each result). Both plugins are independent, much smaller
implementations and share no code with those projects. The graph finds definitions with line patterns
rather than a full parser. It resolves references by name, so those edges are marked `inferred`.

`web_fetch` blocks requests to localhost, private networks, link-local addresses (including the
`169.254.169.254` cloud metadata service) and carrier-grade NAT. It checks every redirect again, refuses
URLs with embedded credentials, and connects to the address it checked so DNS cannot change in between.
Set `RSCH_WEB_ALLOW_PRIVATE=1` to fetch from local dev servers.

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

## Your own tools

Put a JSON manifest in `~/.rsch/tools/` (yours) or `<workspace>/.rsch/tools/` (the project's):

```json
{"name":"run_lint","description":"Lint the project","parameters":{"type":"object","properties":{}},
 "command":["./lint.sh"],"risk":"read","timeout_secs":60}
```

`command` is an argument list, never a shell string. Arguments arrive as JSON on stdin, and `./relative`
commands resolve against the manifest's folder. `risk` is `read`, `write`, `exec` (the default) or
`network`. A tool cannot replace a built-in tool of the same name.

**Trust.** A repository can ship manifests, and cloning one must not lower your approval bar. Project
tools are therefore raised to at least `exec`, so they always ask, unless you set `RSCH_TRUST_PROJECT=1`.
Tools in your home folder keep the risk they declare. Custom tools run unsandboxed with your rights.

## MCP servers

RSCH is an MCP client over stdio ([spec](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)).
List servers in `~/.rsch/mcp.json`:

```json
{"mcpServers":{"docs":{"command":"npx","args":["-y","some-mcp-server"],"env":{"TOKEN":"…"}}}}
```

Each server tool becomes `mcp__<server>__<tool>` with `exec` risk, so every call asks. Servers get a
minimal environment (`PATH`, `HOME`, `USER`, `LANG`, `TMPDIR`, `SHELL` plus what you list in `env`), not
your API keys. Entries in `<workspace>/.rsch/mcp.json` or `<workspace>/.mcp.json` name programs chosen by
the repository, so they are **ignored** unless `RSCH_TRUST_PROJECT=1`; `rsch mcp` and `/status` tell you
when that happens. A server that fails to start is reported and skipped. Only tools are supported, not
resources, prompts or HTTP transport.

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
| `GET /v1/sessions` | List saved sessions for this workspace, newest first |
| `GET /v1/sessions/{id}` | Session transcript. Loads it from disk if needed |
| `DELETE /v1/sessions/{id}` | Delete a session from memory and disk |
| `POST /v1/sessions/{id}/messages` | Run the agent: `{"content":"…","mode":"…"}`. Streams SSE events (`text`, `tool_call`, `tool_result`, `approval`, `usage`, `notice`, `done`, `error`); add `?stream=false` for one JSON response (calls that need approval are declined) |
| `GET /v1/checkpoints` | List checkpoints, newest first. `?session=<id>` filters |
| `POST /v1/checkpoints` | Create a manual checkpoint: `{"id":"…","paths":[…]}` |
| `GET /v1/checkpoints/{id}/plan` | Preview a restore. Changes nothing |
| `POST /v1/checkpoints/{id}/restore` | Restore. Needs `{"approve":true}` in the body |
| `POST /v1/sessions/{id}/approvals/{approval_id}` | Answer an `approval` event: `{"approve":true}` |

```sh
export RSCH_SERVER_TOKEN=$(openssl rand -hex 32)
rsch serve &
curl -s -H "Authorization: Bearer $RSCH_SERVER_TOKEN" localhost:7878/v1/tools
SID=$(curl -s -XPOST -H "Authorization: Bearer $RSCH_SERVER_TOKEN" localhost:7878/v1/sessions | jq -r .id)
curl -N -H "Authorization: Bearer $RSCH_SERVER_TOKEN" -H 'content-type: application/json' \
  -d '{"content":"list the TODOs"}' localhost:7878/v1/sessions/$SID/messages
```

`rsch serve` saves sessions like the UI does.

## Long sessions

Before each model call, tool results older than the last eight messages are shortened (head and tail kept) once the
history passes 300,000 bytes of text, roughly 75,000 tokens. Set `RSCH_CONTEXT_BYTES` to change that.
This is deterministic and makes no model call. Recent messages are never touched, and the user is
told when it happens. It does not summarise the conversation.

## Loop guard

Small local models often get stuck. The guard checks each batch of tool calls for three patterns: the
same calls with the same results three times, A-B-A-B alternation, and three failed batches in a row.
The first trip sends the model a corrective hint. A second trip ends the turn. Each turn is also capped
at 40 steps.

## Layout

| Crate | Contents |
| --- | --- |
| `crates/core` | Message types, providers (OpenAI-compatible, Anthropic, mock), tool registry, permission modes and approvals, path confinement, built-in tools, diffs, skills, `AGENTS.md` loading, context shortening, command sandbox, session store, checkpoints, loop guard, agent loop |
| `crates/plugins` | `graph`, `rea`, `todos`, `loc`, `project_info`, git tools, `web_fetch`, custom tools, MCP client, commit secret scan and pull request helper |
| `crates/server` | axum REST and SSE server, bearer auth, saved sessions, sub-agent tool, OpenAPI document, typed client |
| `crates/tui` | ratatui interface (REST client only) |
| `crates/cli` | The `rsch` binary |

## What is not available

RSCH used to be a Go program, and the Go code has been removed from this repository. It is in Git history,
and its documents are in [docs/go-archive](docs/go-archive/), where they describe code that no longer
exists. These parts of the Go program have **no Rust equivalent yet**:

- **Providers:** native Bedrock, Vertex AI, Azure OpenAI and Copilot, and Sign in with ChatGPT. Anthropic is
  tested only against the documented request and response format, not a live account. Gemini, Groq, xAI
  and DeepSeek use their OpenAI-compatible endpoints and are not tested against live accounts either.
- **Execution:** a sandbox on macOS (Seatbelt) or Windows. The Linux sandbox was tested only through its
  argument builder, because the build machine does not allow `bwrap` to create namespaces. Run `rsch doctor`
  on your machine to see whether it is active.
- **Context:** the Go token optimiser and benchmark, summarising long histories (old tool output is only
  shortened), and SQLite storage (sessions are JSON files).
- **Integration:** LSP, hooks, steering, memory, and MCP resources, prompts and HTTP transport.
- **Commands:** the inspection commands (`analyze`, `security`, `dependencies`, `review`, `explain`,
  `architecture`, `verify`, `evidence`, `replay` and the rest), goals, specs and workflows, and the
  Go `git` helpers other than `smart-commit` and `pr`. `checkpoint` is ported, but the Go checkpoint's
  session, goal, task and agent metadata and `fork` experiments are not.
- **Distribution:** a release workflow and installer exist but have never run against GitHub, and no
  release is published. There is no Homebrew formula, no Linux arm64 build, and no Windows build.
- **Windows:** the code has never been run on Windows. CI builds it there as an experiment, and it is
  allowed to fail.

## Origin

RSCH began as a fork of [OpenCode](https://github.com/opencode-ai/opencode). The attribution and licence
terms for that history are in [NOTICE](NOTICE) and [LICENSE](LICENSE).

## Tests

`cargo test --workspace` runs 93 tests, and `cargo clippy --workspace --all-targets -- -D warnings` is clean. They cover path
confinement and symlink escape, the permission table, approvals (approved, declined and fail-closed), diff
previews, loop-guard patterns, context shortening, skill validation, Anthropic message conversion, the
sandbox argument builder, session storage (round trip, private file modes, id validation), checkpoints
(restore, undo of a restore, file modes, corrupt or missing copies, tampered manifests, bad ids, links,
pruning, oversize files, and refusing a write when its checkpoint cannot be saved), the agent loop through
the mock provider, the code graph, reverse-engineering helpers, git tools, the commit secret scan, commit
and pull request previews (including a fake `gh` that records its arguments), the web fetcher (address
blocking, redirects, credentials in URLs), custom tools (trust rules, name clashes, stdin and exit codes),
an MCP handshake and tool call against a scripted server, and the REST API (auth, SSE, approvals,
persistence and resume in a fresh server, traversal ids, the sub-agent, and an agent edit followed by a
rewind and an undo of the rewind).

Not covered by automated tests: the UI (checked by hand in a pseudo-terminal), the live sandbox, `gh pr
create` against GitHub, and any real model or hosted provider. Some tests set process environment variables
such as `HOME` and `PATH`, so a failure that appears only in a full parallel run is worth reporting.
