//! The model side of tidy, as the compiler sees it (O§9).
//!
//! Model surfaces (`tidy-mcp`, `tidy-chat`) depend on `tidy-engine` without the feature
//! `human-gate`. This crate does the same, and its `trybuild` test (`tests/gate.rs`) compiles
//! model code that tries to approve a request, mint an `Approval`, start the runner, or send
//! through the write port (`WriteDevice`): each try must fail to compile. The same test compiles model code that uses every model tool, so the
//! failures come from the gate and not from a typo.
//!
//! The proof runs in its own crate because `trybuild` builds its cases with the features of the
//! crate that runs it, and `tidy-engine`'s own tests turn `human-gate` on.
//!
//! The proof holds in an isolated build only. A workspace build unifies features, and
//! `tidy-engine`'s own tests turn `human-gate` on, so there a model crate that reaches a gated
//! item still compiles. `scripts/model-side-guard.sh` builds each model crate alone
//! (`cargo check -p tidy-model-side`), and checks its feature graph and its manifest; CI runs it.
