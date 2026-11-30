//! Fail-closed check of the Installation Proxy `Lookup` reply (G7).
//!
//! An inventory feeds the `ignored` list of a write. A missing app lands on a page (P1 to P3), so an
//! empty, partial or failed inventory is an error. There is no cache and no fallback.

use plist::Value;
use tidy_core::{DeviceError, InventoryFault, RawInventory, RawReply, error_envelope};

use crate::scrub::scrub;

/// Accepts a reply that is a complete lookup with at least one User or System app.
pub(crate) fn check(reply: RawReply) -> Result<RawInventory, DeviceError> {
    if let Some(msg) = error_envelope(&reply) {
        return Err(DeviceError::DeviceSaid(scrub(&msg).into()));
    }
    let Value::Dictionary(root) = reply.value() else {
        return Err(DeviceError::Protocol(
            "inventory reply is not a dictionary".into(),
        ));
    };
    if let Some(status) = root.get("Status") {
        match status.as_string() {
            Some("Complete") => {}
            Some(other) => return Err(partial(&format!("status {other}"))),
            None => return Err(partial("status is not a string")),
        }
    }
    let Some(Value::Dictionary(apps)) = root.get("LookupResult") else {
        return Err(DeviceError::Protocol(
            "inventory reply has no LookupResult".into(),
        ));
    };
    let mut usable = 0usize;
    for (key, entry) in apps {
        let Value::Dictionary(entry) = entry else {
            return Err(partial("an entry is not a dictionary"));
        };
        match entry.get("CFBundleIdentifier").and_then(Value::as_string) {
            Some(id) if id == key => {}
            _ => return Err(partial("an entry has no matching CFBundleIdentifier")),
        }
        if matches!(
            entry.get("ApplicationType").and_then(Value::as_string),
            Some("User" | "System")
        ) {
            usable += 1;
        }
    }
    if usable == 0 {
        return Err(DeviceError::Inventory(InventoryFault::Empty));
    }
    Ok(RawInventory::new(reply))
}

fn partial(why: &str) -> DeviceError {
    DeviceError::Inventory(InventoryFault::Partial(scrub(why).into()))
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;

    fn reply(xml_body: &str) -> RawReply {
        let doc = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{xml_body}</plist>"
        );
        RawReply::parse(Bytes::from(doc)).unwrap()
    }

    fn app(id: &str, kind: &str) -> String {
        format!(
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>ApplicationType</key><string>{kind}</string></dict>"
        )
    }

    fn lookup(status: &str, apps: &str) -> RawReply {
        let status = if status.is_empty() {
            String::new()
        } else {
            format!("<key>Status</key><string>{status}</string>")
        };
        reply(&format!(
            "<dict>{status}<key>LookupResult</key><dict>{apps}</dict></dict>"
        ))
    }

    #[test]
    fn complete_reply_with_apps_passes() {
        let r = lookup(
            "Complete",
            &(app("fake.one", "User") + &app("fake.two", "System")),
        );
        assert!(check(r).is_ok());
    }

    #[test]
    fn missing_status_passes_when_the_result_is_good() {
        assert!(check(lookup("", &app("fake.one", "User"))).is_ok());
    }

    #[test]
    fn empty_result_is_empty() {
        assert_eq!(
            check(lookup("Complete", "")),
            Err(DeviceError::Inventory(InventoryFault::Empty))
        );
    }

    #[test]
    fn only_internal_apps_is_empty() {
        assert_eq!(
            check(lookup("Complete", &app("fake.one", "Internal"))),
            Err(DeviceError::Inventory(InventoryFault::Empty))
        );
    }

    #[test]
    fn status_other_than_complete_is_partial() {
        assert!(matches!(
            check(lookup("BrowsingApplications", &app("fake.one", "User"))),
            Err(DeviceError::Inventory(InventoryFault::Partial(_)))
        ));
    }

    #[test]
    fn entry_without_matching_id_is_partial() {
        let broken =
            "<key>fake.one</key><dict><key>ApplicationType</key><string>User</string></dict>";
        assert!(matches!(
            check(lookup("Complete", broken)),
            Err(DeviceError::Inventory(InventoryFault::Partial(_)))
        ));
        let mismatch = "<key>fake.one</key><dict><key>CFBundleIdentifier</key><string>fake.two</string></dict>";
        assert!(matches!(
            check(lookup("Complete", mismatch)),
            Err(DeviceError::Inventory(InventoryFault::Partial(_)))
        ));
        assert!(matches!(
            check(lookup("Complete", "<key>fake.one</key><string>x</string>")),
            Err(DeviceError::Inventory(InventoryFault::Partial(_)))
        ));
    }

    #[test]
    fn error_reply_is_device_said_with_scrubbed_text() {
        let r = reply(
            "<dict><key>Error</key><string>ApplicationLookupFailed com.example.notes</string></dict>",
        );
        let Err(DeviceError::DeviceSaid(msg)) = check(r) else {
            panic!("expected DeviceSaid");
        };
        assert_eq!(&*msg, "ApplicationLookupFailed <bundle-id>");
    }

    #[test]
    fn wrong_shapes_are_protocol_errors() {
        assert!(matches!(
            check(reply("<array/>")),
            Err(DeviceError::Protocol(_))
        ));
        assert!(matches!(
            check(reply(
                "<dict><key>Status</key><string>Complete</string></dict>"
            )),
            Err(DeviceError::Protocol(_))
        ));
    }
}
