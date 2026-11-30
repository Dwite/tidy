//! Fail-closed reading of the Installation Proxy `Lookup` reply (G7).
//!
//! An inventory feeds the `ignored` list of a write. A missing app lands on a page (P1 to P3), so an
//! empty, partial or failed inventory is an error. There is no cache and no fallback.
//!
//! The reply can come as several messages. Like libimobiledevice's `instproxy_lookup`, tidy reads messages
//! until one has `Status` `Complete`. Unlike it, tidy fails closed: the reply is whole only when exactly one
//! message held a `LookupResult` and a `Complete` status arrived. Every entry must have a valid bundle id as
//! its key, a `CFBundleIdentifier` equal to that key, and a known `ApplicationType`. A repeated dictionary
//! key (two `LookupResult`s in one message, say) fails the core parse before this code sees the message.

use plist::Value;
use tidy_core::{BundleId, DeviceError, InventoryFault, RawInventory, RawReply};

use crate::session::Replies;

/// Application types Installation Proxy reports. Anything else is not understood, so it blocks a write.
const KNOWN_TYPES: [&str; 4] = ["User", "System", "Internal", "Hidden"];

/// The most messages one `Lookup` may get: the result, progress messages and `Complete`.
const MAX_MESSAGES: usize = 16;

/// Collects the messages of one `Lookup` reply. The caller has turned error envelopes into
/// `DeviceSaid` before it pushes a message (G4).
#[derive(Default)]
pub(crate) struct Lookup {
    result: Option<RawReply>,
}

impl Replies for Lookup {
    type Out = RawInventory;

    fn push(&mut self, reply: RawReply) -> Result<Option<RawInventory>, DeviceError> {
        let Value::Dictionary(root) = reply.value() else {
            return Err(DeviceError::Protocol("inventory reply is not a dictionary"));
        };
        let status = match root.get("Status") {
            None => None,
            Some(Value::String(s)) => Some(s.as_str() == "Complete"),
            Some(_) => return Err(partial("status is not a string")),
        };
        match root.get("LookupResult") {
            Some(_) if self.result.is_some() => return Err(partial("two lookup results")),
            Some(apps) => {
                check_apps(apps)?;
                self.result = Some(reply.clone());
            }
            None if status.is_none() => {
                return Err(partial("a message has no Status and no LookupResult"));
            }
            None => {}
        }
        if status != Some(true) {
            return Ok(None);
        }
        match self.result.take() {
            Some(result) => RawInventory::new(result, &reply)
                .map(Some)
                .map_err(DeviceError::Inventory),
            None => Err(DeviceError::Protocol("inventory reply has no LookupResult")),
        }
    }

    fn max_messages(&self) -> usize {
        MAX_MESSAGES
    }
}

/// Every entry is a dictionary with a matching id and a known type, and at least one is a User or System
/// app.
fn check_apps(apps: &Value) -> Result<(), DeviceError> {
    let Value::Dictionary(apps) = apps else {
        return Err(partial("LookupResult is not a dictionary"));
    };
    let mut usable = 0usize;
    for (key, entry) in apps {
        let Value::Dictionary(entry) = entry else {
            return Err(partial("an entry is not a dictionary"));
        };
        if BundleId::parse(key).is_err() {
            return Err(partial("an entry has an empty bundle id"));
        }
        match entry.get("CFBundleIdentifier").and_then(Value::as_string) {
            Some(id) if id == key => {}
            _ => return Err(partial("an entry has no matching CFBundleIdentifier")),
        }
        match entry.get("ApplicationType").and_then(Value::as_string) {
            Some("User" | "System") => usable += 1,
            Some(t) if KNOWN_TYPES.contains(&t) => {}
            _ => return Err(partial("an entry has no known ApplicationType")),
        }
    }
    if usable == 0 {
        return Err(DeviceError::Inventory(InventoryFault::Empty));
    }
    Ok(())
}

fn partial(why: &'static str) -> DeviceError {
    DeviceError::Inventory(InventoryFault::Partial(why))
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

    fn complete() -> RawReply {
        reply("<dict><key>Status</key><string>Complete</string></dict>")
    }

    /// Feeds messages in order, as the session does, and returns the first end.
    fn run(messages: Vec<RawReply>) -> Result<Option<RawInventory>, DeviceError> {
        let mut l = Lookup::default();
        for m in messages {
            if let Some(out) = l.push(m)? {
                return Ok(Some(out));
            }
        }
        Ok(None)
    }

    fn is_partial(r: &Result<Option<RawInventory>, DeviceError>) -> bool {
        matches!(r, Err(DeviceError::Inventory(InventoryFault::Partial(_))))
    }

    #[test]
    fn complete_reply_with_apps_passes() {
        let r = lookup(
            "Complete",
            &(app("fake.one", "User") + &app("fake.two", "System") + &app("fake.three", "Hidden")),
        );
        let inv = run(vec![r.clone()]).unwrap().unwrap();
        assert_eq!(inv.reply(), &r);
    }

    #[test]
    fn result_then_a_separate_complete_passes() {
        let r = lookup("", &app("fake.one", "User"));
        let inv = run(vec![r.clone(), complete()]).unwrap().unwrap();
        assert_eq!(inv.reply(), &r);
    }

    #[test]
    fn a_result_without_complete_is_not_an_inventory() {
        // The reviewer's case: one good app, one without ApplicationType, and no Status.
        let broken = "<key>fake.two</key><dict><key>CFBundleIdentifier</key>\
                      <string>fake.two</string></dict>";
        let r = lookup("", &(app("fake.one", "User") + broken));
        assert!(is_partial(&run(vec![r])));
        // Valid entries, but the reply ends without Complete: no inventory.
        assert_eq!(run(vec![lookup("", &app("fake.one", "User"))]), Ok(None));
    }

    #[test]
    fn every_entry_needs_a_known_type() {
        let missing = "<key>fake.two</key><dict><key>CFBundleIdentifier</key>\
                       <string>fake.two</string></dict>";
        let r = lookup("Complete", &(app("fake.one", "User") + missing));
        assert!(is_partial(&run(vec![r])));
        let odd = lookup(
            "Complete",
            &(app("fake.one", "User") + &app("fake.two", "Mystery")),
        );
        assert!(is_partial(&run(vec![odd])));
        let not_string = "<key>fake.two</key><dict><key>CFBundleIdentifier</key>\
                          <string>fake.two</string><key>ApplicationType</key><integer>1</integer></dict>";
        let r = lookup("Complete", &(app("fake.one", "User") + not_string));
        assert!(is_partial(&run(vec![r])));
    }

    #[test]
    fn empty_result_is_empty() {
        assert_eq!(
            run(vec![lookup("Complete", "")]),
            Err(DeviceError::Inventory(InventoryFault::Empty))
        );
        assert_eq!(
            run(vec![lookup("Complete", &app("fake.one", "Internal"))]),
            Err(DeviceError::Inventory(InventoryFault::Empty))
        );
    }

    #[test]
    fn progress_status_waits_for_complete() {
        let r = lookup("BrowsingApplications", &app("fake.one", "User"));
        assert_eq!(run(vec![r.clone()]), Ok(None));
        assert!(run(vec![r, complete()]).unwrap().is_some());
    }

    #[test]
    fn two_results_or_an_empty_message_are_partial() {
        let r = lookup("", &app("fake.one", "User"));
        assert!(is_partial(&run(vec![r.clone(), r, complete()])));
        assert!(is_partial(&run(vec![reply("<dict/>")])));
        let bad_status = reply("<dict><key>Status</key><integer>1</integer></dict>");
        assert!(is_partial(&run(vec![bad_status])));
    }

    #[test]
    fn entry_without_matching_id_is_partial() {
        let broken =
            "<key>fake.one</key><dict><key>ApplicationType</key><string>User</string></dict>";
        assert!(is_partial(&run(vec![lookup("Complete", broken)])));
        let mismatch = "<key>fake.one</key><dict><key>CFBundleIdentifier</key><string>fake.two</string>\
                        <key>ApplicationType</key><string>User</string></dict>";
        assert!(is_partial(&run(vec![lookup("Complete", mismatch)])));
        assert!(is_partial(&run(vec![lookup(
            "Complete",
            "<key>fake.one</key><string>x</string>"
        )])));
    }

    #[test]
    fn an_empty_bundle_id_is_partial() {
        // An empty key and an empty CFBundleIdentifier match each other, so only the id check stops them.
        let empty = app("", "User");
        assert!(is_partial(&run(vec![lookup(
            "Complete",
            &(app("fake.one", "User") + &empty)
        )])));
    }

    #[test]
    fn wrong_shapes_are_protocol_errors() {
        assert!(matches!(
            run(vec![reply("<array/>")]),
            Err(DeviceError::Protocol(_))
        ));
        assert!(matches!(
            run(vec![complete()]),
            Err(DeviceError::Protocol(_))
        ));
    }
}
