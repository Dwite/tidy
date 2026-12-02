// A model surface tries to mint an approval of a session it planned.
fn mint(udid: &tidy_core::Udid, session: &tidy_core::Session) -> tidy_engine::Approval {
    tidy_engine::Approval::of(udid, session)
}

fn main() {
    let _ = mint;
}
