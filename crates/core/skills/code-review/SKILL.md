---
name: code-review
description: Reviews code changes for bugs, security problems, missing tests and unclear design. Use when the user asks for a review, or before committing or opening a pull request.
license: MIT
---

# Code review

1. Get the change. Run `git diff` (and `git diff --staged`). If there is no diff, ask which files to review.
2. Read each changed file in full, not only the diff, so you see the surrounding code.
3. Check, in this order:
   - **Correctness:** off-by-one errors, unhandled errors, wrong assumptions about null/empty input, race conditions.
   - **Security:** unvalidated input, injection, secrets in code or logs, path traversal, unsafe deserialization.
   - **Tests:** is the new behaviour tested, including the failure path? Do existing tests still describe reality?
   - **Design:** naming, duplicated logic, needless abstraction, public API changes.
4. Report findings as a list. For each: `file:line`, severity (blocker, should-fix, nit), what is wrong, and a concrete fix.
5. End with a one-line verdict. Do not pad the review with praise. If you found nothing, say what you checked.
