//! `diff` on a container with more entries than a `u8` can count (PR 9 review, round 4). Such a
//! page is view-only, but the app still shows what changed between two reads of it.

mod common;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{Names, RawReply, diff};

use common::read_layout;

fn app(n: usize) -> Value {
    let id = Value::String(format!("com.example.app{n}"));
    let mut d = Dictionary::new();
    d.insert("bundleIdentifier".to_owned(), id.clone());
    d.insert("displayIdentifier".to_owned(), id);
    Value::Dictionary(d)
}

fn page_of(order: &[usize]) -> RawReply {
    let page = Value::Array(order.iter().map(|&n| app(n)).collect());
    let mut bytes = Vec::new();
    Value::Array(vec![Value::Array(vec![]), page])
        .to_writer_binary(&mut bytes)
        .unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

#[test]
fn two_reads_of_a_257_icon_page_have_no_change() {
    let order: Vec<usize> = (0..257).collect();
    let (a, _) = read_layout(&page_of(&order)).unwrap();
    let (b, _) = read_layout(&page_of(&order)).unwrap();
    assert_eq!(a.pages()[0].tiles().len(), 257);
    let cs = diff(&a, &b);
    assert!(
        cs.is_empty(),
        "{}",
        cs.describe(&Names::for_layouts(&a, &b))
    );
}

#[test]
fn a_move_past_slot_256_names_its_slot() {
    let before: Vec<usize> = (0..300).collect();
    let mut after = before.clone();
    let last = after.pop().unwrap();
    after.insert(0, last);
    let (a, _) = read_layout(&page_of(&before)).unwrap();
    let (b, _) = read_layout(&page_of(&after)).unwrap();
    let cs = diff(&a, &b);
    let text = cs.describe(&Names::for_layouts(&a, &b));
    assert_eq!(cs.len(), 1, "{text}");
    assert!(text.contains("slot 300 to slot 1"), "{text}");
}
