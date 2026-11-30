//! The wire commands tidy sends. A closed set, all reads.
//!
//! [`Command`] is the only way to build a request. It has no variant that changes the phone. The
//! `read_only_guard` test checks the variants and every string literal in this file against a list, so a
//! new command cannot slip in without a change to that test.

use plist::{Dictionary, Value};
use tidy_core::BundleId;

use crate::wire::Service;

/// `ReturnAttributes` of the inventory lookup (spec §5.2, plus `IsPlaceholder`).
const INVENTORY_ATTRIBUTES: [&str; 7] = [
    "CFBundleIdentifier",
    "CFBundleDisplayName",
    "CFBundleName",
    "ApplicationType",
    "SBAppTags",
    "IsDemotedApp",
    "IsPlaceholder",
];

/// One read request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
    /// `getIconState`, `formatVersion` `"2"`.
    GetIconState,
    /// `getIconPNGData` for one app.
    GetIconPng(BundleId),
    /// `getHomeScreenWallpaperPNGData`.
    GetWallpaper,
    /// `getHomeScreenIconMetrics`.
    GetMetrics,
    /// Installation Proxy `Lookup`: every app type, placeholders included, with a fixed attribute list.
    LookupApps,
}

impl Command {
    /// The service that takes this command.
    pub fn service(&self) -> Service {
        match self {
            Self::LookupApps => Service::InstallationProxy,
            _ => Service::SpringBoard,
        }
    }

    /// The request as an XML plist, ready for framing.
    pub fn xml(&self) -> Vec<u8> {
        let mut out = Vec::new();
        Value::Dictionary(self.dictionary())
            .to_writer_xml(&mut out)
            .expect("an XML plist write to a Vec cannot fail");
        out
    }

    fn dictionary(&self) -> Dictionary {
        let mut d = Dictionary::new();
        match self {
            Self::GetIconState => {
                d.insert("command".into(), "getIconState".into());
                d.insert("formatVersion".into(), "2".into());
            }
            Self::GetIconPng(id) => {
                d.insert("command".into(), "getIconPNGData".into());
                d.insert("bundleId".into(), id.as_str().into());
            }
            Self::GetWallpaper => {
                d.insert("command".into(), "getHomeScreenWallpaperPNGData".into());
            }
            Self::GetMetrics => {
                d.insert("command".into(), "getHomeScreenIconMetrics".into());
            }
            Self::LookupApps => {
                let mut options = Dictionary::new();
                options.insert("ApplicationType".into(), "Any".into());
                options.insert("ShowPlaceholders".into(), true.into());
                options.insert(
                    "ReturnAttributes".into(),
                    Value::Array(INVENTORY_ATTRIBUTES.iter().map(|a| (*a).into()).collect()),
                );
                d.insert("Command".into(), "Lookup".into());
                d.insert("ClientOptions".into(), Value::Dictionary(options));
            }
        }
        d
    }
}
