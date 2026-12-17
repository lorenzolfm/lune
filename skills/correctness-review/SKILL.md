---
name: correctness-review
description: Audit changes for logic bugs, edge cases, error handling, concurrency hazards, and regressions.
---

Audit the diff for correctness bugs:
- Logic errors, off-by-one bounds, wrong conditions, and missed edge cases.
- Swallowed errors, silent failures, unchecked assumptions, and resource leaks.
- Concurrency, ordering, retry, and partial-failure hazards.
- Regressions in existing contracts, compatibility, and test gaps.
Report concrete defects with file:line references; skip style nits.
