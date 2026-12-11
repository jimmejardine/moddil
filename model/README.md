# Core model

The **mechanised model of Moddil's core in Lean**: the source of truth for the core rules
([`specs/definition.md`: Two artefacts, one meaning](../specs/definition.md#two-artefacts-one-meaning)).

**Status:** starts after slice S5, once ownership, traits, errors and effects have settled
([roadmap](../specs/roadmap.md#milestones)).

## Covers

- Dynamic semantics, type and effect soundness, and borrows, in the style of RustBelt
  ([`specs/correctness.md`: A formal semantics of the core](../specs/correctness.md#a-formal-semantics-of-the-core)).
- The reference shows the core rules as inference rules **generated from these definitions**, so the
  two cannot drift.
- It validates the conformance suite's core tests.
