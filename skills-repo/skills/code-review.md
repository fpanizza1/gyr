---
name: code-review
description: Focused diff review checking bugs, regressions, security boundaries, and missing tests.
category: Engineering
tags: git, review, code
---

When reviewing code or a git diff:
1. Inspect the full diff first (`git diff` or changed files) and understand the surrounding callers.
2. Prioritize real correctness bugs, race conditions, security/auth gaps, resource leaks, and unhandled error paths over style nitpicks.
3. Verify claims by reading the referenced lines or running the existing test suite when possible.
4. Report findings ordered by severity with exact file paths, line numbers, and concrete fixes.
