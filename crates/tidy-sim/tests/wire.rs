//! P21-P24 and the fault script, through `SimSession`: replies, connection reuse, dropped tunnels, slow
//! apply, and a client that dies at every step.
#![allow(clippy::too_many_lines, clippy::similar_names)]

mod common;

use common::{Lists, correct_payload, lists_of, page_mut, request, xml};
use plist::{Dictionary, Value};
use tidy_sim::fixture::demo;
use tidy_sim::{
    ConnId, FaultKind, Faults, LookupOptions, Quirks, ReplyMode, SessionError, SimDevice,
    SimSession, WireEvent, WireStep,
};

fn session(q: Quirks, faults: Faults) -> SimSession<Faults> {
    SimSession::new(SimDevice::new(demo(), q), faults)
}

/// A payload that visibly changes the layout: the first two icons of page 3 swap places.
fn swapped(s: &mut SimSession<Faults>) -> Dictionary {
    let mut p = correct_payload(s.device_mut());
    page_mut(&mut p, 2).swap(0, 1);
    p
}

fn bytes_of(p: &Dictionary) -> Vec<u8> {
    xml(&request(Value::Dictionary(p.clone())))
}

fn fresh_read(s: &mut SimSession<Faults>) -> Lists {
    let c = s.connect().unwrap();
    let r = s.get_icon_state(c).unwrap();
    s.close(c);
    lists_of(&r)
}

fn first_page3_id(l: &Lists) -> String {
    common::item_id(&l[3][0])
}

// ---- P21: a reply proves nothing ------------------------------------------------------------

#[test]
fn p21_sim_catches_waiting_for_a_reply_that_never_comes() {
    let mut s = session(Quirks::ios27_2(), Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    let r = s.set_icon_state(c, &bytes_of(&p)).unwrap();
    assert_eq!(r.reply, ReplyMode::None);
    assert_eq!(s.wait_reply(c, 3), Ok(None), "silence after three steps");
    s.close(c);
    // The write landed anyway. Only a fresh-connection read tells.
    assert_eq!(first_page3_id(&fresh_read(&mut s)), "app.tidy.demo.books");
}

#[test]
fn p21_four_byte_and_late_replies() {
    let mut s = session(Quirks::ideal(), Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    assert_eq!(s.wait_reply(c, 0), Ok(Some(vec![0; 4])));

    let mut q = Quirks::ios27_2();
    q.reply = ReplyMode::Late(5);
    let mut s = session(q, Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    assert_eq!(s.wait_reply(c, 3), Ok(None), "not there yet");
    assert_eq!(
        s.wait_reply(c, 3),
        Ok(Some(vec![0; 4])),
        "five steps have passed"
    );
}

// ---- P22: never reuse a connection after a send ---------------------------------------------

#[test]
fn p22_sim_catches_connection_reuse_after_send() {
    let mut q = Quirks::ios27_2();
    q.reply = ReplyMode::Late(2);
    let mut s = session(q, Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();

    // The next command on the same socket reads the late reply as its answer.
    let got = s.get_icon_state(c).unwrap();
    assert_eq!(got, vec![0; 4]);
    assert!(
        Value::from_reader(std::io::Cursor::new(&got)).is_err(),
        "four bytes are not a plist"
    );
    assert!(s.reused_after_send());
    assert!(
        s.events()
            .iter()
            .any(|e| matches!(e, WireEvent::ReusedAfterSend { .. }))
    );

    // A fresh connection reads the real state.
    assert_eq!(first_page3_id(&fresh_read(&mut s)), "app.tidy.demo.books");
}

#[test]
fn p22_a_fresh_connection_per_command_never_trips_the_log() {
    let mut s = session(Quirks::ios27_2(), Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    s.close(c);
    fresh_read(&mut s);
    assert!(!s.reused_after_send());
    assert_eq!(s.sends(), 1);
}

// ---- P23: a write can drop the tunnel -------------------------------------------------------

#[test]
fn p23_sim_catches_a_write_that_drops_the_tunnel() {
    let faults = Faults {
        drop_tunnel_on_send: true,
        ..Faults::none()
    };
    let mut s = session(Quirks::ios27_2(), faults);
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    assert_eq!(
        s.set_icon_state(c, &bytes_of(&p)).unwrap_err(),
        SessionError::TunnelDropped
    );
    assert_eq!(s.connect().unwrap_err(), SessionError::TunnelDown);
    assert_eq!(s.get_icon_state(c).unwrap_err(), SessionError::TunnelDown);
    assert!(
        s.events()
            .contains(&WireEvent::Fault(FaultKind::TunnelDropped))
    );

    let udid = s.reopen().unwrap();
    assert_eq!(udid, "00000000-0000000000000000");
    assert_eq!(
        first_page3_id(&fresh_read(&mut s)),
        "app.tidy.demo.books",
        "the write applied"
    );
}

#[test]
fn p28_sim_catches_another_phone_after_a_reopen() {
    let faults = Faults {
        drop_tunnel_on_send: true,
        swap_udid_on_reopen: true,
        ..Faults::none()
    };
    let mut s = session(Quirks::ios27_2(), faults);
    let before = s.identify().unwrap();
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    let _ = s.set_icon_state(c, &bytes_of(&p));
    let after = s.reopen().unwrap();
    assert_ne!(
        before, after,
        "a client that pins the UDID must see the swap"
    );
    assert_eq!(after, "00000001-0000000000000000");
    assert_eq!(s.identify().unwrap(), after);
}

// ---- P24: the new state is not there at once ------------------------------------------------

#[test]
fn p24_sim_catches_a_verify_read_without_retries() {
    let mut q = Quirks::ios27_2();
    q.apply_delay_reads = 2;
    let mut s = session(q, Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    s.close(c);
    assert_eq!(
        first_page3_id(&fresh_read(&mut s)),
        "app.tidy.demo.podcasts",
        "first read: still the old state"
    );
    assert_eq!(
        first_page3_id(&fresh_read(&mut s)),
        "app.tidy.demo.podcasts",
        "second read: still old"
    );
    assert_eq!(
        first_page3_id(&fresh_read(&mut s)),
        "app.tidy.demo.books",
        "third read: applied"
    );
}

// ---- the fault script -----------------------------------------------------------------------

#[test]
fn an_app_installed_during_the_write_is_put_on_a_page() {
    let faults = Faults {
        install_app_during_write: Some("app.tidy.demo.latecomer".to_owned()),
        ..Faults::none()
    };
    let mut s = session(Quirks::ios27_2(), faults);
    let p = correct_payload(s.device_mut());
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    assert!(
        s.events()
            .contains(&WireEvent::Fault(FaultKind::AppInstalled(
                "app.tidy.demo.latecomer".into()
            )))
    );
    assert!(common::all_ids(&fresh_read(&mut s)).contains("app.tidy.demo.latecomer"));
}

#[test]
fn failing_reads_fail_in_order_and_then_recover() {
    let faults = Faults {
        fail_reads: 2,
        ..Faults::none()
    };
    let mut s = session(Quirks::ios27_2(), faults);
    let c = s.connect().unwrap();
    assert_eq!(s.get_icon_state(c).unwrap_err(), SessionError::ReadFailed);
    assert_eq!(
        s.lookup(c, &LookupOptions::for_write()).unwrap_err(),
        SessionError::ReadFailed
    );
    assert!(s.get_icon_state(c).is_ok());
}

#[test]
fn a_read_only_session_sends_nothing() {
    let mut s = session(Quirks::ios27_2(), Faults::none());
    let c = s.connect().unwrap();
    s.get_icon_state(c).unwrap();
    s.lookup(c, &LookupOptions::for_write()).unwrap();
    s.metrics(c).unwrap();
    assert_eq!(s.sends(), 0);
    assert!(
        !s.events()
            .iter()
            .any(|e| matches!(e, WireEvent::SetIconState { .. }))
    );
    assert_eq!(s.step(), 4, "one tick per command, no real time");
}

#[test]
fn metrics_report_the_grid() {
    let s = SimDevice::new(demo(), Quirks::ios27_2());
    let m = common::parse(&s.metrics()).into_dictionary().unwrap();
    assert_eq!(
        m.get("homeScreenIconColumns")
            .and_then(Value::as_signed_integer),
        Some(4)
    );
    assert_eq!(
        m.get("homeScreenIconRows")
            .and_then(Value::as_signed_integer),
        Some(6)
    );
    assert_eq!(
        m.get("homeScreenIconDockMaxCount")
            .and_then(Value::as_signed_integer),
        Some(4)
    );
}

#[test]
fn p22_a_reply_that_is_not_due_does_not_answer_a_read() {
    let mut q = Quirks::ios27_2();
    q.reply = ReplyMode::Late(100);
    let mut s = session(q, Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();

    let got = s.get_icon_state(c).unwrap();
    assert_ne!(got, vec![0; 4], "the reply is 100 steps away");
    assert_eq!(first_page3_id(&lists_of(&got)), "app.tidy.demo.books");
    assert!(s.reused_after_send(), "the reuse is logged all the same");

    assert_eq!(s.wait_reply(c, 50), Ok(None), "still not due");
    assert_eq!(s.wait_reply(c, 50), Ok(Some(vec![0; 4])), "due now");
}

#[test]
fn p22_a_second_send_on_the_same_connection_is_logged() {
    let mut s = session(Quirks::ios27_2(), Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    assert!(!s.reused_after_send());
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    assert!(s.reused_after_send());
    assert_eq!(
        s.events()
            .iter()
            .filter(|e| matches!(e, WireEvent::ReusedAfterSend { conn } if *conn == c))
            .count(),
        1
    );
}

/// Two sends on one connection leave two replies in the socket. Each is read at its own due step; the
/// second does not replace the first.
#[test]
fn p22_two_sends_on_one_connection_queue_two_replies() {
    let mut q = Quirks::ios27_2();
    q.reply = ReplyMode::Late(3);
    let mut s = session(q, Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    let first = s.step();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    assert_eq!(s.step(), first + 2);

    assert_eq!(
        s.wait_reply(c, 1),
        Ok(Some(vec![0; 4])),
        "first reply, due at +3"
    );
    assert_eq!(s.step(), first + 3);
    assert_eq!(s.wait_reply(c, 0), Ok(None), "second reply not due yet");
    assert_eq!(
        s.wait_reply(c, 1),
        Ok(Some(vec![0; 4])),
        "second reply, due at +4"
    );
    assert_eq!(s.wait_reply(c, 10), Ok(None), "no third reply");
}

#[test]
fn every_command_after_a_send_is_logged_as_reuse() {
    let mut s = session(Quirks::ios27_2(), Faults::none());
    let p = swapped(&mut s);
    let c = s.connect().unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    s.get_icon_state(c).unwrap();
    s.lookup(c, &LookupOptions::for_write()).unwrap();
    s.metrics(c).unwrap();
    s.set_icon_state(c, &bytes_of(&p)).unwrap();
    let reuses = s
        .events()
        .iter()
        .filter(|e| matches!(e, WireEvent::ReusedAfterSend { .. }))
        .count();
    assert_eq!(reuses, 4);
}

/// The client dies right after each crash point in turn, `wait_reply` included. The whole phone state is
/// either as before the send or as written, never in between, and the log shows what the dead client had
/// sent.
#[test]
fn crash_after_each_step_leaves_before_or_after() {
    fn flow(s: &mut SimSession<Faults>) -> Result<(), SessionError> {
        let c = s.connect()?;
        let before = s.get_icon_state(c)?;
        s.close(c);
        let p = {
            let mut p = correct_payload(s.device_mut());
            page_mut(&mut p, 2).swap(0, 1);
            p
        };
        let c: ConnId = s.connect()?;
        s.lookup(c, &LookupOptions::for_write())?;
        s.set_icon_state(c, &bytes_of(&p))?;
        assert_eq!(s.wait_reply(c, 1)?, Some(vec![0; 4]), "the reply came");
        s.close(c);
        let c = s.connect()?;
        let after = s.get_icon_state(c)?;
        assert_ne!(before, after);
        Ok(())
    }
    let mut q = Quirks::ios27_2();
    q.reply = ReplyMode::FourBytes;

    let before_state = session(q.clone(), Faults::none()).device().state().clone();
    let mut clean = session(q.clone(), Faults::none());
    flow(&mut clean).unwrap();
    let after_state = clean.device().state().clone();
    assert_ne!(before_state, after_state);
    let points: Vec<&WireEvent> = clean
        .events()
        .iter()
        .filter(|e| !matches!(e, WireEvent::Close { .. } | WireEvent::Fault(_)))
        .collect();
    assert!(
        points
            .iter()
            .any(|e| matches!(e, WireEvent::WaitReply { got: 4, .. })),
        "the flow consumes a reply"
    );
    let send_index = points
        .iter()
        .position(|e| matches!(e, WireEvent::SetIconState { .. }))
        .unwrap();

    for k in 0..points.len() {
        let faults = Faults {
            crash_after: Some(WireStep(u32::try_from(k).unwrap())),
            ..Faults::none()
        };
        let mut s = session(q.clone(), faults);
        assert_eq!(flow(&mut s), Err(SessionError::Crashed), "step {k}");
        assert_eq!(
            s.connect().unwrap_err(),
            SessionError::Crashed,
            "a dead client stays dead"
        );
        s.restart();
        let expect = if k < send_index {
            &before_state
        } else {
            &after_state
        };
        assert_eq!(s.device().state(), expect, "crash after step {k}");
        let mut model = SimDevice::new(expect.clone(), q.clone());
        assert_eq!(
            fresh_read(&mut s),
            lists_of(&model.get_icon_state()),
            "crash after step {k}: the whole read"
        );
        assert_eq!(
            s.sends(),
            usize::from(k >= send_index),
            "crash after step {k}"
        );
    }
}
