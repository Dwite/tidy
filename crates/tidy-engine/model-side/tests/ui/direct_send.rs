// A model surface tries to send to the phone itself, past the tools and the runner: through the
// write half of a device, which it could find on any device type that has one.
#[allow(dead_code)]
async fn send<D: tidy_engine::WriteDevice>(dev: &D) -> Result<(), tidy_engine::SendError> {
    dev.send_icon_state(&Default::default(), std::time::Duration::ZERO)
        .await
        .map(drop)
}

fn main() {}
