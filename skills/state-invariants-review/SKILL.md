---
name: state-invariants-review
description: Audit types and state transitions to make illegal states unrepresentable and enforce invariants.
---

Audit the diff for state and invariant flaws:
- Invalid states representable in types, flags, or optional fields.
- Missing boundary validation or invariants relying on caller discipline.
- Transitions leaving partial, stale, or inconsistent state on error.
- Unbounded collections, missing limits, or silent truncation.
Report concrete defects with file:line references; skip style nits.
