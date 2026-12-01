//! `Session` over scripted wires: what it sends, and how it reads good and bad replies.

mod common;

use std::time::Duration;

use common::{Script, Scripted, binary, dict, framed, info, request_of, tiny_png, xml};
use plist::Value;
use tidy_core::{BundleId, Device, DeviceError, InventoryFault, Op};
use tidy_device::{Limits, Service, Session};

fn session(c: Scripted) -> Session<Scripted> {
    Session::new(c, info())
}

fn apps(entries: &[(&str, &str)]) -> Value {
    let mut result = plist::Dictionary::new();
    for (id, kind) in entries {
        result.insert(
            (*id).to_owned(),
            dict(vec![
                ("CFBundleIdentifier", (*id).into()),
                ("ApplicationType", (*kind).into()),
            ]),
        );
    }
    dict(vec![
        ("Status", "Complete".into()),
        ("LookupResult", Value::Dictionary(result)),
    ])
}

#[tokio::test]
async fn icon_state_request_has_the_exact_shape() {
    let c = Scripted::serving(&binary(&Value::Array(vec![])));
    let s = session(c.clone());
    s.read_icon_state().await.unwrap();
    let sent = c.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    // One frame: the header covers the whole XML plist.
    let req = request_of(&sent[0]);
    let d = req.as_dictionary().unwrap();
    assert_eq!(d.len(), 2);
    assert_eq!(d["command"].as_string(), Some("getIconState"));
    assert_eq!(d["formatVersion"].as_string(), Some("2"));
    assert!(sent[0][4..].starts_with(b"<?xml"));
    assert_eq!(*c.services.lock().unwrap(), vec![Service::SpringBoard]);
}

#[tokio::test]
async fn icon_state_reply_is_kept_byte_for_byte() {
    // Fractional date: a typed read would have truncated it.
    let at = std::time::UNIX_EPOCH + Duration::new(1_796_040_672, 500_000_000);
    let reply = binary(&Value::Array(vec![Value::Date(at.into())]));
    let s = session(Scripted::serving(&reply));
    let got = s.read_icon_state().await.unwrap();
    assert_eq!(got.bytes().as_ref(), reply.as_slice());
}

#[tokio::test]
async fn an_xml_springboard_reply_is_refused() {
    // A phone sends SpringBoard replies as binary plists. The XML reader reads distinct values as
    // one value (CDATA, leap seconds), so XML is never a reply.
    let reply = xml(&Value::Array(vec![]));
    let s = session(Scripted::serving(&reply));
    assert_eq!(
        s.read_icon_state().await.unwrap_err(),
        DeviceError::Protocol("reply is not a binary plist")
    );
    let s = session(Scripted::serving(&xml(&dict(vec![]))));
    assert!(matches!(
        s.read_metrics().await,
        Err(DeviceError::Protocol(_))
    ));
}

#[tokio::test]
async fn error_envelope_is_device_said_not_a_value() {
    let reply = binary(&dict(vec![(
        "error",
        "InvalidService com.example.app".into(),
    )]));
    let s = session(Scripted::serving(&reply));
    let err = s.read_icon_state().await.unwrap_err();
    let DeviceError::DeviceSaid(detail) = &err else {
        panic!("expected DeviceSaid, got {err:?}");
    };
    assert_eq!(detail.reveal(), "InvalidService <bundle-id>");
    let reply = binary(&dict(vec![("Error", Value::Integer(5.into()))]));
    let s = session(Scripted::serving(&reply));
    assert!(matches!(
        s.read_metrics().await,
        Err(DeviceError::DeviceSaid(_))
    ));
}

#[tokio::test]
async fn oversized_frame_is_refused_before_any_body_read() {
    let mut served = u32::MAX.to_be_bytes().to_vec();
    served.extend_from_slice(b"junk");
    let s = session(Scripted::new(vec![Script::Serve(served)]));
    assert_eq!(
        s.read_icon_state().await.unwrap_err(),
        DeviceError::TooLarge(u32::MAX)
    );
}

#[tokio::test]
async fn images_have_their_own_larger_cap() {
    let limits = Limits {
        max_reply: 64,
        max_image: 4096,
        ..Limits::default()
    };
    let png = dict(vec![("pngData", Value::Data(tiny_png()))]);
    let reply = binary(&png);
    assert!(reply.len() > 64, "fixture must be over the reply cap");
    let s = Session::new(Scripted::serving(&reply), info()).with_limits(limits);
    assert!(
        s.icon_png(&BundleId::parse("fake.app").unwrap())
            .await
            .unwrap()
            .is_some()
    );
    let s = Session::new(Scripted::serving(&reply), info()).with_limits(limits);
    assert!(matches!(
        s.read_metrics().await,
        Err(DeviceError::TooLarge(_))
    ));
}

#[tokio::test]
async fn truncated_frame_is_gone() {
    let mut served = framed(&binary(&Value::Array(vec![])));
    served.truncate(served.len() - 3);
    let s = session(Scripted::new(vec![Script::Serve(served)]));
    assert_eq!(s.read_icon_state().await.unwrap_err(), DeviceError::Gone);
}

#[tokio::test]
async fn bad_plist_is_a_protocol_error() {
    let s = session(Scripted::serving(b"this is not a plist"));
    assert!(matches!(
        s.read_icon_state().await,
        Err(DeviceError::Protocol(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_silent_phone_times_out() {
    let s = session(Scripted::new(vec![Script::Hang]));
    assert_eq!(
        s.read_icon_state().await.unwrap_err(),
        DeviceError::Timeout(Op::IconState)
    );
}

#[tokio::test(start_paused = true)]
async fn wallpaper_uses_the_short_timeout() {
    let limits = Limits {
        timeout: Duration::from_secs(60),
        wallpaper_timeout: Duration::from_secs(3),
        ..Limits::default()
    };
    let s = Session::new(Scripted::new(vec![Script::Hang]), info()).with_limits(limits);
    let start = tokio::time::Instant::now();
    assert_eq!(
        s.wallpaper_png().await.unwrap_err(),
        DeviceError::Timeout(Op::Wallpaper)
    );
    assert_eq!(start.elapsed(), Duration::from_secs(3));
}

#[tokio::test]
async fn connect_errors_pass_through() {
    let s = session(Scripted::new(vec![Script::ConnectFails(
        DeviceError::PairingLost,
    )]));
    assert_eq!(
        s.read_icon_state().await.unwrap_err(),
        DeviceError::PairingLost
    );
}

#[tokio::test]
async fn every_call_uses_a_new_connection() {
    let empty = framed(&binary(&Value::Array(vec![])));
    let c = Scripted::new(vec![Script::Serve(empty.clone()), Script::Serve(empty)]);
    let s = session(c.clone());
    s.read_icon_state().await.unwrap();
    s.read_icon_state().await.unwrap();
    assert_eq!(c.services.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn metrics_must_be_a_dictionary() {
    let s = session(Scripted::serving(&binary(&Value::Array(vec![]))));
    assert!(matches!(
        s.read_metrics().await,
        Err(DeviceError::Protocol(_))
    ));
    let m = dict(vec![("homeScreenIconColumns", Value::Integer(4.into()))]);
    let s = session(Scripted::serving(&binary(&m)));
    assert!(s.read_metrics().await.is_ok());
}

/// A metrics reply tidy does not know is an error, never a default grid: a missing key, a count
/// that is a real, an unknown key. The read itself happened (one request each).
#[tokio::test]
async fn read_grid_refuses_a_metrics_reply_it_does_not_know() {
    let full = |extra: Vec<(&'static str, Value)>| {
        let mut pairs: Vec<(&str, Value)> = vec![
            ("homeScreenIconColumns", 4.into()),
            ("homeScreenIconRows", 6.into()),
            ("homeScreenIconDockMaxCount", 4.into()),
            ("homeScreenIconFolderColumns", 3.into()),
            ("homeScreenIconFolderRows", 3.into()),
        ];
        pairs.extend(extra);
        dict(pairs)
    };
    let s = session(Scripted::serving(&binary(&full(vec![]))));
    let g = s.read_grid().await.unwrap();
    assert_eq!(
        (g.cols, g.rows, g.dock_slots, g.folder_page_slots),
        (4, 6, 4, 9)
    );
    assert!(matches!(g.source, tidy_core::GridSource::Metrics(_)));
    for bad in [
        dict(vec![("homeScreenIconColumns", 4.into())]),
        full(vec![("homeScreenIconRows", Value::Real(6.0))]),
        full(vec![("homeScreenIconLayoutV2", 1.into())]),
        full(vec![("homeScreenIconMaxPages", 40.into())]),
    ] {
        let c = Scripted::serving(&binary(&bad));
        let s = session(c.clone());
        assert!(
            matches!(s.read_grid().await, Err(DeviceError::Metrics(_))),
            "{bad:?}"
        );
        assert_eq!(c.sent.lock().unwrap().len(), 1);
    }
}

/// Review round 1 follow-up: `read_grid` keeps the read's own error. A reply that is not a
/// dictionary is a protocol error of the read; a dictionary the parser does not know is
/// `DeviceError::Metrics`, which counts unknown keys and shows none (finding 1).
#[tokio::test]
async fn read_grid_keeps_the_reads_error_and_shows_no_unknown_key() {
    let s = session(Scripted::serving(&binary(&Value::Array(vec![]))));
    assert!(matches!(s.read_grid().await, Err(DeviceError::Protocol(_))));
    let s = session(Scripted::serving(&binary(&dict(vec![
        ("homeScreenIconColumns", 4.into()),
        ("com.example.syntheticprivate", 1.into()),
    ]))));
    let e = s.read_grid().await.unwrap_err();
    assert_eq!(
        e,
        DeviceError::Metrics(tidy_core::MetricsError::UnknownKeys(1))
    );
    for text in [e.to_string(), format!("{e:?}")] {
        assert!(!text.contains("example"), "{text}");
    }
}

#[tokio::test]
async fn icon_png_cases() {
    let id = BundleId::parse("fake.app").unwrap();
    let c = Scripted::serving(&binary(&dict(vec![("pngData", Value::Data(tiny_png()))])));
    let s = session(c.clone());
    assert_eq!(
        s.icon_png(&id).await.unwrap().unwrap().bytes().as_ref(),
        tiny_png().as_slice()
    );
    let req = request_of(&c.sent.lock().unwrap()[0]);
    assert_eq!(
        req.as_dictionary().unwrap()["bundleId"].as_string(),
        Some("fake.app")
    );
    assert_eq!(
        req.as_dictionary().unwrap()["command"].as_string(),
        Some("getIconPNGData")
    );

    // No pngData: the phone has no icon for this id.
    let s = session(Scripted::serving(&binary(&dict(vec![]))));
    assert_eq!(s.icon_png(&id).await.unwrap(), None);
    // Not a PNG.
    let bad = dict(vec![("pngData", Value::Data(b"GIF89a".to_vec()))]);
    let s = session(Scripted::serving(&binary(&bad)));
    assert!(matches!(
        s.icon_png(&id).await,
        Err(DeviceError::Protocol(_))
    ));
}

#[tokio::test]
async fn inventory_request_asks_for_placeholders_on_installation_proxy() {
    let c = Scripted::serving(&binary(&apps(&[("fake.one", "User")])));
    let s = session(c.clone());
    s.read_inventory().await.unwrap();
    let req = request_of(&c.sent.lock().unwrap()[0]);
    let d = req.as_dictionary().unwrap();
    assert_eq!(d["Command"].as_string(), Some("Lookup"));
    let o = d["ClientOptions"].as_dictionary().unwrap();
    assert_eq!(o["ShowPlaceholders"].as_boolean(), Some(true));
    assert_eq!(o["ApplicationType"].as_string(), Some("Any"));
    let attrs: Vec<&str> = o["ReturnAttributes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_string().unwrap())
        .collect();
    for needed in [
        "CFBundleIdentifier",
        "ApplicationType",
        "IsDemotedApp",
        "IsPlaceholder",
        "SBAppTags",
    ] {
        assert!(attrs.contains(&needed), "{needed}");
    }
    assert_eq!(
        *c.services.lock().unwrap(),
        vec![Service::InstallationProxy]
    );
}

#[tokio::test]
async fn inventory_fails_closed() {
    let empty = dict(vec![
        ("Status", "Complete".into()),
        ("LookupResult", dict(vec![])),
    ]);
    let s = session(Scripted::serving(&binary(&empty)));
    assert_eq!(
        s.read_inventory().await.unwrap_err(),
        DeviceError::Inventory(InventoryFault::Empty)
    );

    let partial = dict(vec![
        ("Status", "Complete".into()),
        (
            "LookupResult",
            dict(vec![(
                "fake.one",
                dict(vec![("CFBundleIdentifier", "fake.one".into())]),
            )]),
        ),
    ]);
    let s = session(Scripted::serving(&binary(&partial)));
    assert!(matches!(
        s.read_inventory().await,
        Err(DeviceError::Inventory(InventoryFault::Partial(_)))
    ));

    // A good result, then the phone hangs up before `Complete`: no inventory.
    let mut no_status = apps(&[("fake.one", "User")]);
    no_status.as_dictionary_mut().unwrap().remove("Status");
    let s = session(Scripted::serving(&binary(&no_status)));
    assert!(s.read_inventory().await.is_err());

    let failed = dict(vec![("Error", "LookupFailed".into())]);
    let s = session(Scripted::serving(&binary(&failed)));
    assert!(matches!(
        s.read_inventory().await,
        Err(DeviceError::DeviceSaid(_))
    ));
}

#[tokio::test]
async fn two_lookup_results_in_one_message_are_refused() {
    // The first `LookupResult` is partial, the second whole. A parse that kept either one would hide the
    // other, so the message is not a reply at all.
    let entry = |id: &str| {
        format!(
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>ApplicationType</key><string>User</string></dict>"
        )
    };
    let doc = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
         <key>LookupResult</key><dict>{}</dict>\
         <key>LookupResult</key><dict>{}{}</dict>\
         <key>Status</key><string>Complete</string></dict></plist>",
        entry("fake.one"),
        entry("fake.one"),
        entry("fake.two"),
    );
    let s = session(Scripted::serving(doc.as_bytes()));
    assert!(matches!(
        s.read_inventory().await,
        Err(DeviceError::Protocol(_))
    ));
}

#[tokio::test]
async fn inventory_reads_until_complete() {
    let mut result = apps(&[("fake.one", "User")]);
    result.as_dictionary_mut().unwrap().remove("Status");
    let mut served = framed(&binary(&result));
    served.extend(framed(&binary(&dict(vec![("Status", "Complete".into())]))));
    let s = session(Scripted::new(vec![Script::Serve(served)]));
    let inv = s.read_inventory().await.unwrap();
    assert_eq!(inv.bytes().as_ref(), binary(&result).as_slice());
}

#[tokio::test(start_paused = true)]
async fn a_silent_phone_after_the_result_times_out_on_inventory() {
    let mut result = apps(&[("fake.one", "User")]);
    result.as_dictionary_mut().unwrap().remove("Status");
    let served = framed(&binary(&result));
    let s = session(Scripted::new(vec![Script::ServeThenHang(served)]));
    assert_eq!(
        s.read_inventory().await.unwrap_err(),
        DeviceError::Timeout(Op::Inventory)
    );
}

#[tokio::test]
async fn session_and_errors_print_no_phone_data() {
    let s = session(Scripted::default());
    let reply = xml(&dict(vec![(
        "error",
        "com.example.secret missing on Alice's iPhone 00008110-001A2B3C4D5E6F70".into(),
    )]));
    let err = session(Scripted::serving(&reply))
        .read_icon_state()
        .await
        .unwrap_err();
    for shown in [format!("{s:?}"), err.to_string(), format!("{err:?}")] {
        for leak in [
            "com.example.secret",
            "Alice",
            "001A2B3C4D5E6F70",
            common::FAKE_UDID,
        ] {
            assert!(!shown.contains(leak), "{shown} shows {leak}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_phone_times_out_on_inventory() {
    let s = session(Scripted::new(vec![Script::Hang]));
    assert_eq!(
        s.read_inventory().await.unwrap_err(),
        DeviceError::Timeout(Op::Inventory)
    );
}

#[tokio::test]
async fn identify_reports_the_phone_udid() {
    let s = session(Scripted::default());
    assert_eq!(s.identify().await.unwrap(), info().udid);
}
