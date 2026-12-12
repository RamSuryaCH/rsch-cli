---
name: rsch-trigger
description: Decide when RSCH is an appropriate tool and identify required prerequisites.
---

# When to use RSCH

Use RSCH when the task benefits from repository-aware coding assistance, including:

- exploring or explaining a codebase (`rsch graph`, `rsch exec`);
- running an interactive or non-interactive coding prompt;
- inspecting a binary, an Electron `app.asar`, or the strings in a file (`rsch rea`);
- previewing a commit or pull request with a secret scan (`rsch git`);
- saving and restoring copies of files (`rsch checkpoint`);
- listing saved sessions, skills, tools and MCP servers.

Before invoking a command, run `rsch <command> --help`. Use `rsch doctor` to check prerequisites. It exits
with status 2 when no model provider is found. `exec` and the UI need a provider. `graph`, `rea`, `run`,
`tools`, `checkpoint` and `git` do not.

Do not use RSCH when a deterministic, read-only local command already answers the question more directly. Do
not run restore, commit, pull request, session deletion or `--mode full` paths without the user's authority.

These `agent/` documents are guidance for clients reading the repository. RSCH does not return them inline
with command output.
