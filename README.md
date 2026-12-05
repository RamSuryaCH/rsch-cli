# RSCH CLI

**Fewer tokens, more done: a local-first AI coding agent for the terminal that sends the model only the context it needs.**

RSCH aims to run entirely on your machine, with Ollama or another local OpenAI-compatible server as the
model and no cloud service or API key required. Hosted providers (Anthropic, OpenAI, Gemini, and others)
are optional and bring-your-own-key. Every action is approval-gated.

![RSCH demo recorded on Linux x86-64: doctor, search, context, and mcp serve queried with the MCP Inspector](docs/assets/rsch-demo-linux.gif)

<sub>Recorded on Linux x86-64 with the real binary built from this repository (`docs/assets/rsch-demo-linux.gif`). None of the commands shown call a model. Not recorded on macOS.</sub>

## Token optimisation: what works today and what is planned

The optimizer is on by default and runs on every model request, in the TUI and in `rsch exec`. Turn it off
with `--no-optimize` or `RSCH_OPTIMIZER=off`.

| Technique | Status (verified 2026-11-24 on Linux) |
| --- | --- |
| Token-budgeted context: `rsch context "<query>" --budget N` returns ranked file and line matches with provenance inside an approximate budget | **Works.** In the demo, a 400-token budget used 395 tokens across 3 selected files |
| Smart file and line selection: `rsch search`, plus `get_context` and `search_repository` over MCP | **Works** for search and context retrieval. Not yet wired automatically into the agent loop |
| Tool-output trimming: head and tail kept, with a marker saying how many lines were cut; 16 KB cap on the two most recent outputs, 4 KB on older ones | **Works** (`internal/optimizer`, unit-tested, used in the agent loop) |
| Deduplication of repeated tool outputs (for example the same file read twice): the latest copy is kept, older copies become a reference | **Works** (unit-tested; fires in the benchmark) |
| Content-hash cache: each block is rewritten once and reused byte-for-byte on later turns, so the prompt prefix stays stable | **Works** (unit-tested). It does not by itself remove tokens |
| Compaction outside the TUI: oldest tool outputs are stubbed when history exceeds 60% of the model's context window | **Works** in unit tests. It did not trigger in the benchmark tasks. The inherited LLM auto-compact remains TUI-only |
| Per-request accounting: history tokens before and after (estimated at 4 bytes per token) | **Works.** `rsch exec` prints a summary line to stderr. Not yet in the TUI or exec JSON |
| Measured token savings ([bench/tokens](bench/tokens/README.md), tiktoken o200k_base, deterministic replay, no model calls) | **Median 7.7% over 8 tasks.** 5.5–22.9% on this repository, 0% on a tiny sample repository. Mixed; see the method |

Token counts in `rsch context` are approximate: about 4 bytes per token (`approximateTokens` in `internal/intelligence`), not a model tokenizer.

**Defaults today (local first):** with no model configured, RSCH probes Ollama (`http://localhost:11434/v1`)
and then LM Studio (`http://localhost:1234/v1`) with a 750 ms timeout and uses the first chat model it finds,
skipping embedding models. `LOCAL_ENDPOINT` picks a server explicitly, and an explicit `agents.coder.model`
always wins. A hosted provider is used only when it is configured that way or when no local server answers.
`rsch exec` prints the provider in use to stderr (for example
`rsch: using local (auto-detected http://localhost:11434/v1), model llama3.2-3b-16k:latest`), and `rsch doctor`
reports it as `provider-in-use`. Set `RSCH_NO_LOCAL_DETECT=1` to turn probing off.

## Built on OpenCode, and what is new

RSCH is a solo project by Ram Surya Chelluboyina, built on top of
**[opencode-ai/opencode](https://github.com/opencode-ai/opencode)**, the original Go implementation of OpenCode by Kujtim Hoxha
(MIT). Upstream was archived in September 2025, and its authors continued the work as
[Charm Crush](https://github.com/charmbracelet/crush). RSCH is **not** the TypeScript
`sst/opencode` (now `anomalyco/opencode`), and it is not affiliated with or endorsed by either team.
See [NOTICE](NOTICE) for the attribution details.

**From upstream (commit `73ee493`, 2025-09-17):** the Bubble Tea TUI, the provider adapters (OpenAI,
Anthropic, Gemini, Bedrock, Groq, Azure, Copilot, OpenRouter, local), the core file, grep and bash tools, the LSP
client, the SQLite session store, custom commands, and the MCP *client*.

**Added in RSCH** (measured with `git diff --no-index` against that upstream commit):

| | Upstream | RSCH |
| --- | --- | --- |
| Go lines (incl. tests) | ~42k | ~112k |
| `_test.go` files | 4 | 202 |
| CLI subcommands | root command only | 58 (`rsch --help`) |
| Files changed vs upstream | | 524 (+77,100 / −4,604 lines; 248 new files) |

Main additions:

- **Governed execution.** Permission policy, explicit approvals (non-interactive mode denies by default
  unless `--auto-approve` is given), workspace boundaries, secret redaction, and OS sandbox adapters (macOS
  `sandbox-exec`/Seatbelt and Linux bubblewrap).
- **Repository intelligence for token efficiency.** `rsch search` and `rsch context --budget N` return
  ranked, line-level matches with provenance (file, line and content hash) inside an approximate token budget,
  so an agent can load only what it needs.
- **MCP server mode.** `rsch mcp serve` exposes `search_repository`, `get_context`, and
  `explain_instructions` over stdio to any MCP client. These tools are read-only and make no model calls.
- **Headless and automation.** `rsch exec` with `text`, `json` or versioned `jsonl` output, an optional
  workspace-local JSON Schema for the final answer (`--output-schema`), and an HTTP/SSE service (`rsch server`).
- **Workflow state and safety nets.** Approval-gated checkpoints and rewind (`rsch checkpoint`,
  `rsch rewind`), isolated Git experiments (`rsch experiment`, `rsch fork`), persisted background jobs
  (`rsch run`, `rsch jobs`, `rsch stop`), specs with traceability (`rsch spec`), evidence and audit
  records (`rsch evidence`, `rsch audit`, `rsch why`), and an independent read-only review command (`rsch review`).
- **Project resources.** Repository-defined agents (`rsch agent`), skills (`rsch skill`), plugins
  (`rsch plugin`), scoped memory (`rsch memory`), and AGENTS.md hierarchy resolution
  (`rsch instructions explain`).
- **Operability.** `rsch doctor` runs 22 read-only capability checks, and `rsch cost` shows per-session
  token and cost totals.

## Architecture

```mermaid
flowchart LR
  subgraph Clients
    TUI["TUI (Bubble Tea)<br/>internal/tui"]
    EXEC["rsch exec / -p<br/>text · json · jsonl"]
    HTTP["rsch server<br/>HTTP + SSE"]
    MCPS["rsch mcp serve<br/>MCP stdio"]
    INSP["inspection commands<br/>search · context · doctor · review"]
  end

  subgraph Core
    APP["internal/app<br/>composition, prompt workflow"]
    AGENT["internal/llm/agent<br/>agent loop + repeat guard"]
    PROV["internal/llm/provider<br/>OpenAI · Anthropic · Gemini · Bedrock<br/>Azure · Vertex · Copilot · local · mock"]
    TOOLS["internal/llm/tools<br/>view · edit · patch · grep · bash · fetch"]
    MCPC["MCP client tools"]
  end

  subgraph Governance
    PERM["internal/permission<br/>approvals"]
    EXECP["internal/execution<br/>policy"]
    SBX["internal/sandbox<br/>Seatbelt · bubblewrap"]
    PROC["internal/process"]
  end

  subgraph State
    INTEL["internal/intelligence<br/>index, budgeted context"]
    DB[("SQLite<br/>sessions, messages")]
    EVT["events · evidence · audit<br/>checkpoints · jobs (.rsch/)"]
  end

  TUI --> APP
  EXEC --> APP
  HTTP --> APP
  APP --> AGENT --> PROV
  AGENT --> TOOLS --> PERM --> EXECP --> SBX --> PROC
  AGENT --> MCPC
  APP --> DB
  APP --> EVT
  MCPS --> INTEL
  INSP --> INTEL
  INSP --> EVT
```

## Quickstart

RSCH is built from source. **No release binaries are published yet** (see [Honest limits](#honest-limits)).

### macOS (Apple silicon or Intel)

```bash
# Go 1.26 or newer (go.mod declares go 1.26.0)
brew install go git

go install github.com/RamSuryaCH/rsch-cli/cmd/rsch@latest
# or, from a clone: git clone https://github.com/RamSuryaCH/rsch-cli.git && cd rsch-cli && make install

# go install puts rsch in $(go env GOPATH)/bin; add it to PATH once if needed
export PATH="$(go env GOPATH)/bin:$PATH"   # add this line to ~/.zshrc to keep it

rsch --version
rsch doctor            # read-only capability checks; reports the Seatbelt sandbox if available
```

> These macOS steps follow standard Go tooling but **have not been run on a Mac by this README's author**.
> The commands and output shown here were verified on Linux x86-64.

### Linux

```bash
# Install Go 1.26+ from https://go.dev/dl/ or your distro, plus git (and optionally bubblewrap)
go install github.com/RamSuryaCH/rsch-cli/cmd/rsch@latest   # or: make install, from a clone
export PATH="$(go env GOPATH)/bin:$PATH"
rsch doctor
```

### First run

```bash
# No model needed: repository tools
rsch search "func main" --limit 5
rsch context "how are background jobs stopped" --budget 800

# Local model through Ollama, with no API key and no config: RSCH finds it on localhost:11434
ollama serve &                       # if it is not already running
rsch doctor                        # provider-in-use: ok (local (auto-detected http://localhost:11434/v1), ...)
rsch                               # interactive TUI
# Elsewhere? Point at it explicitly (OpenAI-compatible API, so include /v1)
export LOCAL_ENDPOINT=http://gpu-box:11434/v1

# Optional: a hosted provider (bring your own key)
export ANTHROPIC_API_KEY=...        # or OPENAI_API_KEY, GEMINI_API_KEY, ...
rsch exec "Summarize this repository" -q

# Optional: xAI Grok (bring your own key; defaults to grok-4.7 when it is the only key set)
export XAI_API_KEY=...
rsch exec "Summarize this repository" -q
```

The xAI provider comes from upstream OpenCode (OpenAI-compatible endpoint at `api.x.ai`). I updated its model list to Grok 4.7, 4.6, 4.5 and 4.3 on 5 December 2026. That change has unit tests but I have not run it against a live xAI key.

For local models, the server's context window must hold RSCH's agent prompt and tool definitions, which come
to about 10k tokens. Ollama's default is 4096. See [docs/usage.md](docs/usage.md#using-a-self-hosted-model-provider).

### Sign in with ChatGPT (implemented, awaiting live verification)

RSCH implements OpenAI's documented
[Sign in with ChatGPT for open-source tools](https://developers.openai.com/siwc/token-sharing-open-source)
flow, so an eligible ChatGPT Plus or Pro user can use their own plan without an API key. **It has not been tested
against a real ChatGPT account yet.** It is tested only against a fake OAuth server in
`internal/chatgpt` (18 tests, 23 cases with subtests). So treat it as implemented, awaiting live verification, not as working.

Exact commands for the first live check, on a Mac with an eligible ChatGPT account:

```bash
go install github.com/RamSuryaCH/rsch-cli/cmd/rsch@latest
rsch login chatgpt        # opens the browser; approve RSCH CLI and ChatGPT plan usage
rsch chatgpt status       # expect: "Using ChatGPT plan. Manage usage: https://chatgpt.com/settings/usage"
rsch chatgpt models       # the models your plan offers (slug and display name)
rsch chatgpt ask "Reply with exactly: Token sharing works."
rsch logout chatgpt       # revokes the session and clears local tokens
```

- **Sign-in.** `rsch login chatgpt` registers this installation dynamically with `client_id=dynamic_agent_client`,
  `agent_name_hint=RSCH CLI` and a per-installation `ext_agent_host_id`. It uses PKCE (S256), state and nonce, and
  a `127.0.0.1` callback (port 1455, or another free port).
- **Scopes requested:** `openid profile email offline_access resource.invoke chatgpt.tokens.use.direct` for the
  resource `https://api.openai.com/v1`.
- **Verification.** The ID token is checked against OpenAI's JWKS: RS256 signature, issuer, audience (the issued
  client ID), expiry and nonce.
- **Plan usage.** It is turned on only if the token response grants `chatgpt.tokens.use.direct`.
- **Storage.** Credentials go in `chatgpt-host.json` and `chatgpt-auth.json` in RSCH's config directory
  (`~/Library/Application Support/rsch` on macOS, `~/.config/rsch` on Linux). Both files are written atomically
  with `0600` permissions; the OS keychain is not used yet.
- **No secrets in the repo.** There is no client ID or secret here: OpenAI issues the client ID during sign-in.
  The issued ID is saved before the code exchange, so a failed exchange does not register a second client.
- **Tokens.** They are refreshed near expiry, with a lock so two processes don't race the rotating refresh
  token. Logout revokes the refresh token through the discovered `revocation_endpoint`.
- **Requests.** They use the public Responses API (`POST /v1/responses`, `store: false`, `stream: true`) and
  succeed only on `response.completed`. Usage-limit errors link to Manage usage.
- **Checked against live OpenAI endpoints, without signing in:** the discovery document's issuer and endpoints
  match the docs, the production JWKS parses (4 RS256 keys), and the generated authorization URL contains the
  documented parameters.
- **Not yet:** `rsch chatgpt` is a separate command, so the ChatGPT plan is not yet a provider for the main agent
  loop (`rsch` / `rsch exec`), and there is no picker for several accounts.

### Use RSCH from an MCP client

```bash
# Inspect with the official MCP Inspector CLI
npx -y @modelcontextprotocol/inspector --cli rsch mcp serve --method tools/list
```

```jsonc
// Any MCP client that launches stdio servers, for example:
{
  "mcpServers": {
    "rsch": { "command": "/path/to/rsch", "args": ["mcp", "serve", "--cwd", "/path/to/repo"] }
  }
}
```

## Development

```bash
go vet ./...
go test ./...          # 86 packages pass on Linux x86-64 (Go 1.27.3) as of 2026-11-24
```

Run the tests with `LOCAL_ENDPOINT` unset. Discovered local models are added to the generated config schema,
so `cmd/schema`'s snapshot test fails when that variable points at a live server.
Repository working rules for humans and agents are in [AGENTS.md](AGENTS.md).

## Honest limits

- **No releases.** No release has been published. The install script, Homebrew, AUR and package
  instructions that used to be here were removed because they pointed at a repository that does not exist.
  `.goreleaser.yml` and `install` are kept for future use.
- **CI does not run.** `.github/workflows/` exists, but GitHub Actions is not running for this account, so
  there are no CI badges and none should be inferred.
- **macOS is untested here.** The Seatbelt sandbox and its darwin-only tests (`seatbelt_darwin_test.go`)
  cannot run on the Linux machine used for this work. The bubblewrap backend is detected on Linux by
  `rsch doctor`.
- **Small local models loop.** With `llama3.2:3b` (16k context) through Ollama, the agent reaches the model
  and issues tool calls, but the model repeats the same call. RSCH's repeat guard stops the run after 3
  identical requests. No end-to-end coding task has been demonstrated with a local model yet.
- **Copilot provider (inherited, experimental, opt-in).** It is used only with an explicitly provided token
  (`RSCH_COPILOT_TOKEN` or `providers.copilot.apiKey`). RSCH no longer reads other tools' stored Copilot
  credentials or treats `GITHUB_TOKEN` as consent. GitHub officially supports Copilot sign-in only for
  partners such as OpenCode, so treat this path as unsupported. See
  [docs/research.md](docs/research.md#signing-in-with-an-existing-ai-subscription).
- **Homebrew is not published yet.** Install with `go install` or `make install` for now; a
  `RamSuryaCH/homebrew-tap` formula is planned.
- **Work in progress.** Many workflow features are marked `implementing` in RSCH's own feature registry. See
  [docs/roadmap.md](docs/roadmap.md) for the status of each, and [docs/research.md](docs/research.md) for a
  comparison with Codex CLI, OpenCode and Grok Build.

## More documentation

- [docs/usage.md](docs/usage.md): configuration, providers, keyboard shortcuts, custom commands, MCP client, LSP
- [docs/architecture/](docs/architecture/): current state, runtime boundaries, and target state
- [docs/research.md](docs/research.md): feature matrix and developer pain points
- [docs/roadmap.md](docs/roadmap.md): prioritised roadmap with honest status

## Acknowledgments

- [opencode-ai/opencode](https://github.com/opencode-ai/opencode) by Kujtim Hoxha and contributors, the upstream this project builds on.
- [@isaacphi](https://github.com/isaacphi): [mcp-language-server](https://github.com/isaacphi/mcp-language-server), the basis of the upstream LSP client.
- [@adamdottv](https://github.com/adamdottv): upstream design direction and UI/UX.
- The ideas of approval-gated execution and a Seatbelt-confined workspace were inspired by
  [openai/codex](https://github.com/openai/codex). No Codex source code is included.

## License

MIT. See [LICENSE](LICENSE) (upstream copyright retained, plus a copyright line for RSCH's modifications)
and [NOTICE](NOTICE).
