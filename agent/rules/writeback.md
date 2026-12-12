---
name: rsch-writeback
description: Report RSCH results and defects with reproducible, secret-safe evidence.
---

# Writeback and feedback

Return results to the requesting user or the repository's existing issue or review channel. RSCH has no issue
subcommand, so do not invent or advertise one.

For a successful task, include:

- the outcome and changed paths;
- the exact verification commands that passed;
- any checks not run and why;
- checkpoint ids if you saved any, so the user can restore them.

For a defect, include:

- `rsch --version`, platform, and the relevant command;
- the working directory or a sanitized description of it;
- exact arguments with secrets replaced by placeholders;
- exit status and the error text (errors are printed as `rsch: <message>` on stderr);
- expected behavior, actual behavior, and a minimal reproduction;
- whether the problem is deterministic and any safe workaround.

Never write API keys, authorization headers, environment dumps, private source text, or unredacted model or
tool output into logs or issue reports. Saved sessions can contain anything a tool printed, so do not attach
them without checking. Attach only the minimum evidence needed to reproduce the result.
