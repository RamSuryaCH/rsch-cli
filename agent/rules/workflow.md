---
name: rsch-workflow
description: Use RSCH through a conservative inspect, act, and verify workflow.
---

# Operating workflow

1. Set the workspace explicitly with `--root <path>` when the current directory may be ambiguous.
2. Discover the live interface with `rsch --help` and `rsch <command> --help`. Project instructions come from
   `AGENTS.md` (or `CLAUDE.md`) at the workspace root. Only the root file is read.
3. Establish a read-only baseline:

   ```sh
   rsch doctor
   rsch tools
   rsch skills
   ```

4. Gather focused context before asking a model to act:

   ```sh
   rsch graph summary
   rsch graph query <symbol>
   rsch graph deps <file>
   rsch run todos
   rsch run read_file '{"path":"src/lib.rs","offset":1,"limit":80}'
   ```

5. Choose an execution mode deliberately:

   ```sh
   rsch                                   # interactive UI; requires a terminal
   rsch exec "Summarize this repository"  # non-interactive, read-only by default
   rsch exec --json --mode workspace-write "Fix the typo in README.md"
   ```

   `exec` has nobody to ask, so a tool call that needs approval is declined. `--mode full` runs everything
   without asking. Do not choose it on your own initiative.

6. Review the change before reporting it: `rsch run git_status`, `rsch run git_diff`, then the project's own
   tests. For a risky edit, save a checkpoint first: `rsch checkpoint create <id> <paths...>`.
7. Report commands run, exit status, files changed, remaining risks, and any skipped verification. Never infer
   completion from a model response alone.

Output is human text by default. `rsch exec --json` prints one JSON event per line. The tool commands
(`run`, `graph`, `rea`) print the tool's own output, which is JSON for the plugin tools.
