//! Review round 5, findings 2 and 3, with only the API that predates the fix: two XML inputs that
//! differ in string content or date value read as one value. A reply reads only binary now.

use bytes::Bytes;
use tidy_core::RawReply;

fn xml_doc(body: &str) -> Bytes {
    Bytes::from(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">{body}</plist>"
    ))
}

#[test]
fn a_cdata_section_never_reads_as_other_text() {
    let plain = RawReply::parse(xml_doc("<string>AB</string>"));
    let cdata = RawReply::parse(xml_doc("<string>A<![CDATA[C]]>B</string>"));
    assert!(plain.is_err(), "XML is not a reply");
    assert!(cdata.is_err(), "XML is not a reply");
}

#[test]
fn a_leap_second_never_reads_as_another_date() {
    let before = RawReply::parse(xml_doc("<date>2016-12-31T23:59:59.999999999Z</date>"));
    let leap = RawReply::parse(xml_doc("<date>2016-12-31T23:59:60Z</date>"));
    assert!(before.is_err(), "XML is not a reply");
    assert!(leap.is_err(), "XML is not a reply");
}
