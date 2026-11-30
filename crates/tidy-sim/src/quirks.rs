//! Quirk profiles: which SpringBoard behaviours the sim reproduces (O§8).
//!
//! Every field names the pitfall (`Pn`) or write hazard (`Wn`) from `icon-state.md` it models. A flag set
//! to `true` means "SpringBoard does the hazardous thing". `Quirks::ideal()` turns every hazard off so a
//! correct client and a wrong client can be compared on a well-behaved phone.
//!
//! Tags on profile values: `[inf]` means the sim infers the value for that iOS version from evidence on
//! another version or from a source that names no version. `[sim]` means no source states the behaviour;
//! the sim picks one so a wrong payload shows. Neither is a fact about a real phone.

/// Where SpringBoard puts a web clip or web app that a write left out (P10 / W8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebReturn {
    /// A new last page (iOS 27, IS evidence).
    NewLastPage,
    /// The first free cell of a page (iOS 26.6.2, HM evidence).
    FirstFreeSpot,
    /// Not a real behaviour: the item leaves the screen. Used by `ideal()` only.
    Gone,
}

/// What the phone sends back after `setIconState` (P21 / C5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyMode {
    /// No reply at all. The client must not wait for one.
    None,
    /// Exactly four bytes, at once (IDB evidence).
    FourBytes,
    /// Four bytes that arrive `n` virtual steps after the send, on the same socket. A client that reuses
    /// the socket for its next command reads these bytes as the answer to that command (P22).
    Late(u32),
}

/// Behaviour switches. Fields are public so a test can flip one on a profile.
// A struct of independent on/off switches is the point of this type.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quirks {
    /// P1 / W1: a list-form write re-adds every installed app it does not mention.
    pub list_form_readds_apps: bool,
    /// P2-P4 / W2-W4, W12: an installed app that is on neither a page nor in `ignored` is put on a page.
    pub short_ignored_readds: bool,
    /// C1 / OQ5 `[sim]`: a hidden app is held to the same rule. One left out of both the pages and `ignored`
    /// is put on a page. IS keeps hidden apps in `ignored`, HM leaves them out, and no phone test settles
    /// it. On, the sim enforces tidy's default (C1: include), so a client that drops one is seen.
    pub hidden_apps_need_ignored: bool,
    /// `[sim]`: an app both on a page and in `ignored` leaves the screen. The spec states no behaviour; this
    /// one makes the bad partition show in a read.
    pub ignored_beats_screen: bool,
    /// P5 / W5: a folder carrying `iconType: "folder"` is dropped without an error.
    pub icontype_folder_vanishes: bool,
    /// P15 / W6: pages past this count are dropped.
    pub max_pages: Option<u8>,
    /// W7 `[fake]`: icons that do not fit a page spill to a new next page. When off they go to the
    /// App Library: `[sim]`, the spec states no real behaviour. An icon larger than the grid is refused
    /// either way (`Reject::Unplaceable`).
    pub overflow_spills: bool,
    /// P10 / W8: where a web clip left out of a write comes back.
    pub web_item_returns: WebReturn,
    /// P11 / W9: hidden helper apps on a page are dropped.
    pub helpers_dropped: bool,
    /// P12 / W10: a single configured widget written without `uniqueIdentifier` gets a new id.
    pub widget_without_unique_gets_new_id: bool,
    /// P18 / W11: a write without pins closes every gap. A pinned page reads back in cell order (P19).
    pub gaps_close_without_pins: bool,
    /// P14: a stack's chosen element is dropped by a write.
    pub stack_selection_dropped: bool,
    /// P21 / C5: the reply to `setIconState`.
    pub reply: ReplyMode,
    /// P25: on a nearly full page SpringBoard moves widgets. When and how is `[sim]` (see `apply::reflow`).
    pub widget_reflow_when_full: bool,
    /// P25: after a write SpringBoard puts an unreported web clip into a free slot of an existing page.
    pub stray_webclip_after_write: bool,
    /// P38: widgets and stacks carry an empty `iconLists` in a read.
    pub widgets_carry_empty_iconlists: bool,
    /// P37: the device exposes an `appPredictions` item. Read by `fixture` and `arb`, not by the wire
    /// code: the item itself lives in `SbState`.
    pub app_predictions_item: bool,
    /// OQ3: a payload with a fractional-second date is ignored whole. Off in every named profile: what a
    /// real phone does is unverified. On, it is the strict oracle for tidy's whole-second write default.
    pub reject_fractional_dates: bool,
    /// P24: after a write, this many `getIconState` reads still return the old state.
    pub apply_delay_reads: u8,
}

impl Quirks {
    /// iOS 26.6.x iPhone: web clips return to the first free spot (HM, 26.6.2). The sources name no
    /// version for the stack reset or the P25 behaviours, so their split between 26.6 and 27.0 is `[inf]`.
    pub fn ios26_6() -> Self {
        Self {
            list_form_readds_apps: true,
            short_ignored_readds: true,
            hidden_apps_need_ignored: true,
            ignored_beats_screen: true,
            // [inf] on 26.x: the evidence is iOS 27.0 and 27.x.
            icontype_folder_vanishes: true,
            // [inf] on 26.x: the evidence is iOS 27.2 (C9).
            max_pages: Some(15),
            overflow_spills: true,
            web_item_returns: WebReturn::FirstFreeSpot,
            helpers_dropped: true,
            widget_without_unique_gets_new_id: true,
            gaps_close_without_pins: true,
            // [inf]: P14 names no iOS version.
            stack_selection_dropped: false,
            reply: ReplyMode::None,
            // [inf]: P25 names no iOS version.
            widget_reflow_when_full: false,
            // [inf]: P25 names no iOS version.
            stray_webclip_after_write: false,
            widgets_carry_empty_iconlists: true,
            app_predictions_item: true,
            reject_fractional_dates: false,
            apply_delay_reads: 0,
        }
    }

    /// iOS 27.0.x iPhone: web clips return on a new last page (IS, iOS 27). The stack reset, the widget
    /// reflow and the stray web clip are `[inf]` for 27.0: their sources name no version.
    pub fn ios27_0() -> Self {
        Self {
            web_item_returns: WebReturn::NewLastPage,
            stack_selection_dropped: true,
            widget_reflow_when_full: true,
            stray_webclip_after_write: true,
            ..Self::ios26_6()
        }
    }

    /// iOS 27.2 iPhone. Same hazards as 27.0; the 15-page cap and the helper drop are evidenced here.
    pub fn ios27_2() -> Self {
        Self::ios27_0()
    }

    /// A well-behaved phone: no hazard fires. A correct client and a wrong client both round-trip.
    pub fn ideal() -> Self {
        Self {
            list_form_readds_apps: false,
            short_ignored_readds: false,
            hidden_apps_need_ignored: false,
            ignored_beats_screen: false,
            icontype_folder_vanishes: false,
            max_pages: None,
            overflow_spills: true,
            web_item_returns: WebReturn::Gone,
            helpers_dropped: false,
            widget_without_unique_gets_new_id: false,
            gaps_close_without_pins: false,
            stack_selection_dropped: false,
            reply: ReplyMode::FourBytes,
            widget_reflow_when_full: false,
            stray_webclip_after_write: false,
            widgets_carry_empty_iconlists: false,
            app_predictions_item: false,
            reject_fractional_dates: false,
            apply_delay_reads: 0,
        }
    }

    /// The four named profiles with a label, for tests that loop over all of them.
    pub fn profiles() -> [(&'static str, Self); 4] {
        [
            ("ios26_6", Self::ios26_6()),
            ("ios27_0", Self::ios27_0()),
            ("ios27_2", Self::ios27_2()),
            ("ideal", Self::ideal()),
        ]
    }
}
