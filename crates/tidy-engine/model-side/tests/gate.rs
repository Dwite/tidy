//! Model code cannot approve a write (O§9): with `tidy-engine` built without `human-gate`, each
//! case in `tests/ui` fails to compile, and the cases in `tests/pass` (model code that calls every
//! model tool) compile and run.

#[test]
fn model_code_cannot_approve() {
    let t = trybuild::TestCases::new();
    t.pass("tests/pass/*.rs");
    t.compile_fail("tests/ui/*.rs");
}
