---
name: debugging
description: Finds the root cause of a bug or failing test before changing code. Use when something crashes, a test fails, or behaviour differs from what the user expects.
license: MIT
---

# Debugging

1. Reproduce first. Run the failing command or test and capture the exact error. If you cannot reproduce it, say so and ask for details.
2. Read the error from the bottom up. Open the file and line it names.
3. Form one hypothesis and a cheap check that would disprove it (a grep, a print, a smaller test). Run the check.
4. Repeat until you can explain the cause in one sentence, with evidence.
5. Fix the cause, not the symptom. Keep the change small.
6. Re-run the original failing command, then the wider test suite.
7. Report: cause, fix, and what you ran to verify.

Do not retry the same failing command unchanged. If two hypotheses in a row fail, step back and re-read the code around the failure.
