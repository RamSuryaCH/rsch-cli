---
name: rsch-verification-and-evidence
description: Verify changes with the project's own checks and report only what was observed.
---

# Verification and evidence

Run the project's checks for source changes, starting narrow and expanding when appropriate:

```sh
cargo fmt --all
cargo test -p <changed-crate>
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

`make check` runs the same formatting, lint and test steps CI runs.

Review what changed before reporting it:

```sh
rsch run git_status
rsch run git_diff
```

If you saved a checkpoint, `rsch checkpoint plan <id>` shows the difference from the saved state without
changing anything.

Treat only observed command results as evidence. Record the command, scope, environment, exit status and
relevant output. A model response or a generated plan is not proof that tests or acceptance criteria passed.
Some tests skip themselves when `git`, `python3` or `bwrap` is missing or unusable, so say so when you rely on
one of them. A skipped test is not a pass.
