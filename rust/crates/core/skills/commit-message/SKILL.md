---
name: commit-message
description: Writes a clear git commit message from the staged changes. Use when the user asks to commit, or asks for a commit message.
license: MIT
---

# Commit message

1. Run `git status` and `git diff --staged`. If nothing is staged, say so and ask what to stage; do not stage files yourself.
2. Check `git log -5 --format=%s` and match the repository's style (for example Conventional Commits).
3. Write a subject of at most 72 characters, in the imperative mood ("add", not "added"). No trailing period.
4. Add a body only if the reason for the change is not obvious. Explain why, not what; the diff shows what.
5. Show the message to the user. Only run `git commit` if they asked you to.
