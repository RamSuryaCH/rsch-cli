---
name: rsch-safe-automation
description: Automate RSCH while preserving explicit approval and a way back.
---

# Safe automation

Use `rsch exec` for headless runs. It never opens the UI. Choose the permission mode explicitly with
`--mode`. For machine-readable output use `rsch exec --json`, which prints one JSON event per line.

Exit codes: `0` success, `1` command failure (the message is on stderr as `rsch: <message>`), `2` a usage
error, or `doctor` finding no model provider. Keep stdout and stderr separate in automation.

Permission modes:

- `read-only` (default for everything except the UI): reads run, writes and commands are denied.
- `ask`: writes and commands need approval. `exec` has nobody to ask, so it declines them.
- `workspace-write`: file edits run, commands need approval.
- `full`: everything runs without asking. Only use it when the user has said so.

Safety-sensitive operations:

- `rsch checkpoint restore <id>` prints a plan and fails until rerun with `--approve`.
- `rsch git smart-commit` previews unless `--commit` is given. It refuses likely secrets and sensitive files.
- `rsch git pr` previews unless `--create` is given. It never pushes.
- `rsch sessions delete <id>` removes data immediately. Get the user's confirmation first.
- Repository-supplied MCP config (`.mcp.json`, `.rsch/mcp.json`) is ignored, and repository tool manifests
  always ask, unless the user set `RSCH_TRUST_PROJECT=1`. Do not set it yourself.
- Over REST, approvals are answered only through `POST /v1/sessions/{id}/approvals/{approval_id}`, and a
  restore needs `{"approve":true}` in the body.

Prefer bounded queries (`--limit`, `offset`/`limit` on `read_file`) and keep the exit status and any
checkpoint ids for auditing.
