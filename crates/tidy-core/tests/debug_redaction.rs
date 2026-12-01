//! G17: the derived `Debug` of a model type never shows an id, a name or a key of the phone.
//! The strings below are synthetic and look private on purpose.

mod common;

use common::*;
use tidy_core::{DecodeNote, FolderName, RawDict};

const APP: &str = "zz.private.bundle.id";
const CHILD: &str = "zz.private.child.id";
const FOLDER: &str = "Private Folder Name";
const ITEM_KEY: &str = "x-private-item-key";
const ITEM_VAL: &str = "private-item-value";
const TOP_KEY: &str = "x-private-top-key";
const SECRET_NEEDLES: [&str; 6] = [APP, CHILD, FOLDER, ITEM_KEY, ITEM_VAL, TOP_KEY];

fn body() -> String {
    format!(
        "<dict>\
           <key>buttonBar</key><array/>\
           <key>iconLists</key><array><array>\
             <dict><key>displayIdentifier</key><string>{APP}</string>\
                   <key>{ITEM_KEY}</key><string>{ITEM_VAL}</string></dict>\
             <dict><key>listType</key><string>folder</string>\
                   <key>displayName</key><string>{FOLDER}</string>\
                   <key>{ITEM_KEY}</key><string>{ITEM_VAL}</string>\
                   <key>iconLists</key><array><array>\
                     <dict><key>displayIdentifier</key><string>{CHILD}</string></dict>\
                   </array></array></dict>\
           </array></array>\
           <key>{TOP_KEY}</key><true/>\
         </dict>"
    )
}

fn assert_hidden(what: &str, shown: &str) {
    for n in SECRET_NEEDLES {
        assert!(!shown.contains(n), "{what} shows {n:?}");
    }
}

#[test]
fn debug_of_a_layout_and_its_parts_hides_ids_names_and_keys() {
    let (layout, notes) = read_layout(&xml_reply(&body())).expect("decodes");

    assert_hidden("Layout", &format!("{layout:?}"));
    assert_hidden("Layout {:#?}", &format!("{layout:#?}"));
    for page in layout.pages() {
        assert_hidden("Page", &format!("{page:?}"));
    }
    let folders = folders(&layout);
    assert_eq!(folders.len(), 1);
    let f = folders[0];
    assert_hidden("Folder", &format!("{f:?}"));
    assert_hidden("FolderName", &format!("{:?}", f.name()));
    for icon in f.icons() {
        assert_hidden("Icon", &format!("{icon:?}"));
        assert_hidden("Icon raw", &format!("{:?}", icon.raw()));
    }
    assert_hidden("DecodeNote", &format!("{notes:?}"));
}

#[test]
fn the_redaction_does_not_hide_what_the_checks_need() {
    // The accessors still give the text. Only Debug is redacted.
    let (layout, notes) = read_layout(&xml_reply(&body())).expect("decodes");
    let f = folders(&layout)[0];
    assert!(matches!(f.name(), FolderName::Custom(n) if n.as_str() == FOLDER));
    assert_eq!(f.icons().next().unwrap().id(), &display(CHILD));
    let key = notes.iter().find_map(|n| match n {
        DecodeNote::UnknownTopLevelKey(k) => Some(k.as_str()),
        _ => None,
    });
    assert_eq!(key, Some(TOP_KEY));
    assert!(f.rest().keys().all(|k| k != "iconLists"));
}

#[test]
fn debug_of_a_raw_dict_shows_every_key_by_its_length() {
    let (layout, _) = read_layout(&xml_reply(&body())).expect("decodes");
    let icon = layout.pages()[0].tiles().iter().find_map(|t| match t {
        tidy_core::Tile::Icon(i) => Some(i),
        _ => None,
    });
    let raw: &RawDict = icon.expect("an icon").raw();
    let shown = format!("{raw:?}");
    // A schema key name is no exception: a generic dictionary knows no schema.
    assert!(!shown.contains("displayIdentifier"), "{shown}");
    assert!(
        shown.contains(&format!("<key {} bytes>", "displayIdentifier".len())),
        "{shown}"
    );
    assert!(
        shown.contains(&format!("String(<{} bytes>)", APP.len())),
        "{shown}"
    );
    assert!(
        shown.contains(&format!("<key {} bytes>", ITEM_KEY.len())),
        "{shown}"
    );
}
