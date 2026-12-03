// A model surface tries to start the runner, or a Restore, or close an offer, without a human.
fn main() {
    let _ = tidy_engine::apply;
    let _ = tidy_engine::restore;
    let _ = tidy_engine::keep_current;
}
