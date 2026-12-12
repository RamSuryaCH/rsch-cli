---
name: refactor
description: Restructures code without changing behaviour, in small steps that keep the tests green. Use when the user asks to clean up, rename, split or simplify code.
license: MIT
---

# Refactor

1. Find the tests that cover the code. Run them and confirm they pass before you start. If there are none, tell the user and propose a characterization test first.
2. Use the `graph` tool (`query`, `deps`) to see who references the code you will change.
3. Change one thing at a time: rename, extract, move, or inline. Run the tests after each step.
4. Do not mix behaviour changes into a refactor. If you spot a bug, note it and report it at the end.
5. Finish with the test results and a short list of what moved.
