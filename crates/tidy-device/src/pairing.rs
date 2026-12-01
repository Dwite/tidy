//! The pair record from usbmuxd, parsed by tidy.
//!
//! `idevice`'s own parser (`PairingFile::from_bytes`) logs the parser error through `tracing` when
//! a record does not parse, and that error text can quote the record: certificate and key bytes,
//! the host id, the UDID (G17). tidy reads the record itself and fills `idevice`'s public
//! `PairingFile` fields, so nothing on this path logs. Every failure is
//! [`DeviceError::PairingLost`], with no text from the record.
//!
//! [`Raw`] copies the private `RawPairingFile` of `idevice` 0.1.68: the same keys and field types,
//! read by the same `plist` deserializer. So the same records parse: a `String` field takes a plist
//! string, UTF-8 data or a date, and a known key twice refuses the record. The conversion is the
//! one of `idevice`'s `TryFrom<RawPairingFile>`: a certificate in PEM, headerless base64 or DER
//! becomes DER, and the keys stay as given. The tests compare both parsers record by record.

use idevice::pairing_file::PairingFile;
use plist::Data;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use serde::Deserialize;
use tidy_core::DeviceError;

/// The record as `plist` reads it. No `Debug`: the fields are the host's keys and the phone's ids.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Raw {
    device_certificate: Data,
    host_private_key: Data,
    host_certificate: Data,
    root_private_key: Data,
    root_certificate: Data,
    #[serde(rename = "SystemBUID")]
    system_buid: String,
    #[serde(rename = "HostID")]
    host_id: String,
    escrow_bag: Option<Data>,
    #[serde(rename = "WiFiMACAddress")]
    wifi_mac_address: String,
    #[serde(rename = "UDID")]
    udid: Option<String>,
}

/// The pair record in `bytes`, a binary or XML plist.
pub(crate) fn pairing_file(bytes: &[u8]) -> Result<PairingFile, DeviceError> {
    // The error is dropped unread: its text can quote the record.
    let raw: Raw = plist::from_bytes(bytes).map_err(|_| DeviceError::PairingLost)?;
    Ok(PairingFile {
        device_certificate: certificate(raw.device_certificate.into())?,
        host_private_key: raw.host_private_key.into(),
        host_certificate: certificate(raw.host_certificate.into())?,
        root_private_key: raw.root_private_key.into(),
        root_certificate: certificate(raw.root_certificate.into())?,
        system_buid: raw.system_buid,
        host_id: raw.host_id,
        escrow_bag: raw.escrow_bag.map(Into::into),
        wifi_mac_address: raw.wifi_mac_address,
        udid: raw.udid,
    })
}

/// A certificate as DER, as `idevice`'s `ensure_pem_headers` and `from_pem_slice` make it: PEM as
/// given; text of base64 characters and whitespace in PEM headers, without `\n`, `\r` and spaces,
/// in lines of 64 bytes; other bytes as DER (`idevice` encodes them to base64 and back).
fn certificate(raw: Vec<u8>) -> Result<CertificateDer<'static>, DeviceError> {
    let pem = match std::str::from_utf8(&raw) {
        Ok(s) if s.contains("-----BEGIN") && s.contains("-----END") => raw,
        Ok(s) if s.chars().all(|c| is_base64(c) || c.is_whitespace()) => {
            let body = s.replace(['\n', '\r', ' '], "");
            let mut pem = b"-----BEGIN CERTIFICATE-----\n".to_vec();
            for (i, line) in body.as_bytes().chunks(64).enumerate() {
                if i > 0 {
                    pem.push(b'\n');
                }
                pem.extend_from_slice(line);
            }
            pem.extend_from_slice(b"\n-----END CERTIFICATE-----");
            pem
        }
        _ => return Ok(CertificateDer::from(raw)),
    };
    CertificateDer::from_pem_slice(&pem).map_err(|_| DeviceError::PairingLost)
}

fn is_base64(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, UNIX_EPOCH};

    use plist::stream::{BinaryWriter, Writer, XmlWriter};
    use plist::{Date, Value};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    use super::*;

    /// DER of no real certificate, one per certificate: the parse checks the encoding, not the
    /// content. Every field of the record has bytes of its own, so a swap of two fails.
    const DEVICE_DER: [u8; 6] = [0x30, 0x04, 0x02, 0x02, 0x0d, 0x01];
    const HOST_DER: [u8; 6] = [0x30, 0x04, 0x02, 0x02, 0x0b, 0x02];
    const ROOT_DER: [u8; 6] = [0x30, 0x04, 0x02, 0x02, 0x0c, 0x03];
    const HOST_KEY: &[u8] = b"synthetic host key";
    const ROOT_KEY: &[u8] = b"synthetic root key";
    const ESCROW: &[u8] = &[1, 2, 3];
    const UDID: &str = "0000000c-0ffeec0ffeec0ffe";

    /// The keys `idevice` reads text from.
    const TEXT_KEYS: [&str; 4] = ["HostID", "SystemBUID", "WiFiMACAddress", "UDID"];

    /// One record: its entries in order. A key may be there twice, which a `Dictionary` cannot
    /// hold.
    type Entries = Vec<(&'static str, Value)>;

    fn base64(bytes: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let n = c
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
            for i in 0..4 {
                out.push(if i <= c.len() {
                    char::from(A[(n >> (18 - 6 * i) & 63) as usize])
                } else {
                    '='
                });
            }
        }
        out
    }

    /// `der` in each form a record may hold: PEM, headerless base64, DER.
    fn forms(der: &[u8]) -> [Vec<u8>; 3] {
        let b64 = base64(der);
        [
            format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----\n").into_bytes(),
            format!("{b64}\n").into_bytes(),
            der.to_vec(),
        ]
    }

    /// A record with each certificate in form `form` of [`forms`].
    fn record(form: usize) -> Entries {
        let cert = |der: &[u8]| Value::Data(forms(der)[form].clone());
        vec![
            ("DeviceCertificate", cert(&DEVICE_DER)),
            ("HostCertificate", cert(&HOST_DER)),
            ("RootCertificate", cert(&ROOT_DER)),
            ("HostPrivateKey", Value::Data(HOST_KEY.to_vec())),
            ("RootPrivateKey", Value::Data(ROOT_KEY.to_vec())),
            ("SystemBUID", "0000000b-buid".into()),
            ("HostID", "0000000d-host".into()),
            ("WiFiMACAddress", "00:00:00:00:00:0a".into()),
            ("EscrowBag", Value::Data(ESCROW.to_vec())),
            ("UDID", UDID.into()),
        ]
    }

    fn with(mut entries: Entries, key: &str, value: Value) -> Entries {
        let at = entries.iter().position(|(k, _)| *k == key);
        entries[at.expect("a key of the record")].1 = value;
        entries
    }

    fn without(mut entries: Entries, key: &str) -> Entries {
        entries.retain(|(k, _)| *k != key);
        entries
    }

    fn write(w: &mut impl Writer, entries: &Entries) {
        w.write_start_dictionary(Some(entries.len() as u64))
            .unwrap();
        for (k, v) in entries {
            w.write_string(Cow::Borrowed(k)).unwrap();
            match v {
                Value::String(s) => w.write_string(Cow::Borrowed(s)),
                Value::Data(d) => w.write_data(Cow::Borrowed(d)),
                Value::Date(d) => w.write_date(*d),
                Value::Integer(i) => w.write_integer(*i),
                _ => unreachable!("the fixture holds no other value"),
            }
            .unwrap();
        }
        w.write_end_collection().unwrap();
    }

    fn xml(entries: &Entries) -> Vec<u8> {
        let mut out = Vec::new();
        write(&mut XmlWriter::new(&mut out), entries);
        out
    }

    fn binary(entries: &Entries) -> Vec<u8> {
        let mut out = Vec::new();
        write(&mut BinaryWriter::new(&mut out), entries);
        out
    }

    /// The record in XML and in binary.
    fn both(entries: &Entries) -> [Vec<u8>; 2] {
        [xml(entries), binary(entries)]
    }

    fn same(a: &PairingFile, b: &PairingFile) {
        assert_eq!(a.device_certificate, b.device_certificate);
        assert_eq!(a.host_certificate, b.host_certificate);
        assert_eq!(a.root_certificate, b.root_certificate);
        assert_eq!(a.host_private_key, b.host_private_key);
        assert_eq!(a.root_private_key, b.root_private_key);
        assert_eq!(a.system_buid, b.system_buid);
        assert_eq!(a.host_id, b.host_id);
        assert_eq!(a.escrow_bag, b.escrow_bag);
        assert_eq!(a.wifi_mac_address, b.wifi_mac_address);
        assert_eq!(a.udid, b.udid);
    }

    /// Held around every call of `idevice`'s parser. A thread with no subscriber that reaches one
    /// of its `warn!` call sites first can store "off" for every thread, while
    /// [`a_bad_record_logs_nothing`] has its subscriber in place.
    static IDEVICE: Mutex<()> = Mutex::new(());

    fn idevice(bytes: &[u8]) -> Result<PairingFile, idevice::IdeviceError> {
        let _held = IDEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        PairingFile::from_bytes(bytes)
    }

    /// Both parsers read `bytes` to the same fields, or both refuse it. tidy's record, if any.
    fn agree(case: &str, bytes: &[u8]) -> Option<PairingFile> {
        match (pairing_file(bytes), idevice(bytes)) {
            (Ok(ours), Ok(theirs)) => {
                same(&ours, &theirs);
                Some(ours)
            }
            (Err(e), Err(_)) => {
                assert_eq!(e, DeviceError::PairingLost, "{case}");
                None
            }
            (ours, theirs) => panic!(
                "{case}: tidy {}, idevice {}",
                if ours.is_ok() {
                    "reads it"
                } else {
                    "refuses it"
                },
                if theirs.is_ok() {
                    "reads it"
                } else {
                    "refuses it"
                },
            ),
        }
    }

    /// A date of whole seconds: every platform's `SystemTime` keeps it.
    fn date() -> (Value, String) {
        let d = Date::from(UNIX_EPOCH + Duration::from_hours(490_896));
        let text = d.to_xml_format();
        (Value::Date(d), text)
    }

    #[test]
    fn every_field_is_its_own() {
        for form in 0..3 {
            for bytes in both(&record(form)) {
                let ours = agree(&format!("form {form}"), &bytes).expect("a good record");
                assert_eq!(ours.device_certificate.as_ref(), DEVICE_DER);
                assert_eq!(ours.host_certificate.as_ref(), HOST_DER);
                assert_eq!(ours.root_certificate.as_ref(), ROOT_DER);
                assert_eq!(ours.host_private_key, HOST_KEY);
                assert_eq!(ours.root_private_key, ROOT_KEY);
                assert_eq!(ours.system_buid, "0000000b-buid");
                assert_eq!(ours.host_id, "0000000d-host");
                assert_eq!(ours.wifi_mac_address, "00:00:00:00:00:0a");
                assert_eq!(ours.escrow_bag.as_deref(), Some(ESCROW));
                assert_eq!(ours.udid.as_deref(), Some(UDID));
            }
        }
    }

    /// Review round 4: `idevice` reads a text field from a string, UTF-8 data or a date. tidy
    /// reads the same, in XML and in binary.
    #[test]
    fn text_fields_take_what_idevice_takes() {
        let (date, date_text) = date();
        let text = "0000000e-text".to_owned();
        for key in TEXT_KEYS {
            for (kind, value, want) in [
                ("string", Value::String(text.clone()), Some(&text)),
                (
                    "UTF-8 data",
                    Value::Data(text.clone().into_bytes()),
                    Some(&text),
                ),
                ("date", date.clone(), Some(&date_text)),
                ("non-UTF-8 data", Value::Data(vec![0xff, 0xfe]), None),
                ("integer", Value::Integer(7.into()), None),
            ] {
                for (format, bytes) in
                    ["XML", "binary"]
                        .iter()
                        .zip(both(&with(record(0), key, value.clone())))
                {
                    let case = format!("{key} as {kind} in {format}");
                    let got = agree(&case, &bytes);
                    let field = got.map(|p| match key {
                        "HostID" => p.host_id,
                        "SystemBUID" => p.system_buid,
                        "WiFiMACAddress" => p.wifi_mac_address,
                        _ => p.udid.expect("UDID is in the record"),
                    });
                    assert_eq!(field.as_ref(), want, "{case}");
                }
            }
        }
    }

    #[test]
    fn optional_fields_may_be_absent() {
        let cases = [
            ("no UDID", without(record(0), "UDID")),
            ("no EscrowBag", without(record(0), "EscrowBag")),
            ("neither", without(without(record(0), "UDID"), "EscrowBag")),
        ];
        for (case, entries) in cases {
            for bytes in both(&entries) {
                let p = agree(case, &bytes).expect("optional fields");
                assert_eq!(p.udid.is_some(), entries.iter().any(|(k, _)| *k == "UDID"));
                assert_eq!(
                    p.escrow_bag.is_some(),
                    entries.iter().any(|(k, _)| *k == "EscrowBag")
                );
            }
        }
        for (key, _) in record(0) {
            if matches!(key, "UDID" | "EscrowBag") {
                continue;
            }
            for bytes in both(&without(record(0), key)) {
                assert!(agree(&format!("no {key}"), &bytes).is_none(), "no {key}");
            }
        }
    }

    /// Review round 4: `idevice` refuses a record with a known key twice, and ignores an unknown
    /// key twice. tidy does the same.
    #[test]
    fn a_known_key_twice_is_refused() {
        for (key, value) in record(0) {
            let mut twice = record(0);
            let other = match value {
                Value::Data(_) => Value::Data(b"0000000f".to_vec()),
                _ => "0000000f".into(),
            };
            twice.push((key, other));
            for bytes in both(&twice) {
                assert!(
                    agree(&format!("{key} twice"), &bytes).is_none(),
                    "{key} twice"
                );
            }
        }
        let mut unknown = record(0);
        unknown.push(("Unknown", "a".into()));
        unknown.push(("Unknown", "b".into()));
        for bytes in both(&unknown) {
            assert!(agree("an unknown key twice", &bytes).is_some());
        }
    }

    #[test]
    fn a_bad_record_is_pairing_lost() {
        let bad_pem = b"-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n".to_vec();
        for bytes in [
            b"not a plist".to_vec(),
            xml(&with(record(0), "HostCertificate", Value::Data(bad_pem))),
            xml(&with(record(0), "RootPrivateKey", Value::Integer(7.into()))),
        ] {
            assert!(agree("a bad record", &bytes).is_none());
        }
    }

    /// Certificate and key text at the edges of `idevice`'s reading: whatever it makes of them,
    /// tidy makes the same.
    #[test]
    fn edge_values_read_the_same() {
        let b64 = base64(&ROOT_DER);
        let long = base64(&[0x30; 99]);
        for (key, value) in [
            ("RootCertificate", format!("{}\t{}", &b64[..4], &b64[4..])),
            (
                "RootCertificate",
                format!(" {}\r\n{} ", &b64[..4], &b64[4..]),
            ),
            ("RootCertificate", long),
            ("RootCertificate", String::new()),
            ("RootCertificate", "-----BEGIN CERTIFICATE-----".to_owned()),
            ("HostPrivateKey", "a key as text".to_owned()),
        ] {
            for bytes in both(&with(
                record(0),
                key,
                Value::Data(value.clone().into_bytes()),
            )) {
                agree(&format!("{key} {value:?} as data"), &bytes);
            }
            for bytes in both(&with(record(0), key, Value::String(value.clone()))) {
                agree(&format!("{key} {value:?} as a string"), &bytes);
            }
        }
    }

    /// Counts every event and span, at every level.
    struct Counting(Arc<AtomicUsize>);

    impl Subscriber for Counting {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            self.0.fetch_add(1, Ordering::SeqCst);
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, _: &Event<'_>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    /// Review round 3: with a subscriber installed, `idevice`'s parser logs the parse error, and
    /// tidy's logs nothing.
    #[test]
    fn a_bad_record_logs_nothing() {
        let mut twice = record(0);
        twice.push(("HostID", UDID.into()));
        let bad = [
            b"<plist><dict><key>0000000c-0ffeec0ffeec0ffe</key></plist>".to_vec(),
            xml(&with(
                record(0),
                "DeviceCertificate",
                Value::Data(
                    b"-----BEGIN CERTIFICATE-----\n0ffeec0ffeec!\n-----END CERTIFICATE-----\n"
                        .to_vec(),
                ),
            )),
            binary(&twice),
        ];
        let events = Arc::new(AtomicUsize::new(0));
        let _held = IDEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tracing::subscriber::with_default(Counting(events.clone()), || {
            // Other tests may have reached `idevice`'s call sites first, with no subscriber.
            tracing::callsite::rebuild_interest_cache();
            for bytes in &bad {
                assert!(pairing_file(bytes).is_err());
            }
            assert_eq!(events.load(Ordering::SeqCst), 0, "tidy's parser logged");
            for bytes in &bad {
                assert!(PairingFile::from_bytes(bytes).is_err());
            }
        });
        assert_eq!(
            events.load(Ordering::SeqCst),
            bad.len(),
            "the subscriber must see idevice's own warnings, or this test proves nothing"
        );
    }
}
