//! `SimDevice`: the wire level of the fake SpringBoard. Sync, no clock, no sockets.

use plist::{Dictionary, Value};

use crate::apply::{self, SetResult};
use crate::model::{App, Icon, IconKind, SbState};
use crate::quirks::Quirks;

/// Options of an Installation Proxy `Lookup`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookupOptions {
    /// `Any`, `User` or `System`.
    pub application_type: String,
    /// Placeholders (downloading) and offloaded apps appear only when this is true (P3).
    pub show_placeholders: bool,
    /// `None` returns every attribute.
    pub return_attributes: Option<Vec<String>>,
}

impl LookupOptions {
    /// The options a safe write needs (spec section 5.2).
    pub fn for_write() -> Self {
        Self {
            application_type: "Any".to_owned(),
            show_placeholders: true,
            return_attributes: Some(
                [
                    "CFBundleIdentifier",
                    "CFBundleDisplayName",
                    "CFBundleName",
                    "ApplicationType",
                    "SBAppTags",
                    "IsDemotedApp",
                    "IsPlaceholder",
                ]
                .map(str::to_owned)
                .to_vec(),
            ),
        }
    }

    /// What `idevice::get_apps` sends: no placeholders (P34).
    pub fn without_placeholders() -> Self {
        Self {
            show_placeholders: false,
            ..Self::for_write()
        }
    }
}

/// A fake SpringBoard.
#[derive(Clone, Debug)]
pub struct SimDevice {
    state: SbState,
    quirks: Quirks,
    /// Bytes served for the next `reads_left` reads (P24).
    stale: Option<(Vec<u8>, u8)>,
}

impl SimDevice {
    /// When the profile says widgets carry an empty `iconLists` (P38), the phone's own widgets get one here.
    /// After that the sim stores each widget as a write sends it, so a write that strips the key reads back
    /// without it (C4).
    pub fn new(mut state: SbState, quirks: Quirks) -> Self {
        if quirks.widgets_carry_empty_iconlists {
            carry_empty_iconlists(&mut state);
        }
        Self {
            state,
            quirks,
            stale: None,
        }
    }

    /// The oracle's view of the phone, including what a read cannot show (gaps, pins, App Library).
    pub fn state(&self) -> &SbState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut SbState {
        &mut self.state
    }

    pub fn quirks(&self) -> &Quirks {
        &self.quirks
    }

    pub fn quirks_mut(&mut self) -> &mut Quirks {
        &mut self.quirks
    }

    pub fn udid(&self) -> &str {
        &self.state.udid
    }

    /// `getIconState` with `formatVersion` `"2"`: a binary plist list `[dock, page1, ...]` with the dates
    /// as the device holds them (fractional seconds included).
    pub fn get_icon_state(&mut self) -> Vec<u8> {
        if let Some((bytes, left)) = &mut self.stale {
            if *left > 0 {
                *left -= 1;
                return bytes.clone();
            }
            self.stale = None;
        }
        self.render_icon_state()
    }

    /// What the state renders to now, as `getIconState` would answer once no stale reply is
    /// left. It reads nothing and changes nothing: for tests that look at the phone.
    pub fn peek_icon_state(&self) -> Vec<u8> {
        self.render_icon_state()
    }

    /// `setIconState`. `xml_or_binary` is the plist request `{command: "setIconState", iconState}`, XML or
    /// binary, with or without the 4-byte length frame. A bare state has no command and is not a write.
    pub fn set_icon_state(&mut self, xml_or_binary: &[u8]) -> SetResult {
        let before = self.render_icon_state();
        let result = apply::apply(&mut self.state, &self.quirks, xml_or_binary);
        if matches!(result.outcome, apply::SetOutcome::Applied(_))
            && self.quirks.apply_delay_reads > 0
        {
            self.stale = Some((before, self.quirks.apply_delay_reads));
        }
        result
    }

    /// Installation Proxy `Lookup`. Placeholders and offloaded apps only with `ShowPlaceholders`.
    pub fn lookup(&self, opts: &LookupOptions) -> Vec<u8> {
        let mut result = Dictionary::new();
        for app in self.state.apps.values() {
            if app.is_placeholder_like() && !opts.show_placeholders {
                continue;
            }
            if opts.application_type != "Any" && opts.application_type != app.kind.as_str() {
                continue;
            }
            result.insert(
                app.bundle.clone(),
                Value::Dictionary(lookup_entry(app, opts)),
            );
        }
        let mut reply = Dictionary::new();
        reply.insert("Status".into(), "Complete".into());
        reply.insert("LookupResult".into(), Value::Dictionary(result));
        to_binary(&Value::Dictionary(reply))
    }

    /// `getHomeScreenIconMetrics`.
    pub fn metrics(&self) -> Vec<u8> {
        let g = self.state.grid;
        let mut d = Dictionary::new();
        d.insert("homeScreenIconColumns".into(), i64::from(g.cols()).into());
        d.insert("homeScreenIconRows".into(), i64::from(g.rows()).into());
        d.insert(
            "homeScreenIconDockMaxCount".into(),
            i64::from(g.dock()).into(),
        );
        d.insert(
            "homeScreenIconFolderColumns".into(),
            i64::from(g.folder_cols()).into(),
        );
        d.insert(
            "homeScreenIconFolderRows".into(),
            i64::from(g.folder_rows()).into(),
        );
        to_binary(&Value::Dictionary(d))
    }

    fn render_icon_state(&self) -> Vec<u8> {
        let mut lists = Vec::with_capacity(self.state.pages.len() + 1);
        lists.push(Value::Array(
            self.state.dock.iter().map(icon_value).collect(),
        ));
        for page in &self.state.pages {
            lists.push(Value::Array(
                page.slots.iter().map(|s| icon_value(&s.icon)).collect(),
            ));
        }
        to_binary(&Value::Array(lists))
    }
}

fn lookup_entry(app: &App, opts: &LookupOptions) -> Dictionary {
    let mut all = Dictionary::new();
    all.insert("CFBundleIdentifier".into(), app.bundle.clone().into());
    all.insert("CFBundleDisplayName".into(), app.name.clone().into());
    all.insert("CFBundleName".into(), app.name.clone().into());
    all.insert("ApplicationType".into(), app.kind.as_str().into());
    if app.hidden {
        all.insert("SBAppTags".into(), Value::Array(vec!["hidden".into()]));
    }
    all.insert("IsDemotedApp".into(), app.offloaded.into());
    all.insert("IsPlaceholder".into(), app.placeholder.into());
    match &opts.return_attributes {
        None => all,
        Some(keys) => {
            let mut out = Dictionary::new();
            for k in keys {
                if let Some(v) = all.get(k) {
                    out.insert(k.clone(), v.clone());
                }
            }
            out
        }
    }
}

fn carry_empty_iconlists(state: &mut SbState) {
    let icons = state.dock.iter_mut().chain(
        state
            .pages
            .iter_mut()
            .flat_map(|p| p.slots.iter_mut().map(|s| &mut s.icon)),
    );
    for icon in icons {
        if icon.is_widget() && !icon.raw.contains_key("iconLists") {
            icon.raw
                .insert("iconLists".into(), Value::Array(Vec::new()));
        }
    }
}

/// The dictionary a read shows for one icon.
pub(crate) fn icon_value(icon: &Icon) -> Value {
    let mut d = icon.raw.clone();
    match &icon.kind {
        IconKind::Folder(pages) => {
            d.insert("listType".into(), "folder".into());
            let lists = pages
                .iter()
                .map(|p| Value::Array(p.iter().map(icon_value).collect()))
                .collect();
            d.insert("iconLists".into(), Value::Array(lists));
        }
        IconKind::Widget(w) => {
            // A single widget exports its settings id only as `userSelectedElementIdentifier`; a stack
            // exports the element on show.
            let selected = if w.stack {
                w.chosen.as_ref()
            } else {
                w.uid.as_ref()
            };
            if let Some(s) = selected {
                d.insert("userSelectedElementIdentifier".into(), s.clone().into());
            }
        }
        _ => {}
    }
    Value::Dictionary(d)
}

pub(crate) fn to_binary(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    // Writing to a Vec cannot fail for values the sim builds.
    v.to_writer_binary(&mut out)
        .expect("binary plist write to a Vec");
    out
}
