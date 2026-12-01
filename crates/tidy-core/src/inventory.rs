//! The installed apps (O§5, P2 to P4, P34): the raw Installation Proxy `Lookup` reply, decoded.
//!
//! An inventory feeds the `ignored` list of a write, so it fails closed (G7). A reply with no
//! User or System app, or with an entry that does not parse, is an error. There is no partial
//! inventory and no fallback. The device crate has already checked the shape of the reply; core
//! decodes it again, because a wrong inventory is a corrupt Home Screen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use plist::{Dictionary, Value};
use sha2::{Digest, Sha256};

use crate::device::{Detail, RawInventory};
use crate::id::{BundleId, DisplayId, ItemId};
use crate::item::{Icon, IconKind};
use crate::raw::RawDict;

/// The `ApplicationType` values Installation Proxy reports, and whether an app of that type can
/// be on the Home Screen. The one table: [`AppType::parse`] reads it for [`decode_inventory`],
/// for [`InstalledApp::is_home_eligible`] and for the device crate's check of a `Lookup` reply.
/// Any other value is not understood: it might be an app SpringBoard puts on a page, so an
/// inventory with one blocks a write (G7).
const APP_TYPES: [(&str, bool); 4] = [
    ("User", true),
    ("System", true),
    ("Internal", false),
    ("Hidden", false),
];

/// `ApplicationType`, one of the known values. Only User and System apps can be on the Home
/// Screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppType {
    name: &'static str,
    home: bool,
}

impl AppType {
    /// The known type named `s`, `None` for any other text.
    pub fn parse(s: &str) -> Option<Self> {
        APP_TYPES
            .iter()
            .find(|(name, _)| *name == s)
            .map(|&(name, home)| Self { name, home })
    }

    /// Every known type.
    pub fn known() -> impl Iterator<Item = Self> {
        APP_TYPES.iter().map(|&(name, home)| Self { name, home })
    }

    pub fn as_str(&self) -> &'static str {
        self.name
    }

    /// A User or System app: one that can be on a page (P2, P3).
    pub fn is_home_eligible(&self) -> bool {
        self.home
    }
}

/// One installed app or placeholder.
// Each flag is a separate Installation Proxy attribute.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub bundle: BundleId,
    /// `CFBundleDisplayName`, else `CFBundleName`, else the bundle id. Untrusted text (G17).
    pub name: Arc<str>,
    pub kind: AppType,
    /// `SBAppTags` has `hidden`.
    pub hidden: bool,
    /// `IsDemotedApp`: the binary is gone, the icon stays (P9).
    pub offloaded: bool,
    /// `IsPlaceholder`: still downloading (spec §3.3).
    pub placeholder: bool,
    /// On the helper list (P11).
    pub helper: bool,
}

/// Shapes only: the lengths of the bundle id and the name, the type and the flags. No text from
/// the phone (G17).
impl std::fmt::Debug for InstalledApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstalledApp")
            .field("bundle_len", &self.bundle.as_str().len())
            .field("name_len", &self.name.len())
            .field("kind", &self.kind.as_str())
            .field("hidden", &self.hidden)
            .field("offloaded", &self.offloaded)
            .field("placeholder", &self.placeholder)
            .field("helper", &self.helper)
            .finish()
    }
}

impl InstalledApp {
    /// A User or System app, placeholders included (P2, P3): the apps that can be on a page and
    /// that SpringBoard puts back when a write leaves them out.
    pub fn is_home_eligible(&self) -> bool {
        self.kind.is_home_eligible()
    }

    /// SpringBoard drops such an app from a page (P11). Tidy never puts one there.
    pub fn is_helper_like(&self) -> bool {
        self.hidden || self.helper
    }
}

/// Bundle ids of hidden helper apps that SpringBoard drops from a page (P11), beyond what
/// `SBAppTags` says. The list is data, so a new iOS can add to it without a code change.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HelperList(BTreeSet<BundleId>);

/// The count only: the list names apps (G17).
impl std::fmt::Debug for HelperList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HelperList({} ids)", self.0.len())
    }
}

impl HelperList {
    pub fn new(ids: impl IntoIterator<Item = BundleId>) -> Self {
        Self(ids.into_iter().collect())
    }

    pub fn contains(&self, id: &BundleId) -> bool {
        self.0.contains(id)
    }
}

/// Which inventory read built a payload. A stamp of the content that matters for `ignored` and
/// for validation: bundle ids, types and flags. Names are left out, so a renamed app does not
/// change it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct InventoryStamp([u8; 32]);

impl InventoryStamp {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// No bytes: a stamp is a hash of app ids (G17).
impl std::fmt::Debug for InventoryStamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InventoryStamp(…)")
    }
}

/// An inventory cannot be used. Every one of these blocks a write (G7). `Display` and `Debug`
/// print fixed text: nothing from the phone.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InventoryError {
    #[error("the reply is not an installed-app list")]
    NotAnInventory,
    /// An Installation Proxy error reply. The phone's text is in the [`Detail`].
    #[error("the phone answered with an error")]
    DeviceSaid(Detail),
    /// The reason is fixed text from tidy, never text from the phone.
    #[error("the inventory is partial or malformed: {0}")]
    Malformed(&'static str),
    #[error("no installed User or System apps in the reply")]
    Empty,
}

/// Installed apps by bundle id, in bundle id order.
#[derive(Clone, PartialEq)]
pub struct Inventory {
    apps: BTreeMap<Box<str>, InstalledApp>,
    stamp: InventoryStamp,
}

/// Counts only: the apps carry names and ids (G17).
impl std::fmt::Debug for Inventory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Inventory {{ apps: {}, home eligible: {} }}",
            self.apps.len(),
            self.home_eligible(true).count()
        )
    }
}

fn flag(entry: &Dictionary, key: &str) -> Result<bool, InventoryError> {
    match entry.get(key) {
        None => Ok(false),
        Some(Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(InventoryError::Malformed("a flag is not a boolean")),
    }
}

fn hidden_tag(entry: &Dictionary) -> Result<bool, InventoryError> {
    match entry.get("SBAppTags") {
        None => Ok(false),
        Some(Value::Array(tags)) => Ok(tags.iter().any(|t| t.as_string() == Some("hidden"))),
        Some(_) => Err(InventoryError::Malformed("SBAppTags is not a list")),
    }
}

fn text(entry: &Dictionary, key: &str) -> Option<Arc<str>> {
    match entry.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(Arc::from(s.as_str())),
        _ => None,
    }
}

fn entry(key: &str, value: &Value, helpers: &HelperList) -> Result<InstalledApp, InventoryError> {
    let Value::Dictionary(e) = value else {
        return Err(InventoryError::Malformed("an entry is not a dictionary"));
    };
    let bundle = BundleId::parse(key)
        .map_err(|_| InventoryError::Malformed("an entry has an empty bundle id"))?;
    if e.get("CFBundleIdentifier").and_then(Value::as_string) != Some(key) {
        return Err(InventoryError::Malformed(
            "an entry has no matching CFBundleIdentifier",
        ));
    }
    let Some(Value::String(kind)) = e.get("ApplicationType") else {
        return Err(InventoryError::Malformed("an entry has no ApplicationType"));
    };
    let kind = AppType::parse(kind).ok_or(InventoryError::Malformed(
        "an entry has an unknown ApplicationType",
    ))?;
    let name = text(e, "CFBundleDisplayName")
        .or_else(|| text(e, "CFBundleName"))
        .unwrap_or_else(|| Arc::from(key));
    Ok(InstalledApp {
        helper: helpers.contains(&bundle),
        bundle,
        name,
        kind,
        hidden: hidden_tag(e)?,
        offloaded: flag(e, "IsDemotedApp")?,
        placeholder: flag(e, "IsPlaceholder")?,
    })
}

fn stamp_of(apps: &BTreeMap<Box<str>, InstalledApp>) -> InventoryStamp {
    fn put(h: &mut Sha256, bytes: &[u8]) {
        // A length prefix keeps `ab` + `c` apart from `a` + `bc`.
        h.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_be_bytes());
        h.update(bytes);
    }
    let mut h = Sha256::new();
    for app in apps.values() {
        put(&mut h, app.bundle.as_str().as_bytes());
        put(&mut h, app.kind.as_str().as_bytes());
        let flags = u8::from(app.hidden)
            | u8::from(app.offloaded) << 1
            | u8::from(app.placeholder) << 2
            | u8::from(app.helper) << 3;
        h.update([flags]);
    }
    InventoryStamp(h.finalize().into())
}

/// Decode the `Lookup` reply (G7).
///
/// `helpers` marks apps that SpringBoard drops from a page. An empty reply, a reply with no User
/// or System app, and any entry that does not parse or has a type [`AppType::parse`] does not
/// know is an error: a missing app lands on a page (P1 to P3).
pub fn decode_inventory(
    raw: &RawInventory,
    helpers: &HelperList,
) -> Result<Inventory, InventoryError> {
    let Value::Dictionary(root) = raw.reply().value() else {
        return Err(InventoryError::NotAnInventory);
    };
    if let Some(msg) = root.get("Error").or_else(|| root.get("error")) {
        return Err(InventoryError::DeviceSaid(Detail::new(
            msg.as_string().unwrap_or("<non-string error value>"),
        )));
    }
    let Some(Value::Dictionary(result)) = root.get("LookupResult") else {
        return Err(InventoryError::NotAnInventory);
    };
    let mut apps = BTreeMap::new();
    for (key, value) in result {
        let app = entry(key, value, helpers)?;
        apps.insert(Box::<str>::from(key.as_str()), app);
    }
    if !apps.values().any(InstalledApp::is_home_eligible) {
        return Err(InventoryError::Empty);
    }
    let stamp = stamp_of(&apps);
    Ok(Inventory { apps, stamp })
}

impl Inventory {
    pub fn stamp(&self) -> InventoryStamp {
        self.stamp
    }

    pub fn len(&self) -> usize {
        self.apps.len()
    }

    /// Never `true` for an inventory [`decode_inventory`] made.
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    pub fn get(&self, bundle: &str) -> Option<&InstalledApp> {
        self.apps.get(bundle)
    }

    pub fn iter(&self) -> impl Iterator<Item = &InstalledApp> {
        self.apps.values()
    }

    /// The apps that can be on a page and that SpringBoard puts back (P2, P3): User and System,
    /// placeholders included, in bundle id order. Hidden apps are in or out by the C1 switch.
    pub fn home_eligible(&self, include_hidden: bool) -> impl Iterator<Item = &InstalledApp> {
        self.apps
            .values()
            .filter(move |a| a.is_home_eligible() && (include_hidden || !a.hidden))
    }

    /// The icon dictionary of an app that comes from the App Library (P9): both ids, or only
    /// `displayIdentifier` for an offloaded app. A downloading placeholder takes the two-key
    /// form (spec §3.3). `None` when the app is not installed.
    pub fn library_raw(&self, bundle: &str) -> Option<RawDict> {
        let app = self.get(bundle)?;
        let mut d = Dictionary::new();
        if !app.offloaded {
            d.insert(
                "bundleIdentifier".to_owned(),
                Value::String(bundle.to_owned()),
            );
        }
        d.insert(
            "displayIdentifier".to_owned(),
            Value::String(bundle.to_owned()),
        );
        Some(RawDict::new(d))
    }

    /// An [`Icon`] for an app from the App Library, ready for
    /// [`Layout::from_library`](crate::Layout::from_library). `None` when the app is not an
    /// installed User or System app.
    pub fn library_icon(&self, bundle: &str) -> Option<Icon> {
        let app = self.get(bundle).filter(|a| a.is_home_eligible())?;
        let raw = self.library_raw(bundle)?;
        let id = DisplayId::parse(bundle).ok()?;
        Some(Icon {
            id: ItemId::Display(id),
            kind: if app.offloaded {
                IconKind::Offloaded
            } else {
                IconKind::App {
                    bundle: app.bundle.clone(),
                }
            },
            raw,
        })
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::raw::RawMessage;

    fn doc(body: &str) -> RawMessage {
        RawMessage::parse(Bytes::from(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>"
        )))
        .unwrap()
    }

    /// One message that holds the result and the `Complete` status, as the phone sends it.
    fn reply(body: &str) -> RawInventory {
        let r = doc(body);
        RawInventory::new(r.clone(), &r).unwrap()
    }

    fn app(id: &str, kind: &str, extra: &str) -> String {
        format!(
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>ApplicationType</key><string>{kind}</string>{extra}</dict>"
        )
    }

    fn lookup(apps: &str) -> RawInventory {
        reply(&format!(
            "<dict><key>Status</key><string>Complete</string>\
             <key>LookupResult</key><dict>{apps}</dict></dict>"
        ))
    }

    #[test]
    fn decodes_types_and_flags() {
        let inv = lookup(&format!(
            "{}{}{}{}",
            app("a.user", "User", ""),
            app(
                "a.hidden",
                "System",
                "<key>SBAppTags</key><array><string>hidden</string></array>"
            ),
            app("a.off", "User", "<key>IsDemotedApp</key><true/>"),
            app("a.internal", "Internal", "<key>IsPlaceholder</key><true/>"),
        ));
        let inv = decode_inventory(&inv, &HelperList::default()).unwrap();
        assert_eq!(inv.len(), 4);
        assert!(inv.get("a.hidden").unwrap().hidden);
        assert!(inv.get("a.off").unwrap().offloaded);
        assert!(inv.get("a.internal").unwrap().placeholder);
        assert!(!inv.get("a.internal").unwrap().is_home_eligible());
        let eligible: Vec<_> = inv
            .home_eligible(true)
            .map(|a| a.bundle.as_str().to_owned())
            .collect();
        assert_eq!(eligible, ["a.hidden", "a.off", "a.user"]);
        let visible: Vec<_> = inv
            .home_eligible(false)
            .map(|a| a.bundle.as_str().to_owned())
            .collect();
        assert_eq!(visible, ["a.off", "a.user"]);
    }

    #[test]
    fn fails_closed() {
        let h = HelperList::default();
        let cases: [(RawInventory, InventoryError); 4] = [
            (lookup(""), InventoryError::Empty),
            (lookup(&app("a.int", "Internal", "")), InventoryError::Empty),
            (
                lookup(&format!(
                    "{}<key>b</key><string>no</string>",
                    app("a", "User", "")
                )),
                InventoryError::Malformed("an entry is not a dictionary"),
            ),
            (
                lookup(
                    "<key>x</key><dict><key>CFBundleIdentifier</key><string>y</string>\
                     <key>ApplicationType</key><string>User</string></dict>",
                ),
                InventoryError::Malformed("an entry has no matching CFBundleIdentifier"),
            ),
        ];
        for (raw, want) in cases {
            assert_eq!(decode_inventory(&raw, &h).unwrap_err(), want);
        }
    }

    #[test]
    fn only_a_complete_reply_makes_an_inventory() {
        let complete = doc("<dict><key>Status</key><string>Complete</string></dict>");
        let apps = app("a", "User", "");
        // The finding: a progress status with a result is not an inventory a write may use.
        let browsing = doc(&format!(
            "<dict><key>Status</key><string>BrowsingApplications</string>\
             <key>LookupResult</key><dict>{apps}</dict></dict>"
        ));
        assert_eq!(
            RawInventory::new(browsing.clone(), &browsing),
            Err(crate::device::InventoryFault::Incomplete)
        );
        // No status at all, alone: still no proof.
        let bare = doc(&format!(
            "<dict><key>LookupResult</key><dict>{apps}</dict></dict>"
        ));
        assert_eq!(
            RawInventory::new(bare.clone(), &bare),
            Err(crate::device::InventoryFault::Incomplete)
        );
        // `Complete` in a separate message is the proof.
        let inv = RawInventory::new(browsing.clone(), &complete).unwrap();
        assert!(decode_inventory(&inv, &HelperList::default()).is_ok());
        let inv = RawInventory::new(bare.clone(), &complete).unwrap();
        assert!(decode_inventory(&inv, &HelperList::default()).is_ok());
        // A second result is not a completion, and neither is a message with no result.
        assert!(RawInventory::new(bare.clone(), &lookup(&apps).reply().clone()).is_err());
        assert!(RawInventory::new(complete.clone(), &complete).is_err());
        assert!(RawInventory::new(doc("<array/>"), &complete).is_err());
    }

    #[test]
    fn a_bad_flag_type_is_malformed() {
        let raw = lookup(&app(
            "a",
            "User",
            "<key>IsDemotedApp</key><string>yes</string>",
        ));
        assert_eq!(
            decode_inventory(&raw, &HelperList::default()).unwrap_err(),
            InventoryError::Malformed("a flag is not a boolean")
        );
        let raw = lookup(&app(
            "a",
            "User",
            "<key>SBAppTags</key><string>hidden</string>",
        ));
        assert_eq!(
            decode_inventory(&raw, &HelperList::default()).unwrap_err(),
            InventoryError::Malformed("SBAppTags is not a list")
        );
    }

    #[test]
    fn an_error_envelope_never_prints_the_phone_text() {
        let raw = reply(
            "<dict><key>Status</key><string>Complete</string><key>LookupResult</key><dict/>\
             <key>Error</key><string>com.example.secret</string></dict>",
        );
        let err = decode_inventory(&raw, &HelperList::default()).unwrap_err();
        for shown in [err.to_string(), format!("{err:?}")] {
            assert!(!shown.contains("com.example.secret"), "{shown}");
        }
        assert!(matches!(err, InventoryError::DeviceSaid(_)));
    }

    #[test]
    fn the_helper_list_marks_apps() {
        let h = HelperList::new([BundleId::parse("a.help").unwrap()]);
        let inv = decode_inventory(
            &lookup(&format!(
                "{}{}",
                app("a.help", "System", ""),
                app("a.b", "User", "")
            )),
            &h,
        )
        .unwrap();
        assert!(inv.get("a.help").unwrap().is_helper_like());
        assert!(!inv.get("a.b").unwrap().is_helper_like());
    }

    #[test]
    fn the_stamp_follows_content_not_names_or_order() {
        let h = HelperList::default();
        let a = decode_inventory(
            &lookup(&format!("{}{}", app("a", "User", ""), app("b", "User", ""))),
            &h,
        )
        .unwrap();
        let b = decode_inventory(
            &lookup(&format!(
                "{}{}",
                app(
                    "b",
                    "User",
                    "<key>CFBundleDisplayName</key><string>Renamed</string>"
                ),
                app("a", "User", "")
            )),
            &h,
        )
        .unwrap();
        assert_eq!(a.stamp(), b.stamp());
        let c = decode_inventory(
            &lookup(&format!(
                "{}{}",
                app("a", "User", ""),
                app("b", "User", "<key>IsPlaceholder</key><true/>")
            )),
            &h,
        )
        .unwrap();
        assert_ne!(a.stamp(), c.stamp());
    }

    #[test]
    fn library_icons_follow_p9() {
        let inv = decode_inventory(
            &lookup(&format!(
                "{}{}{}",
                app("a.app", "User", ""),
                app("a.off", "User", "<key>IsDemotedApp</key><true/>"),
                app("a.dl", "User", "<key>IsPlaceholder</key><true/>"),
            )),
            &HelperList::default(),
        )
        .unwrap();
        let keys = |id: &str| -> Vec<String> {
            inv.library_raw(id)
                .unwrap()
                .keys()
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(keys("a.app"), ["bundleIdentifier", "displayIdentifier"]);
        assert_eq!(keys("a.dl"), ["bundleIdentifier", "displayIdentifier"]);
        assert_eq!(keys("a.off"), ["displayIdentifier"]);
        assert!(matches!(
            inv.library_icon("a.off").unwrap().kind(),
            IconKind::Offloaded
        ));
        assert!(matches!(
            inv.library_icon("a.app").unwrap().kind(),
            IconKind::App { .. }
        ));
        assert!(inv.library_icon("a.missing").is_none());
    }
}
