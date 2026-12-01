//! The pair record from usbmuxd, parsed by tidy.
//!
//! `idevice`'s own parser (`PairingFile::from_bytes`) logs the parser error through `tracing` when
//! a record does not parse, and that error text can quote the record: certificate and key bytes,
//! the host id, the UDID (G17). tidy reads the record itself and fills `idevice`'s public
//! `PairingFile` fields, so nothing on this path logs. Every failure is
//! [`DeviceError::PairingLost`], with no text from the record.
//!
//! The result matches `PairingFile::from_bytes` field for field (the `idevice_parses_the_same`
//! test): a certificate in PEM, headerless base64 or DER becomes DER, and the keys stay as given.

use std::io::Cursor;

use idevice::pairing_file::PairingFile;
use plist::{Dictionary, Value};
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use tidy_core::DeviceError;

/// The pair record in `bytes`, a binary or XML plist.
pub(crate) fn pairing_file(bytes: &[u8]) -> Result<PairingFile, DeviceError> {
    let value = Value::from_reader(Cursor::new(bytes)).map_err(|_| DeviceError::PairingLost)?;
    let d = value.as_dictionary().ok_or(DeviceError::PairingLost)?;
    Ok(PairingFile {
        device_certificate: certificate(data(d, "DeviceCertificate")?)?,
        host_private_key: data(d, "HostPrivateKey")?.to_vec(),
        host_certificate: certificate(data(d, "HostCertificate")?)?,
        root_private_key: data(d, "RootPrivateKey")?.to_vec(),
        root_certificate: certificate(data(d, "RootCertificate")?)?,
        system_buid: text(d, "SystemBUID")?,
        host_id: text(d, "HostID")?,
        escrow_bag: optional(d, "EscrowBag", data)?.map(<[u8]>::to_vec),
        wifi_mac_address: text(d, "WiFiMACAddress")?,
        udid: optional(d, "UDID", text)?,
    })
}

fn data<'a>(d: &'a Dictionary, key: &str) -> Result<&'a [u8], DeviceError> {
    match d.get(key) {
        Some(Value::Data(v)) => Ok(v),
        _ => Err(DeviceError::PairingLost),
    }
}

fn text(d: &Dictionary, key: &str) -> Result<String, DeviceError> {
    match d.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(DeviceError::PairingLost),
    }
}

/// `None` when `key` is absent. A value of the wrong type is an error, as in `idevice`.
fn optional<'a, T>(
    d: &'a Dictionary,
    key: &str,
    get: impl FnOnce(&'a Dictionary, &str) -> Result<T, DeviceError>,
) -> Result<Option<T>, DeviceError> {
    if d.contains_key(key) {
        get(d, key).map(Some)
    } else {
        Ok(None)
    }
}

/// A certificate as DER. The record holds PEM; headerless base64 and DER are read as `idevice`
/// reads them.
fn certificate(raw: &[u8]) -> Result<CertificateDer<'static>, DeviceError> {
    let pem = match std::str::from_utf8(raw) {
        Ok(s) if s.contains("-----BEGIN") && s.contains("-----END") => raw.to_vec(),
        Ok(s) if s.chars().all(|c| is_base64(c) || c.is_whitespace()) => {
            let body: String = s.chars().filter(|c| !c.is_whitespace()).collect();
            format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n").into_bytes()
        }
        _ => return Ok(CertificateDer::from(raw.to_vec())),
    };
    CertificateDer::from_pem_slice(&pem).map_err(|_| DeviceError::PairingLost)
}

fn is_base64(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    use super::*;

    /// DER of no real certificate: the parse checks the encoding, not the content.
    const DER: [u8; 6] = [0x30, 0x04, 0x02, 0x02, 0x7a, 0x6b];
    const UDID: &str = "0000000c-0ffeec0ffeec0ffe";

    fn record(cert: &[u8]) -> Dictionary {
        let mut d = Dictionary::new();
        for k in ["DeviceCertificate", "HostCertificate", "RootCertificate"] {
            d.insert(k.to_owned(), Value::Data(cert.to_vec()));
        }
        for k in ["HostPrivateKey", "RootPrivateKey"] {
            d.insert(k.to_owned(), Value::Data(b"synthetic key".to_vec()));
        }
        d.insert("SystemBUID".to_owned(), "0000000b-buid".into());
        d.insert("HostID".to_owned(), "0000000d-host".into());
        d.insert("WiFiMACAddress".to_owned(), "00:00:00:00:00:00".into());
        d.insert("EscrowBag".to_owned(), Value::Data(vec![1, 2, 3]));
        d.insert("UDID".to_owned(), UDID.into());
        d
    }

    fn xml(d: Dictionary) -> Vec<u8> {
        let mut out = Vec::new();
        Value::Dictionary(d).to_writer_xml(&mut out).unwrap();
        out
    }

    /// [`DER`] in each form a record may hold: PEM, headerless base64, DER.
    fn forms() -> [Vec<u8>; 3] {
        let b64 = "MAQCAnpr";
        [
            format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----\n").into_bytes(),
            format!("{b64}\n").into_bytes(),
            DER.to_vec(),
        ]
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

    #[test]
    fn idevice_parses_the_same() {
        for cert in forms() {
            let bytes = xml(record(&cert));
            let ours = pairing_file(&bytes).unwrap();
            assert_eq!(ours.device_certificate.as_ref(), DER);
            same(&ours, &PairingFile::from_bytes(&bytes).unwrap());
        }
        let mut bare = record(&forms()[0]);
        bare.remove("EscrowBag");
        bare.remove("UDID");
        let bytes = xml(bare);
        let ours = pairing_file(&bytes).unwrap();
        assert_eq!((&ours.escrow_bag, &ours.udid), (&None, &None));
        same(&ours, &PairingFile::from_bytes(&bytes).unwrap());
    }

    #[test]
    fn a_bad_record_is_pairing_lost() {
        let mut no_host = record(&DER);
        no_host.remove("HostID");
        let mut bad_pem = record(b"-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n");
        bad_pem.insert("UDID".to_owned(), UDID.into());
        let mut wrong_type = record(&DER);
        wrong_type.insert("UDID".to_owned(), Value::Integer(7.into()));
        for bytes in [
            b"not a plist".to_vec(),
            xml(no_host),
            xml(bad_pem),
            xml(wrong_type),
        ] {
            assert_eq!(pairing_file(&bytes).unwrap_err(), DeviceError::PairingLost);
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
        let bad = [
            b"<plist><dict><key>0000000c-0ffeec0ffeec0ffe</key></plist>".to_vec(),
            xml(record(
                b"-----BEGIN CERTIFICATE-----\n0ffeec0ffeec!\n-----END CERTIFICATE-----\n",
            )),
        ];
        let events = Arc::new(AtomicUsize::new(0));
        tracing::subscriber::with_default(Counting(events.clone()), || {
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
