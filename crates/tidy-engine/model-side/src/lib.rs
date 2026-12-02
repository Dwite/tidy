//! The model side of tidy, as the compiler sees it (O§9).
//!
//! Model surfaces (`tidy-mcp`, `tidy-chat`) depend on `tidy-engine` without the feature
//! `human-gate`. This crate does the same, and its `trybuild` test (`tests/gate.rs`) compiles
//! model code that tries to approve a request, mint an `Approval`, or start the runner: each try
//! must fail to compile. The same test compiles model code that uses every model tool, so the
//! failures come from the gate and not from a typo.
//!
//! The proof runs in its own crate because `trybuild` builds its cases with the features of the
//! crate that runs it, and `tidy-engine`'s own tests turn `human-gate` on.
//!
//! `cargo check -p tidy-model-side` is the isolated build of a model surface: in it,
//! `tidy-engine` has no `human-gate`.
