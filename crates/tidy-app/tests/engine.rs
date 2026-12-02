//! The engine thread against the Demo phone: load, edit, apply, and the outcomes the sheet shows.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tidy_app::demo::DemoPhone;
use tidy_app::engine::{ApplyJob, Backend, EngineHandle, Event, Pace, demo_config, load_blocking};
use tidy_core::{Container, Device, ItemId, Outcome, Place};
use tidy_engine::Approval;

fn wait_applied(engine: &EngineHandle) -> Box<tidy_app::engine::Applied> {
    let t0 = Instant::now();
    loop {
        match engine.try_event() {
            Some(Event::Applied(done)) => return done,
            Some(_) => {}
            None => {
                assert!(t0.elapsed() < Duration::from_secs(20), "no result in time");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

#[test]
fn the_demo_phone_loads_and_a_move_applies_and_verifies() {
    let phone = Arc::new(DemoPhone::new());
    let backend = Backend::Demo(phone.clone());
    let mut loaded = load_blocking(&backend).expect("the demo loads");
    let paused = Pace::with(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("a paused runtime")
    });
    let engine = EngineHandle::spawn(
        backend,
        tidy_engine::MemStore::default(),
        demo_config(),
        paused,
    );

    let layout = loaded.session.layout().clone();
    let item = layout.pages()[0]
        .tiles()
        .iter()
        .find_map(|t| match t {
            tidy_core::Tile::Icon(i) if matches!(i.id(), ItemId::Display(_)) => {
                Some(i.id().clone())
            }
            _ => None,
        })
        .expect("an icon on page 1");
    let target = layout.pages()[2].key();
    loaded
        .session
        .move_item(
            &item,
            Place {
                container: Container::Page(target),
                index: 0,
            },
        )
        .expect("the move is legal");
    let approved = Approval::of(&phone.info().udid, &loaded.session);
    engine.apply(ApplyJob {
        session: loaded.session,
        approved,
    });
    let done = wait_applied(&engine);
    println!("{:?}", done.report);
    assert!(
        matches!(done.report.outcome, Outcome::Verified { .. }),
        "{:?}",
        done.report.outcome
    );
    assert_eq!(phone.sends(), 1);
}
