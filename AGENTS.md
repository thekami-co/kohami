## Rust guardrails
- Encode invariants in types and ownership. Use `Option` and `Result` for expected absence and failure; propagate errors with context.
- Follow `.github/workflows/ci.yml` for formatting, strict Clippy, and tests. Prove critical invariants with deterministic edge or property tests; use doctests for public examples.
- Keep the UI user-friendly and simple. Model selection should expose model search and model choice only; do not surface reasoning levels or defaults in the picker.
- Turn recurring review findings into enforcement: built-in lint first, narrowly scoped Dylint only when a critical project rule cannot otherwise be checked.
- Reference: [Making AI-Generated Rust Code Trustworthy](https://medium.com/@lagarciag/making-ai-generated-rust-code-trustworthy-3403966b69db).
