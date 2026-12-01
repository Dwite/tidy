//! One test group per item kind from icon-state.md §3, on synthetic fixtures.

mod common;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use plist::Value;
use tidy_core::{
    BundleId, DecodeError, DecodeNote, Detail, DockTile, FolderName, IconKind, ItemId, NoteKey,
    NoteSite, PageLock, PrivateText, ReadOnly, Shape, Tile, WidgetBody, WidgetSize,
};

use common::*;

fn dock_icon(l: &tidy_core::Layout, i: usize) -> &tidy_core::Icon {
    match &l.dock()[i] {
        DockTile::Icon(i) => i,
        DockTile::Folder(_) => panic!("expected a dock icon"),
    }
}

fn bundle(s: &str) -> BundleId {
    BundleId::parse(s).unwrap()
}

#[test]
fn apps_in_dock_and_pages() {
    let (l, notes) = decode_fixture("apps_dock_pages.xml");
    assert_eq!(l.read_only(), None);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(l.dock().len(), 2);
    assert_eq!(l.pages().len(), 2);
    assert_eq!(page(&l, 0).tiles().len(), 3);
    assert!(
        l.pages()
            .iter()
            .all(|p| p.lock().is_none() && p.pins().is_empty())
    );

    let alpha = icon_of(&page(&l, 0).tiles()[0]);
    assert_eq!(
        alpha.kind(),
        &IconKind::App {
            bundle: bundle("com.example.alpha")
        }
    );
    assert_eq!(alpha.id(), &display("com.example.alpha"));
    // Every key of the item survives, including ones decode does not read.
    let keys: Vec<&str> = alpha.raw().keys().collect();
    assert_eq!(
        keys,
        [
            "bundleIdentifier",
            "displayIdentifier",
            "displayName",
            "bundleVersion",
            "iconType",
            "iconModDate"
        ]
    );
    assert!(matches!(get(alpha.raw(), "iconModDate"), Value::Date(_)));
}

#[test]
fn bytes_are_kept_exactly() {
    let bin = bytes::Bytes::from(common::xml_to_binary(&fixture_bytes("apps_dock_pages.xml")));
    let r = tidy_core::RawReply::parse(bin.clone()).unwrap();
    assert_eq!(r.bytes(), &bin);
}

#[test]
fn offloaded_app_is_classified_by_shape() {
    let (l, _) = decode_fixture("offloaded_and_placeholder.xml");
    let kinds: Vec<&IconKind> = page(&l, 0)
        .tiles()
        .iter()
        .map(|t| icon_of(t).kind())
        .collect();
    assert_eq!(
        kinds,
        [
            &IconKind::App {
                bundle: bundle("com.example.normal")
            },
            &IconKind::Offloaded,
            // A downloading placeholder keeps the two-key form, so it is a normal app (spec §3.3).
            &IconKind::App {
                bundle: bundle("com.example.downloading")
            },
        ]
    );
    let off = icon_of(&page(&l, 0).tiles()[1]);
    assert_eq!(off.id(), &display("com.example.offloaded"));
    assert!(off.raw().get("bundleIdentifier").is_none());
}

#[test]
fn web_clip_keeps_icon_data_bytes() {
    let (l, _) = decode_fixture("web_clip.xml");
    let clip = icon_of(&page(&l, 0).tiles()[0]);
    assert_eq!(clip.kind(), &IconKind::WebClip);
    assert_eq!(clip.id(), &display("0A0B0C0D0E0F1011"));
    assert!(
        matches!(get(clip.raw(), "iconData"), Value::Data(d) if d == &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
    );
}

#[test]
fn safari_web_app_and_extra_icon_are_web_apps() {
    let (l, _) = decode_fixture("safari_web_app.xml");
    let t = page(&l, 0).tiles();
    assert_eq!(
        icon_of(&t[0]).kind(),
        &IconKind::WebApp {
            owner: bundle("com.apple.mobilesafari")
        }
    );
    assert_eq!(
        icon_of(&t[1]).kind(),
        &IconKind::WebApp {
            owner: bundle("com.example.alpha")
        }
    );
    // Identity is the display id, so the two never collide on the shared bundle (P7).
    assert_ne!(t[0].id(), t[1].id());
}

#[test]
fn single_widgets() {
    let (l, _) = decode_fixture("widget_single.xml");
    assert_eq!(page(&l, 0).lock(), None);
    let Tile::Widget(a) = &page(&l, 0).tiles()[0] else {
        panic!("widget expected")
    };
    let Tile::Widget(b) = &page(&l, 0).tiles()[1] else {
        panic!("widget expected")
    };
    assert_eq!(a.size(), WidgetSize::Medium);
    assert_eq!(b.size(), WidgetSize::Small);
    // Same extension bundle, different ids (P7).
    assert_eq!(
        a.raw().get_str("bundleIdentifier"),
        b.raw().get_str("bundleIdentifier")
    );
    assert_ne!(a.id(), b.id());
    assert_eq!(a.id(), &display("00000000-0000-0000-0000-00000000bb01"));
    // P12: no uniqueIdentifier in the read, only the selection.
    match a.body() {
        WidgetBody::Single { unique, selected } => {
            assert_eq!(unique.as_ref().map(PrivateText::as_str), None);
            assert_eq!(selected.as_ref().map(PrivateText::as_str), Some("sel-1"));
        }
        WidgetBody::Stack { .. } => panic!("single widget expected"),
    }
    match b.body() {
        WidgetBody::Single { unique, selected } => {
            assert_eq!(unique.as_ref().map(PrivateText::as_str), Some("uniq-2"));
            assert_eq!(selected.as_ref().map(PrivateText::as_str), None);
        }
        WidgetBody::Stack { .. } => panic!("single widget expected"),
    }
    // P38: the empty iconLists on a widget does not make it a folder, and it stays in raw.
    assert!(matches!(get(a.raw(), "iconLists"), Value::Array(v) if v.is_empty()));
}

#[test]
fn widget_stack_keeps_elements_and_selection() {
    let (l, _) = decode_fixture("widget_stack.xml");
    let Tile::Widget(w) = &page(&l, 0).tiles()[0] else {
        panic!("widget expected")
    };
    assert_eq!(w.size(), WidgetSize::Large);
    let WidgetBody::Stack { elements, selected } = w.body() else {
        panic!("stack expected")
    };
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[1].get_str("uniqueIdentifier"), Some("elem-b"));
    // P13: the selection stays a selection. It is not turned into an id.
    assert_eq!(selected.as_ref().map(PrivateText::as_str), Some("elem-b"));
    assert!(w.raw().get("uniqueIdentifier").is_none());
}

#[test]
fn folders_modern_legacy_and_default_name() {
    let (l, notes) = decode_fixture("folders.xml");
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(page(&l, 0).lock(), None);
    let t = page(&l, 0).tiles();

    let work = folder_of(&t[0]);
    assert_eq!(work.name(), &FolderName::Custom(PrivateText::from("Work")));
    assert_eq!(work.pages().len(), 2);
    assert_eq!(work.pages()[0].len(), 2);
    assert_eq!(work.pages()[1].len(), 1);
    // `rest` is the dictionary minus the keys the typed layer owns.
    assert_eq!(work.rest().keys().collect::<Vec<_>>(), ["customKey"]);
    assert_eq!(
        work.key_order(),
        ["displayName", "listType", "customKey", "iconLists"]
    );

    let old = folder_of(&t[1]);
    assert_eq!(
        old.name(),
        &FolderName::Custom(PrivateText::from("Old Style"))
    );
    assert!(
        old.rest().get("iconType").is_none(),
        "iconType is dropped (P5)"
    );
    assert_eq!(old.key_order(), ["iconType", "displayName", "iconLists"]);

    let default = folder_of(&t[2]);
    assert_eq!(
        default.name(),
        &FolderName::Default {
            default_display_name: Some(PrivateText::from("Utilities"))
        }
    );
    // P36: no displayName in the read. `rest` still carries defaultDisplayName for output.
    assert!(default.rest().get("displayName").is_none());
    assert_eq!(
        default.rest().get_str("defaultDisplayName"),
        Some("Utilities")
    );

    // Three distinct session keys.
    let keys: std::collections::HashSet<_> = t.iter().map(|x| folder_of(x).key()).collect();
    assert_eq!(keys.len(), 3);
}

#[test]
fn app_predictions_is_opaque_with_its_own_size() {
    let (l, _) = decode_fixture("opaque_items.xml");
    let Tile::Opaque(o) = &page(&l, 0).tiles()[0] else {
        panic!("opaque expected")
    };
    assert_eq!(o.footprint(), Some(Shape::W4x2));
    assert_eq!(o.id(), &display("00000000-0000-0000-0000-00000000dd01"));
    assert_eq!(
        page(&l, 0).lock(),
        None,
        "a known footprint does not lock the page"
    );
}

#[test]
fn unknown_footprint_locks_that_page_only() {
    let (l, _) = decode_fixture("unknown_footprint.xml");
    assert_eq!(l.read_only(), None);
    assert_eq!(
        page(&l, 0).lock(),
        Some(&PageLock::UnknownFootprint(display(
            "00000000-0000-0000-0000-00000000ee01"
        )))
    );
    assert_eq!(page(&l, 1).lock(), None);
    // The locked page is still shown whole.
    assert_eq!(page(&l, 0).tiles().len(), 2);
    assert!(matches!(&page(&l, 0).tiles()[1], Tile::Opaque(o) if o.footprint().is_none()));
}

#[test]
fn legacy_dictionary_form_is_recognized() {
    let (l, notes) = decode_fixture("legacy_dictionary.xml");
    assert_eq!(l.read_only(), None);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(l.dock().len(), 1);
    assert_eq!(l.pages().len(), 1);
    assert_eq!(page(&l, 0).tiles().len(), 2);
}

#[test]
fn unknown_top_level_key_makes_the_layout_view_only() {
    let (l, notes) = decode_fixture("unknown_top_level_key.xml");
    assert_eq!(l.read_only(), Some(&ReadOnly::UnknownTopLevel));
    assert!(
        notes.contains(&DecodeNote::UnknownTopLevelKey(NoteKey::from(
            "listUniqueIdentifiers"
        )))
    );
    // It is still viewable.
    assert_eq!(l.dock().len(), 1);
    assert_eq!(page(&l, 0).tiles().len(), 1);
}

#[test]
fn error_envelope_is_a_distinct_error() {
    let r = load("error_envelope.xml");
    let e = read_layout(&r).unwrap_err();
    assert_eq!(
        e,
        DecodeError::DeviceSaid(Detail::new("SynthesizedFailure"))
    );
    assert_eq!(
        tidy_core::error_envelope(&r).as_ref().map(Detail::reveal),
        Some("SynthesizedFailure")
    );
}

#[test]
fn dock_over_capacity_is_a_grid_mismatch_not_a_failure() {
    let (l, notes) = decode_fixture("dock_over_capacity.xml");
    assert_eq!(l.read_only(), Some(&ReadOnly::GridMismatch));
    assert_eq!(l.dock().len(), 5);
    assert!(notes.contains(&DecodeNote::DockOverCapacity { found: 5, slots: 4 }));
}

#[test]
fn dock_widget_is_kept_as_unknown_icon_and_makes_layout_view_only() {
    let (l, notes) = decode_fixture("dock_with_widget.xml");
    assert_eq!(l.read_only(), Some(&ReadOnly::DockDoesNotFitModel));
    assert!(notes.contains(&DecodeNote::UnsupportedDockItem));
    assert_eq!(dock_icon(&l, 1).kind(), &IconKind::Unknown);
    assert_eq!(dock_icon(&l, 1).raw().get_str("gridSize"), Some("small"));
}

#[test]
fn folder_with_folder_widget_and_empty_page_locks_its_page() {
    let (l, notes) = decode_fixture("folder_model_breaks.xml");
    assert_eq!(page(&l, 0).lock(), Some(&PageLock::DoesNotFitModel));
    assert_eq!(page(&l, 1).lock(), None);
    assert_eq!(l.read_only(), None);
    let f = folder_of(&page(&l, 0).tiles()[0]);
    assert_eq!(f.pages().len(), 1, "the empty folder page is dropped");
    let kinds: Vec<&IconKind> = f.icons().map(tidy_core::Icon::kind).collect();
    assert_eq!(kinds.len(), 3);
    assert!(matches!(kinds[0], IconKind::App { .. }));
    assert_eq!(kinds[1], &IconKind::Unknown);
    assert_eq!(kinds[2], &IconKind::Unknown);
    // The nested folder dictionary is kept whole in raw.
    assert_eq!(
        f.icons().nth(1).unwrap().raw().get_str("displayName"),
        Some("Nested")
    );
    let site = NoteSite::Page(0);
    assert!(notes.contains(&DecodeNote::UnsupportedFolderChild(site)));
    assert!(notes.contains(&DecodeNote::EmptyFolderPageDropped(site)));
}

#[test]
fn duplicate_and_missing_ids_become_distinct_anon_ids() {
    let (l, notes) = decode_fixture("duplicate_ids.xml");
    let t = page(&l, 0).tiles();
    assert_eq!(t.len(), 5);
    let ids = all_ids(&l);
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "ids are unique: {ids:?}");
    assert!(matches!(t[0].id(), ItemId::Anon(_)));
    assert!(matches!(t[1].id(), ItemId::Anon(_)));
    assert_eq!(t[4].id(), display("com.example.solo"));
    assert_eq!(
        notes
            .iter()
            .filter(|n| matches!(n, DecodeNote::DuplicateId(_)))
            .count(),
        1
    );
    // Identical no-id items differ only by occurrence index.
    let (ItemId::Anon(a), ItemId::Anon(b)) = (t[2].id(), t[3].id()) else {
        panic!("anon expected")
    };
    assert_eq!((a.occurrence(), b.occurrence()), (0, 1));
    assert_eq!(a.as_bytes()[..12], b.as_bytes()[..12]);

    // Same reply, same ids.
    let (again, _) = decode_fixture("duplicate_ids.xml");
    assert_eq!(all_ids(&again), ids);
}

#[test]
fn page_that_needs_more_cells_than_the_grid_is_locked() {
    let (l, notes) = decode_fixture("page_overflow.xml");
    assert_eq!(page(&l, 0).lock(), Some(&PageLock::DoesNotFitModel));
    assert!(notes.contains(&DecodeNote::PageOverCapacity { page: 0 }));
    assert_eq!(l.read_only(), None);
}

#[test]
fn page_that_fits_by_cell_count_but_not_in_2d_is_locked() {
    let (l, notes) = decode_fixture("page_2d_unfit.xml");
    assert_eq!(l.pages().len(), 2);
    assert_eq!(page(&l, 0).lock(), Some(&PageLock::DoesNotFitModel));
    assert!(notes.contains(&DecodeNote::PageOverCapacity { page: 0 }));
    let cells: u8 = page(&l, 0).tiles().iter().filter_map(Tile::cells).sum();
    assert!(cells <= 24, "the linear count passes: {cells}");
    assert_eq!(
        page(&l, 1).lock(),
        None,
        "the page without the small widget fits"
    );
    assert_eq!(l.read_only(), None);
}

#[test]
fn non_dictionary_items_lock_the_page_and_the_dock() {
    let (l, notes) = decode_fixture("non_dictionary_items.xml");
    assert_eq!(l.read_only(), Some(&ReadOnly::DockDoesNotFitModel));
    assert_eq!(l.dock().len(), 1);
    assert_eq!(l.pages().len(), 1, "the truly empty page is dropped");
    assert_eq!(page(&l, 0).lock(), Some(&PageLock::DoesNotFitModel));
    assert_eq!(page(&l, 0).tiles().len(), 1);
    assert!(notes.contains(&DecodeNote::NonDictionaryItem(NoteSite::Dock)));
    assert!(notes.contains(&DecodeNote::NonDictionaryItem(NoteSite::Page(0))));
    assert!(notes.contains(&DecodeNote::EmptyPageDropped { page: 1 }));
}

#[test]
fn fractional_dates_are_not_truncated_in_xml_or_binary() {
    let xml = load("fractional_dates.xml");
    let (from_xml, _) = read_layout(&xml).unwrap();
    let alpha = icon_of(&page(&from_xml, 0).tiles()[0]);
    let Value::Date(d) = get(alpha.raw(), "iconModDate") else {
        panic!("date expected")
    };
    let t: SystemTime = (*d).into();
    assert_eq!(
        t.duration_since(UNIX_EPOCH).unwrap().subsec_nanos(),
        250_000_000
    );

    // Same value as a binary plist (what a phone may send), built from the XML parse.
    let mut bin = Vec::new();
    xml.value().to_writer_binary(&mut bin).unwrap();
    assert!(bin.starts_with(b"bplist00"));
    let bin_reply = tidy_core::RawReply::parse(bytes::Bytes::from(bin)).unwrap();
    let (from_bin, _) = read_layout(&bin_reply).unwrap();
    for i in 0..2 {
        let (a, b) = (
            icon_of(&page(&from_xml, 0).tiles()[i]),
            icon_of(&page(&from_bin, 0).tiles()[i]),
        );
        assert_eq!(a.raw(), b.raw(), "item {i} differs between XML and binary");
    }
    let beta = icon_of(&page(&from_bin, 0).tiles()[1]);
    let Value::Date(d) = get(beta.raw(), "iconModDate") else {
        panic!("date expected")
    };
    let t: SystemTime = (*d).into();
    assert_eq!(
        t.duration_since(UNIX_EPOCH).unwrap().subsec_nanos(),
        500_000_000
    );
    assert!(t > UNIX_EPOCH + Duration::from_secs(1_700_000_000));
}

/// A token shaped like a real device id: 40 hex, or 8 hex, a dash, 16 hex (O§13: fixtures may only
/// use the fake `0000000x-...` pattern).
fn real_udid_shape(token: &str) -> bool {
    let hex = |s: &str| s.chars().all(|c| c.is_ascii_hexdigit());
    let eight_dash_sixteen = matches!(token.split_once('-'), Some((a, b)) if a.len() == 8 && b.len() == 16 && hex(a) && hex(b));
    (eight_dash_sixteen || (token.len() == 40 && hex(token))) && !token.starts_with("0000000")
}

#[test]
fn udid_check_catches_real_shapes_and_passes_fake_ones() {
    assert!(real_udid_shape("1234abcd-0123456789abcdef"));
    assert!(real_udid_shape(&"ab12".repeat(10)));
    assert!(!real_udid_shape("00000001-0123456789abcdef"));
    assert!(!real_udid_shape("00000000-0000-0000-0000-00000000aa01"));
}

#[test]
fn every_fixture_is_marked_synthetic_and_cites_the_spec() {
    let mut seen = 0;
    for entry in std::fs::read_dir(fixture_dir()).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            text.contains("<!-- synthetic: true"),
            "{name} lacks the synthetic marker"
        );
        assert!(
            text.contains("<!-- spec: icon-state.md "),
            "{name} lacks a spec citation"
        );
        for token in text.split(|c: char| !(c.is_ascii_hexdigit() || c == '-')) {
            assert!(
                !real_udid_shape(token),
                "{name} has a UDID-like token {token}"
            );
        }
        seen += 1;
    }
    assert!(seen >= 19, "expected the full fixture set, saw {seen}");
}

#[test]
fn tile_cells_follow_the_footprint_table() {
    let (l, _) = decode_fixture("widget_single.xml");
    let cells: Vec<Option<u8>> = page(&l, 0).tiles().iter().map(Tile::cells).collect();
    assert_eq!(cells, [Some(8), Some(4)]);
}
