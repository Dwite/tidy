//! Review round 8, finding 1b: every answer of the phone voids an older apply proof, whatever it
//! is. A core `Session` on the device's `Looks` matches a readback and gets a proof; then the
//! device sends one more request, and the phone answers it with a reply, an error envelope, a
//! reply that is not a plist, a dropped connection, or nothing before the timeout. The app never
//! hands that answer to the session, and the proof no longer applies. Scripted wires, synthetic
//! ids only.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Script, Scripted, binary, dict, framed};
use plist::Value;
use tidy_core::{
    Container, DecodeError, Device, DeviceError, DeviceInfo, Grid, ItemId, Place, RawReply,
    ReadbackPolicy, TargetHeld, Transport, Udid, WriteFacts,
};
use tidy_device::{Limits, Session};

/// A phone of its own for each test: `Looks` are shared per phone in a process, and the tests
/// of this file run at once.
fn info(n: u8) -> DeviceInfo {
    DeviceInfo {
        udid: Udid::parse(&format!("00008000-00000000000000{n:02X}")).unwrap(),
        transport: Transport::Usb,
    }
}

fn app(name: &str) -> Value {
    let id = format!("com.example.{name}");
    dict(vec![
        ("bundleIdentifier", id.clone().into()),
        ("displayIdentifier", id.into()),
    ])
}

/// An icon state with an empty dock and one page.
fn state(names: &[&str]) -> Vec<u8> {
    binary(&Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(names.iter().map(|n| app(n)).collect()),
    ]))
}

fn grid() -> Arc<Grid> {
    Arc::new(Grid::default())
}

/// The phone reads `[a, b]`, the draft puts `b` first, and the phone reads `[b, a]` after the
/// write: a match. Returns the session, the proof and its reply. `then` scripts the answer to
/// the next request.
async fn proved(
    n: u8,
    then: Script,
) -> (Session<Scripted>, tidy_core::Session, TargetHeld, RawReply) {
    let wire = Scripted::new(vec![
        Script::Serve(framed(&state(&["a", "b"]))),
        Script::Serve(framed(&state(&["b", "a"]))),
        then,
    ]);
    let dev = Session::new(wire, info(n)).with_limits(Limits {
        timeout: Duration::from_millis(50),
        ..Limits::default()
    });
    let base = dev.read_icon_state().await.unwrap();
    let (mut s, _) = tidy_core::Session::read(&base, grid(), dev.looks()).unwrap();
    let page = s.layout().pages()[0].key();
    let b = ItemId::Display(tidy_core::DisplayId::parse("com.example.b").unwrap());
    s.move_item(
        &b,
        Place {
            container: Container::Page(page),
            index: 0,
        },
    )
    .unwrap();
    let read = dev.read_icon_state().await.unwrap();
    let held = s
        .compare_readback(
            &read,
            grid(),
            &base,
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .unwrap()
        .held()
        .cloned()
        .expect("a match");
    (dev, s, held, read)
}

/// The proof of [`proved`] no longer applies, and the session is as it was.
fn void(s: &mut tidy_core::Session, held: &TargetHeld, read: &RawReply) {
    let draft = s.layout().clone();
    assert_eq!(
        s.readback_after_apply(read, grid(), held),
        Err(DecodeError::NotVerified)
    );
    assert_eq!(s.layout(), &draft);
    assert!(s.can_undo());
}

#[tokio::test]
async fn with_no_answer_since_the_proof_applies() {
    let (_dev, mut s, held, read) = proved(1, Script::Hang).await;
    s.readback_after_apply(&read, grid(), &held).unwrap();
}

#[tokio::test]
async fn a_newer_reply_voids_the_proof() {
    let then = Script::Serve(framed(&state(&["a", "c"])));
    let (dev, mut s, held, read) = proved(2, then).await;
    dev.read_icon_state().await.unwrap();
    void(&mut s, &held, &read);
}

#[tokio::test]
async fn an_error_envelope_voids_the_proof() {
    let envelope = binary(&dict(vec![("error", "busy".into())]));
    let (dev, mut s, held, read) = proved(3, Script::Serve(framed(&envelope))).await;
    assert!(matches!(
        dev.read_icon_state().await,
        Err(DeviceError::DeviceSaid(_))
    ));
    void(&mut s, &held, &read);
}

#[tokio::test]
async fn a_reply_that_is_not_a_plist_voids_the_proof() {
    let (dev, mut s, held, read) = proved(4, Script::Serve(framed(b"not a plist"))).await;
    assert!(matches!(
        dev.read_icon_state().await,
        Err(DeviceError::Protocol(_))
    ));
    void(&mut s, &held, &read);
}

#[tokio::test]
async fn a_dropped_connection_after_the_request_voids_the_proof() {
    // The frame header promises more bytes than the phone sends before it goes away.
    let cut = framed(&state(&["a", "c"]))[..10].to_vec();
    let (dev, mut s, held, read) = proved(5, Script::Serve(cut)).await;
    assert_eq!(dev.read_icon_state().await, Err(DeviceError::Gone));
    void(&mut s, &held, &read);
}

#[tokio::test]
async fn a_timeout_after_the_request_voids_the_proof() {
    let (dev, mut s, held, read) = proved(6, Script::Hang).await;
    assert_eq!(
        dev.read_icon_state().await,
        Err(DeviceError::Timeout(tidy_core::Op::IconState))
    );
    void(&mut s, &held, &read);
}

#[tokio::test]
async fn an_answer_to_another_request_voids_the_proof() {
    let metrics = binary(&dict(vec![("homeScreenIconColumns", 4.into())]));
    let (dev, mut s, held, read) = proved(7, Script::Serve(framed(&metrics))).await;
    dev.read_metrics().await.unwrap();
    void(&mut s, &held, &read);
}

#[tokio::test]
async fn a_device_made_again_for_the_phone_voids_the_proof() {
    let (_dev, mut s, held, read) = proved(8, Script::Hang).await;
    let again = Session::new(
        Scripted::new(vec![Script::Serve(framed(&state(&["a", "c"])))]),
        info(8),
    );
    again.read_icon_state().await.unwrap();
    void(&mut s, &held, &read);
}

#[tokio::test]
async fn an_older_reply_is_not_judged() {
    let then = Script::Serve(framed(&state(&["a", "c"])));
    let (dev, mut s, _, read) = proved(9, then).await;
    dev.read_icon_state().await.unwrap();
    assert_eq!(
        s.compare_readback(
            &read,
            grid(),
            &read,
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        ),
        Err(DecodeError::NotTheLastLook)
    );
}
