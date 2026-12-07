# tidy core and engine design (Opus)

Status: design only, 2026-11-30. No code was run against a phone. Input: `icon-state.md` (cited as `spec §N`, pitfalls `P1`-`P40`, conflicts `C1`-`C9`, open questions `OQ1`-`OQ22`).
Tags: `[inf]` = my inference, needs a check. Everything else follows from the spec or from code I read (`idevice` 0.1.68 at `c8fff6d`, Rune `c4b588c`).

Goal restated: tidy rearranges a real iPhone Home Screen and must never leave the phone worse than it found it. Every write is planned, backed up, sent in the one safe wire form, read back on a fresh connection, and rolled back on mismatch. CLI, MCP, ChatGPT chat and the app share one tools layer. Only a human approves a write.

---

## 1. Crates

Nine crates. Each one earns its place by a dependency it isolates or a check it makes possible.

| Crate | Kind | Owns | Why separate |
| --- | --- | --- | --- |
| `tidy-core` | pure, sync, no I/O, no clock, no RNG | ids, raw plist wrapper, item taxonomy, `Layout`, edits, placement, decode/encode, validation, payload builder, canonical form, fingerprint, diff, readback comparator, apply state machine (pure `step`), annotations model, TOML spec parser, `Device` trait (a port, no impl) | Everything that decides safety is testable with no runtime, fuzzable, benchable |
| `tidy-sim` | pure model + async adapter | Fake SpringBoard with quirk profiles and fault injection. Implements `Device`. Also the Demo device | Must NOT reuse core's codec, so it is an independent oracle (section 8). Builds on Windows CI with no `idevice` |
| `tidy-device` | I/O | `IdeviceDevice`: USB (usbmuxd) and Wi-Fi (RemotePairing + RSD tunnel), raw framing, discovery | Isolates `idevice` (pinned `=0.1.68`, API churn) and its TLS/tunnel deps |
| `tidy-engine` | I/O, async (tokio) | Apply runner, backup store, journal, device lock, pin book, session, icon disk cache, approval queue, the shared tools layer (`ModelTools`, `HumanTools`) | One place for side effects. Tools live here because every tool is a thin call into the session or runner |
| `tidy-mcp` | I/O | MCP server adapter (rmcp, stdio) over `ModelTools` | `cargo check -p tidy-mcp` alone, without feature `human-gate`, proves the MCP code cannot mint an approval (section 9) |
| `tidy-chat` | I/O | ChatGPT sign-in, Responses streaming, tool-call loop over `ModelTools` | Same isolation proof as `tidy-mcp`. Network/OAuth deps stay out of the UI crate; testable against a mock server without Rune |
| `tidy-approve` | I/O, human side | `tidy approve`: list the requests that wait, approve one on a fresh read, show tidy's own change lines, ask for the typed confirmation, run the write | The human half of the approval queue. It turns `human-gate` on, so the CLI and the tests that approve use it and `tidy-mcp` never does |
| `tidy-cli` | bin `tidy` | Subcommands `read`, `plan`, `apply`, `backups`, `restore`, `approve`, `demo`, `mcp`, `research` | Thin shell |
| `tidy-app` | bin, Rune | Editor canvas, change list, approval sheet, chat panel, annotations | Thin shell over `HumanTools` + `tidy-chat` |

Dependency direction (arrow = depends on):

```
tidy-sim, tidy-device, tidy-engine  ──► tidy-core      (tidy-sim: Device trait + raw types only)
tidy-mcp, tidy-chat                 ──► tidy-engine
tidy-approve                        ──► tidy-engine (human-gate)
tidy-cli                            ──► tidy-engine, tidy-mcp, tidy-approve, tidy-device, tidy-sim
tidy-app                            ──► tidy-engine, tidy-chat, tidy-device, tidy-sim
```

`tidy-cli` and `tidy-app` choose the device at the edge. Those two and `tidy-approve` are the only crates that enable feature `human-gate` on `tidy-engine`.

Rules:
- `tidy-core` has no `tokio`, no `std::fs`, no `SystemTime::now`. Time and page UUIDs come in as arguments.
- `tidy-sim` imports from core only `Device`, `RawReply`, `RawInventory`, `RawMetrics`, `WireBytes`, `Udid`. It parses the payload with `plist` on its own. A shared codec bug cannot hide itself.
- Device choice is an enum at the edge (`AnyDevice { Phone(IdeviceDevice), Sim(SimDevice) }`), no `dyn` boxing of async traits.
- Fuzz targets live in `fuzz/` (cargo-fuzz, outside workspace members). Criterion benches live in `tidy-core/benches`.

---

## 2. Data shape

### 2.1 Branded primitives

```rust
// tidy-core/src/id.rs  (all: Clone, Eq, Hash, Ord; constructors parse, fields private)
pub struct Udid(Arc<str>);          // 40 hex, or 8-hex "-" 16-hex. Parsed at the lockdown/usbmuxd boundary
pub struct BundleId(Arc<str>);      // CFBundleIdentifier
pub struct DisplayId(Arc<str>);     // displayIdentifier, else bundleIdentifier (P7)
pub struct FolderKey(NonZeroU32);   // session-local; device has no folder id (P35)
pub struct PageKey(NonZeroU32);     // session-local; device has no page id in a read (spec §2.1)
pub struct AnonId([u8; 16]);        // item with no id: hash(canonical raw dict) + occurrence
pub enum ItemId { Display(DisplayId), Folder(FolderKey), Anon(AnonId) }

pub struct PageIndex(u8);           // 0-based position, < Grid::max_pages
pub struct DockSlot(u8);            // < Grid::dock_slots
pub struct Cell(u8);                // < cols*rows; cols*rows <= 32, so a page fits in a u32 mask
pub struct Fingerprint([u8; 32]);   // SHA-256 of canonical layout (section 6)
pub struct PlanHash([u8; 32]);      // SHA-256 of (udid, source fingerprint, canonical target, pins, flags)
pub struct BackupId(Arc<str>);      // "<utc yyyymmddThhmmssZ>-<fingerprint 8 hex>"
pub struct ProposalId(PlanHash);    // content-addressed: same ops on same base = same id
pub struct RequestId(Uuid);         // one approval request
pub struct PageUuid(Uuid);          // listUniqueIdentifiers entry, uppercase on the wire
```

### 2.2 Raw layer: what the phone sent

```rust
/// The exact bytes of one reply, plus their parse. Backups store `bytes`, never a re-encode.
pub struct RawReply { bytes: Bytes, value: plist::Value }
impl RawReply { pub fn parse(bytes: Bytes) -> Result<Self, RawError>; }

/// One item dictionary, immutable and shared. Key order is the read's order.
pub struct RawDict(Arc<plist::Dictionary>);   // [inf] plist::Dictionary keeps insertion order (IndexMap); OQ22
```

Date truncation (P33). Decision: tidy never calls `SpringBoardServicesClient::get_icon_state`. It connects with `SpringBoardServicesClient::connect`/`connect_rsd` (handles lockdown, TLS, RSD check-in), then uses the public field `client.idevice` with `send_raw` and `read_raw` and its own framing (4-byte big-endian length + XML plist, spec §1.2). Reason: `get_icon_state` runs `truncate_dates_to_seconds` and `read_plist_value` has no size cap (spec §10.3). Own framing gives exact bytes for backups and a length cap (default 64 MiB `[inf]`, OQ21).

```rust
// tidy-device/src/frame.rs
pub fn frame_xml(v: &plist::Value) -> Result<Vec<u8>, FrameError>;                 // len BE u32 + XML
pub async fn read_frame(dev: &mut idevice::Idevice, cap: u32, t: Duration) -> Result<Bytes, FrameError>;
```

Writes use the same framing. The wire encoder sets every `Date` to whole seconds before XML output, on purpose and in one place (`wire::normalize_dates`). Reason: `idevice` says devices reject high-precision dates; pymobiledevice3's XML writer emits whole seconds too `[inf]`. Flag `wire.date_precision = "seconds" | "as_read"` until OQ3 is answered.

### 2.3 Typed layer: what the editor edits

Item typing follows the IS classification order (spec §3.1) with P37/P38 fixes. Container rules live in the types:

```rust
// Page tiles. Widgets and unknown multi-cell things only here.
pub enum Tile { Icon(Icon), Folder(Folder), Widget(Widget), Opaque(Opaque) }
// Dock tiles. No widgets (spec §3.9). Folders allowed [inf] (OQ10).
pub enum DockTile { Icon(Icon), Folder(Folder) }
// Folder children: 1x1 icons only, no folders, no widgets (spec §3.8).
pub struct FolderPage(NonEmptyVec<Icon>);

pub struct Icon { id: ItemId, kind: IconKind, raw: RawDict }
pub enum IconKind {
    App { bundle: BundleId },                  // displayIdentifier == bundleIdentifier, or only bundleIdentifier
    Offloaded,                                 // displayIdentifier, no bundleIdentifier (P9, C8: key on shape)
    WebClip,                                   // has webClipURL (P10)
    WebApp { owner: BundleId },                // bundle != display; owner == com.apple.mobilesafari => Safari web app (P8)
    Unknown,                                   // 1x1, unrecognised shape, movable, never edited
}
pub struct Widget { id: DisplayId, size: WidgetSize, body: WidgetBody, raw: RawDict }
pub enum WidgetSize { Small, Medium, Large, ExtraLarge }          // unknown gridSize => Opaque, not Widget
pub enum WidgetBody {
    Single { unique: Option<Arc<str>>, selected: Option<Arc<str>> }, // P12, P26
    Stack  { elements: Arc<[RawDict]>, selected: Option<Arc<str>> }, // P13, P14
}
/// elementType set (P37), unknown gridSize, or other widget-like shape we cannot size.
pub struct Opaque { id: ItemId, footprint: Option<Shape>, raw: RawDict }

pub struct Folder { key: FolderKey, name: FolderName, pages: Vec<FolderPage>, rest: RawDict }
pub enum FolderName { Default { default_display_name: Option<Arc<str>> }, Custom(Arc<str>) }  // P36
// `rest` = folder dict minus iconLists, listType, iconType, displayName. Encoder puts them back in the read's key order.

pub struct Page { key: PageKey, tiles: Vec<Tile>, pins: Pins, lock: Option<PageLock> }
pub enum PageLock { UnknownFootprint(ItemId), DoesNotFitModel }   // page shown, not editable
pub struct Pins(SmallVec<[(ItemId, Cell); 4]>);                    // never from a read (P18)

pub struct Layout {                   // fields private
    grid: Arc<Grid>,
    dock: Arc<Vec<DockTile>>,
    pages: Vec<Arc<Page>>,            // structural sharing: an edit copies one page
    read_only: Option<ReadOnly>,      // e.g. GridMismatch: device dock > grid.dock_slots
}

pub struct Grid {
    pub cols: u8, pub rows: u8,              // default 4 x 6 (spec §4)
    pub dock_slots: u8,                      // default 4
    pub folder_page_slots: u8,               // default 9, unverified (OQ10)
    pub max_pages: u8,                       // 15 (C9)
    pub source: GridSource,                  // Defaults (sim, demo) | Metrics(RawDict)
}
pub enum Shape { S1x1, W2x2, W4x2, W4x4 }    // footprint in cells
```

Illegal states and where they die:

| Illegal state | Killed by |
| --- | --- |
| Widget in dock or folder; folder in folder | Types (`DockTile`, `FolderPage`) |
| Empty folder page | `NonEmptyVec` |
| Empty page | `Layout::new` drops it; edit ops remove a page when its last tile leaves; a new page exists only as a drop target that receives a tile |
| Dock over `dock_slots`, pages over `max_pages`, page that does not fit 2-D, folder page over `folder_page_slots`, duplicate `ItemId`, pin on a non-pinnable item, two pins on one cell | `Layout::new(grid, dock, pages) -> Result<Layout, LayoutError>`, the only constructor. Every edit returns a new `Layout` through it |
| Editing a page we cannot size | `Page::lock`; edit ops on a locked page return `EditError::Locked` |
| Writing to an unknown phone | `Snapshot::udid: Udid` is not optional; a read without a UDID cannot make a `Snapshot` (P28) |

Decode is lenient: device reality never fails decode. A page that breaks our model gets a `PageLock`; a dock over the limit sets `read_only`. Validation then refuses writes that touch them. Reason: the phone's real state outranks our model of it.

### 2.4 Pass-through rule (P6, P12, spec §7)

Encode rebuilds an item only for the transforms in spec §7.2. All other items go out as `raw` unchanged (`Arc` clone, same `plist::Value`). Folders are rebuilt by walking the original folder dict keys in order, replacing `iconLists`/`displayName`, dropping `iconType: "folder"`, adding `listType: "folder"` (P5). Any other `iconType` value is kept in the model and the write is refused (`KeepRule::FolderIconType`): the phone's handling of it is not known. New keys go at the end. Byte-for-byte at plist-value level is the contract (spec §7.1). Byte-for-byte on the whole wire is not possible, because the payload is a new dictionary.

### 2.5 Identity across reads

- `ItemId::Display` is stable across reads by definition.
- Duplicate display ids in one read (should not happen `[inf]`) get `Anon` ids with an occurrence index and a `DecodeNote::DuplicateId`.
- `FolderKey` and `PageKey` are assigned at decode by matching against the previous `Layout` of the same UDID: folders by (same name, max member Jaccard), then by member Jaccard >= 0.5, else new key; pages by max member overlap. Greedy, sorted by score, deterministic. Reason: annotations and the change list must survive an apply-and-reread.

- Matching needs member overlap. Two empty member sets do not match by overlap: an empty folder reuses a key only by name, and a page with no modeled item (only entries decode drops) only when its raw items are the same. When either side has more than 512 folders or pages, none of that kind reuses a key: scoring only some could hide a tie.
- One `Session` per phone owns the only key allocator (crate-private `KeyAlloc`), the base (the last `Layout` read from the phone), the draft and its undo stack. Reads and the edits that make a page or a folder go through it, so a key is handed out once per session. Undo does not rewind the allocator. A re-read matches against the base, never the draft: the phone does not hold edits that were not written, and matching an unchanged phone against a draft with two pages swapped would swap their notes. Only the readback after an apply matches against the draft that was written. A key that undo, an edit or a re-read removed never comes back on other content. The allocator never repeats a key: past `u32::MAX` of one kind, reads and edits that need one fail with `KeysExhausted`.
- A read commits only on success. Decode runs on a copy of the allocator, and the session keeps the copy only on `Ok`, so a rejected or failed read changes nothing, key counters included.
- The readback after an apply takes the draft's keys only with a `TargetHeld` proof from `Session::compare_readback`. The proof binds the exact inputs of that match: the SHA-256 of the reply bytes, the grid, a per-session id, and the draft revision. The revision goes up on every edit, undo, redo and look at the phone (every read, every readback compare whatever its verdict, every `readback_after_apply`), and never goes down, so a proof never fits another reply, another session, another draft or a phone seen since. Only the proof of the last look can apply. That includes a draft that an undo and the same edit again made equal to the matched one: its new page has a new key. A look the session is never handed counts too (review round 8): the session shares the phone's `Looks` (`Device::looks`, one record per phone in the process), where the device records every answer in one place, `exchange`, before the request goes out and again with a whole reply. An error envelope, a transport error or timeout once the request went out, or any other reply voids every earlier proof. `compare_readback` judges only the reply of the last answer (`DecodeError::NotTheLastLook` otherwise), and its proof binds that answer's number; `readback_after_apply` takes it only while that answer is still the last. The comparator itself is crate-private: no reply is judged outside a session.

```rust
pub struct Session { /* keys: KeyAlloc, history: undo + redo stacks of Layout */ }
impl Session {
    pub fn read(reply: &RawReply, grid: Arc<Grid>, looks: &Looks)
        -> Result<(Session, Vec<DecodeNote>), DecodeError>;   // Err only for a non-icon-state reply;
                                                              // looks: the phone's, Device::looks
    pub fn reread(&mut self, reply: &RawReply, grid: Arc<Grid>)
        -> Result<Vec<DecodeNote>, DecodeError>;   // prev = base; drops the draft, undo and redo
    pub fn compare_readback(&mut self, reply: &RawReply, grid: Arc<Grid>, before: &RawReply,
                            used: &WriteFacts, p: &ReadbackPolicy)
        -> Result<Verdict, DecodeError>;           // compare(reply, draft, before); a Match holds
                                                   // the TargetHeld proof for this reply and draft;
                                                   // NotTheLastLook unless reply is the last answer
    pub fn readback_after_apply(&mut self, reply: &RawReply, grid: Arc<Grid>, held: &TargetHeld)
        -> Result<Vec<DecodeNote>, DecodeError>;   // keys from the draft by position; NotVerified
                                                   // unless held fits reply, grid, session, revision
                                                   // and the reply is still the last answer
    pub fn base(&self) -> &Layout;                 // last read
    pub fn layout(&self) -> &Layout;               // draft
}
pub struct Snapshot { pub udid: Udid, pub device: DeviceInfo, pub read_at: UnixMillis,
                      pub reply: RawReply, pub layout: Layout, pub fingerprint: Fingerprint }
```

---

## 3. Change list

```rust
pub enum Container { Dock, Page(PageKey), Folder { key: FolderKey, page: u8 } }
pub struct Place { pub container: Container, pub index: u8 }

pub enum Change {
    Moved        { item: ItemId, from: Place, to: Place },      // container changed
    Reordered    { item: ItemId, within: Container, from: u8, to: u8 },
    ToLibrary    { item: ItemId, from: Place },                 // app leaves screen, enters `ignored`
    FromLibrary  { item: ItemId, to: Place },                   // app from App Library
    Removed      { item: ItemId, from: Place },                 // widget; web clips refused (C2)
    FolderCreated  { key: FolderKey, name: FolderName, at: Place },
    FolderRenamed  { key: FolderKey, from: FolderName, to: FolderName },
    FolderDissolved{ key: FolderKey, from: Place },
    PageCount    { from: u8, to: u8 },
    Pinned       { item: ItemId, page: PageKey, cell: Cell },
    Unpinned     { item: ItemId, page: PageKey, cell: Cell },
}
pub struct ChangeSet { changes: Vec<Change> }   // sorted: dock, pages in order, folders; stable
pub fn diff(before: &Layout, after: &Layout) -> ChangeSet;
pub fn replay(before: &Layout, cs: &ChangeSet, lib: &Library) -> Result<Layout, EditError>;
impl Change { pub fn describe(&self, names: &Names) -> String }   // "Move Maps from page 2 to the dock, slot 3"
```

Algorithm, O(n log n), n = icons + tiles + folder children:

1. Index both layouts: `HashMap<ItemId, Place>` (one pass each). Pages with `Arc::ptr_eq` on both sides are skipped.
2. Ids in both, container differs: `Moved`.
3. Ids in both, same container: take their before-indices in after-order, compute the longest increasing subsequence (patience sort). Items on the LIS stayed. The rest are `Reordered`. Reason: inserting one icon shifts every later index; LIS reports only what the user actually moved.
4. Ids only in `before`: app or offloaded => `ToLibrary`; widget => `Removed`; web clip/web app => `Removed` (validation refuses it); folder => `FolderDissolved`.
5. Ids only in `after`: app => `FromLibrary`; folder => `FolderCreated`.
6. Same `FolderKey`, different name: `FolderRenamed`. Page count differs: one `PageCount`.

Moves vs remove+add: identity decides. An item with the same `ItemId` on both sides is a move, always. Remove+add happens only when an id truly appears or disappears. Folders get identity from `FolderKey`, which edit ops preserve.

`replay` applies removals, then inserts every moved/added item at its final index in ascending order per container. Property: `canon(replay(a, diff(a, b))) == canon(b)` (section 13).

**As built in PR 4** (`crates/tidy-core/src/change/`). Where the code differs from the sketch above:

- `replay` is not "apply a change list". It is a strict three-way merge: `replay(base, draft, fresh) -> Result<Replayed, ReplayRefused>`, with `Replayed { layout, conflicts }`. `base` is the read the draft started from, `fresh` a new read. `Err` when any of the three is view-only (`ReplayRefused::{Fresh, Draft, Base}`, checked in that order): a view-only layout can hold what no part models (an unknown top-level key, a dock entry no dock type holds), so a merge could drop it without a word. Per-change replay (pre- and postconditions per change, a retry loop, greedy limit trimming) was tried and dropped: three review rounds found a new hole per case.
- **Parts.** The page list (which pages, in order), the dock, each page by key (tiles, pins, lock), each folder by key (name, dictionary, key order, pages). The dock and a page hold each of their folders whole (name, dictionary, key order, pages), not by key: a read can give a folder the phone made again under the same name the old folder's key. A change inside a folder changes its dock or page too. A part is user-changed when `draft` differs from `base` there, phone-changed when `fresh` does. Versions compare exactly: ids, kinds, dictionaries and a locked page's raw entries, with key order and value types, except `iconModDate` at any depth (`raw::same_repr` with `Volatile::Skipped`). Decode reuses an earlier page or dock only under the same compare with every key counted (`Volatile::Counted`): a write must send the bytes the phone sent. Only the readback ignores key order. A missing part is a version too.
- **Rules.** A part both sides changed is a conflict (`BothChanged(part)`). A part carries a folder the user moved into it or out of it, and the part is a conflict when the phone changed that folder (`BothChanged(folder)`). A page locked in `fresh`, and a folder on it, is a conflict when the user changed it (`Locked(page)`). When the phone changed anything, a user-changed part that holds an item with an anonymous id, or an identity (kind plus display id, else kind plus content hash) that shows more than once in any of the three reads, is a conflict too (`Ambiguous(part)`). The same holds for the icons of a folder the part carries. A folder whose key the re-read kept for other icons differs in its pages, so it and its dock or page are phone-changed. A folder and the dock or page that holds it in any of the three layouts come from one side: a conflict in one is a conflict in the other. Both sides changing a part to the same version is still a conflict. Another phone grid refuses every edit (`GridChanged`).
- **Result.** Each part comes whole from the draft when only the user changed it, from `fresh` otherwise, put together directly and built through `Layout::new`. Then whole-layout checks: each part of the result is the version chosen for it; item identities are those of `fresh` plus the user's additions minus the user's removals (as counts); no identity shows twice unless `fresh` shows it twice; every page locked in `fresh` is in the result equal to its `fresh` version, folders included. Conflicting parts are left as the phone has them when the checks still hold; otherwise no edit is kept and every change is a conflict (`Unmergeable` where it has no part reason).
- **Conflicts.** Every user-changed part that is a conflict, or that the result does not have as the draft has it, gives a conflict. A conflict names a change of `diff(base, draft)` that touches the part (a move touches both of its parts, and a change inside a folder touches the folder's dock or page), so `describe` can show it (`Lost::Change`). When no change touches the part, the conflict names the part (`Lost::Part`), for example the page order. The cost: an edit next to any phone change on the same page or dock, or inside a folder on it, is not kept.
- `diff` reports an item with one id on both sides and other content (kind, or dictionary apart from `iconModDate` at any depth) as `Change::Edited`. The edit API allows it: an app goes to the App Library and an icon with its id and other data comes back. A folder with one key on both sides and another dictionary (apart from name and icons) or key order (apart from `iconModDate`) is `Change::FolderEdited`. A page with one key on both sides and another lock, or other raw entries where decode does not model it (`Page::exact`, compared as `replay` compares it, through `Page::same_untiled`), is `Change::PageEdited`. A dock with other such raw entries (`Layout::dock_exact`, through `Layout::same_untiled_dock`, the same predicate) is `Change::DockEdited`, and `replay` compares the dock's raw entries too. A folder keeps no raw entries of its own: an entry in it that decode does not model locks its page or makes the dock view-only, so it is in that page's or the dock's raw entries. No edit op makes any of these.
- An anonymous id hashes the item dictionary without `iconModDate`, so the phone rewriting it keeps the id.
- `ChangeSet` is made only by `diff`. There is no `from_changes` and no `Library`: the draft layout holds every item the user brought in.
- `Change::Moved`, `Reordered`, `Removed` and `Added` carry the item's `kind`. `ToLibrary` and `FromLibrary` are always apps.
- New changes: `Added` (an item that is not an app came in), `PageAdded { key, index }`. `PageCount` stays as a summary.
- `Names::for_layouts(before, after)` gives page numbers and folder names to `describe`. All text from the phone is quoted and escaped (G17), see `UNTRUSTED_NOTICE`. A name longer than 64 code points is cut between two grapheme clusters (UAX #29, `unicode-segmentation`), so a mark, a joiner, an Indic conjunct or a flag is never split.
- Folder pages have no identity, only a position. `diff` keeps an icon in place only if one page rule (an emptied page is dropped unless an arriving icon is bound for it) gives it the page it has in `after`.
- `Session::reread_keeping_edits(reply, grid) -> (notes, conflicts)` is `replay(old base, draft, new read)`, with the result as one undo step. A reply with the base's bytes and grid is the base: nothing changes. A decode of it could give two pages with the same raw items new keys.
- A `Place` index, a folder page, and the positions and counts in a `Change` are `usize`, so a view-only page with more than 255 entries gets exact positions. A container with more than `MAX_PLACES` (256) entries, or a folder with more pages, makes the layout view-only (`ReadOnly::TooLarge`, G3), and `Layout::new` refuses it (`LayoutError::TooManyEntries`). Nothing is cut to fit.
- A read or an edit that fails hands out no key: the session decodes with a copy of its allocator and keeps the copy only on success.
- `diff` does not express a change of page order. Edit ops never reorder pages.

---

## 4. Validation

Two levels. Structural limits are already in `Layout::new` (section 2.3), so any `Layout` that exists passes them. `validate` adds the checks that need the device context.

```rust
pub struct WriteContext<'a> {
    pub source: &'a Snapshot,          // the read the plan was made from
    pub inventory: &'a Inventory,      // fresh, ShowPlaceholders (P3, P4)
    pub pins: &'a PinBook,             // pins tidy wrote earlier, per UDID (spec §6)
    pub flags: &'a WireFlags,          // C1-C9 switches (section 11)
}
pub fn validate(target: &Layout, cx: &WriteContext) -> Result<Validated, Rejection>;
pub struct Validated { target: Layout, warnings: Vec<Warning>, plan_hash: PlanHash, inv_stamp: InventoryStamp }  // private ctor
pub struct Rejection(Vec<Violation>);
```

| Violation (blocks the write) | Rule | Pitfall |
| --- | --- | --- |
| `ReadOnly`, `PageLocked(PageKey)` touched | Locked page/layout must equal source | P37, decode leniency |
| `WebItemRemoved(DisplayId)` | Every web clip and web app in `source` is still on screen | P10, C2 |
| `HelperPlaced(BundleId)` | No app on screen is hidden (`SBAppTags` has `hidden`) or on the helper list | P11 |
| `NotInstalled(BundleId)` | Every app on screen, new or not, is in the fresh inventory | P4 |
| `DuplicateId(DisplayId)` | No id is an item twice, even when the source read repeats it | §2.5 |
| `NotKept { item, rule }` | Every item is in the form SpringBoard keeps unchanged: rules K1 to K7 of `selfcheck::Keep`, which the payload self-check applies to the whole wire state | P4, P5, P7, P10 to P12, P15 to P17 |
| `WidgetCreated(DisplayId)` | Widgets only move or leave; never appear | P6 |
| `PinNotPinnable(ItemId)` | Pins only on apps, offloaded apps and web clips | spec §6, OQ15 |
| `PinGridUnsupported` | Pins only when grid is 4 x 6 | spec §6 (RJ gate) |
| `TooManyPages`, `DockFull`, `PageOverflow` | Rechecked against the fresh `Grid` (metrics may differ from the session's) | P15, P16 |

| Warning (shown in the change list, does not block) | Pitfall |
| --- | --- |
| `GapsMayClose { pages }`: every page without a still-valid pin record | P18 |
| `HiddenPagesShown`: always | P20 |
| `StackSelectionMayReset { stacks }` | P14 |
| `PinsUnverifiable` | spec §8.4 |
| `GridFromDefaults` | spec §4 |

The fresh grid of a write to a phone comes from `Device::read_grid`: a fresh `getHomeScreenIconMetrics` read, parsed by `Grid::from_metrics` (module `metrics`). The parser takes only the shape it knows: five required integer keys (`homeScreenIconColumns`, `homeScreenIconRows`, `homeScreenIconDockMaxCount`, `homeScreenIconFolderColumns`, `homeScreenIconFolderRows`), two optional page keys and four optional size keys. It refuses a missing required key, a count that is not an integer, a value of zero or less, more than 32 cells or dock items, more than 15 pages, and any key it does not know, with a typed `MetricsError`. It never fills in a number. When the read fails, the write is refused with the read's error (a reply that is not a dictionary is `DeviceError::Protocol` on a phone); when the parse fails, with `DeviceError::Metrics`. It never falls back to `Grid::default()`. An unknown key may be private, so the error counts unknown keys and holds none of their text. The parser's limits (columns, rows, dock count, folder page size, folder page count, page count) are each held by validation and by the wire self-check; the four size keys are checked and ignored, since a write holds no size. `GridSource::Defaults` and the `GridFromDefaults` warning are for the sim and the demo only. No real metrics reply has been seen (open question 9): the real-phone probe prints the known key names a phone sends and a count of the others, so an unknown key shows up as a count to look into by hand.

`Validated` is the only input `build_payload` takes. A UI-time validation uses the session inventory. The engine validates again at write time with a fresh inventory and grid (P4). The `PlanHash` must not change between the two, or the apply aborts with `PlanChanged`.

---

## 5. Write payload

```rust
pub struct WirePayload {            // private fields, built only here
    value: plist::Value,            // {buttonBar, iconLists, ignored[, listUniqueIdentifiers, listMetadata]}
    xml: Bytes,                     // framed body, dates normalized
    hash: [u8; 32],
    ignored: Vec<BundleId>,         // kept for the readback classifier
    inventory: InventoryStamp,      // which inventory read built `ignored`
}
pub fn build_payload(v: &Validated, inv: &Inventory, pins: &PinBook, flags: &WireFlags,
                     next_page_id: &mut dyn FnMut() -> PageUuid) -> Result<WirePayload, PayloadError>;
```

Steps:

1. Encode dock and pages. Each tile goes through `encode_tile`:
   - unchanged raw for apps, web clips, web apps, stacks, opaque (P6, P13);
   - folder: rebuild per section 2.4 (P5);
   - single widget with `unique == None` and `selected == Some(s)`: add `uniqueIdentifier = s` (P12);
   - `FromLibrary` app: `{bundleIdentifier, displayIdentifier}`; if inventory says `IsDemotedApp`: `{displayIdentifier}` only (P9). A downloading placeholder uses the two-key form (spec §3.3).
2. A page with pins is emitted in screen order from `place_page` (P19). Other pages are already in screen order.
3. `ignored = sorted(home_eligible(inventory) − on_screen_app_ids(target))`.
   - `home_eligible` = `ApplicationType ∈ {User, System}`, placeholders included (P2, P3). Hidden apps in or out per C1 flag (default in).
   - `on_screen_app_ids` = `displayIdentifier`-first ids of `App` and `Offloaded` icons in dock, pages and folder pages. Web clips, web apps and widgets add nothing (spec §5.2).
4. Overlap check: `ignored ∩ on_screen = ∅`, else `PayloadError::Overlap` (IS refuses; never silently drop).
5. Pins: if any page has pins, `listUniqueIdentifiers` = one fresh uppercase `PageUuid` per page; `listMetadata` only for pinned pages with `fixedLocations`, `fixedLocationsGridColumns: 4`, `fixedLocationsGridRows: 6` (spec §5.1). Cells the phone keeps are a documented limit (PR 11 rounds 5 and 7, finding 1; user decision 2026-12-01): on a profile that keeps gaps, a page sent without pins whose icons and order equal an old page keeps that page's old cells (pinned or not); the three iOS profiles compact it. A read shows neither pins nor gaps (P18), so tidy sends only the draft's pins, and the readback cannot see cells. Writes do not pin every item: that changes how the phone reflows after an app delete (untested). Obligation for the editor and the apply UI: on a page sent without pins whose icons and order equal a page the phone held, the app must not claim exact cells.
6. Serialize to XML, normalize dates, frame. Hash the bytes.

Inventory read (P34). `idevice::get_apps` cannot send `ShowPlaceholders`. Decision: send a raw Installation Proxy `Lookup` through `InstallationProxyClient.idevice` with our framing and `ClientOptions {ApplicationType: "Any", ShowPlaceholders: true, ReturnAttributes: [CFBundleIdentifier, CFBundleDisplayName, CFBundleName, ApplicationType, SBAppTags, IsDemotedApp, IsPlaceholder]}` (spec §5.2). `browse(Some(options))` is the fallback if OQ8 shows it honours the options.

```rust
pub struct Inventory { apps: HashMap<BundleId, InstalledApp>, stamp: InventoryStamp }
pub struct InstalledApp { pub bundle: BundleId, pub name: Arc<str>, pub kind: AppType,
                          pub hidden: bool, pub offloaded: bool, pub placeholder: bool }
pub enum AppType { User, System, Other(Arc<str>) }   // Other never enters `ignored`
pub fn decode_inventory(r: &RawInventory, helpers: &HelperList) -> Result<Inventory, DecodeError>;
```

Restore is the same function with `target = decode(backup.reply)`, fresh inventory, backup pins. One write path, one set of checks.

---

## 6. Readback comparator

Exact by default, tolerance by named transform. `compare` compares raw trees, never a model of them.

```rust
pub(crate) fn compare(read: &RawReply, expect: &Layout, before: &RawReply, used: &WriteFacts,
                      p: ReadbackPolicy, held: &TargetHeld) -> Verdict;  // only through
                                                  // Session::compare_readback
pub enum Verdict {
    Match { tolerated: Vec<Tolerance>, unverified: Vec<Unverifiable>,
            held: TargetHeld },                   // every Match carries its proof
    Unchanged,                                    // read == before: the write did not land
    Inconclusive { tolerated: Vec<Tolerance>, reason: Unproven },  // keep polling
    Mismatch(Vec<Mismatch>),
}
pub enum Unproven {
    BeforeToo,            // G9: before is also within the tolerances
    WidgetsMoved,         // P25: equal only once widgets move on their page
    AmbiguousWidgets,     // a widget pairing is a guess
}
pub enum Tolerance {                                               // one per named transform
    WidgetsReflowed { page: PageIndex, ids: Vec<DisplayId> },     // P25, never in a Match
    WebClipsAdded(Vec<DisplayId>),                                 // P25, G8
    SingleWidgetIdMissing(Vec<DisplayId>),                         // P26, P12
    AppInstalledDuringWrite(Vec<BundleId>),                        // C7, narrow
    StackSelectionReset(Vec<DisplayId>),                           // P14
    EmptyPagesDropped(usize),                                      // P17
}
pub enum Unverifiable { Pins, HiddenPages, StackSelection }        // spec §8.4
pub enum Site { TopLevel, Grid, Dock, Page(usize), PageCount { expected: usize, actual: usize } }
pub struct Mismatch { pub at: Site, pub expected: Vec<CanonKey>, pub actual: Vec<CanonKey>, pub hint: Option<PitfallHint> }
pub enum PitfallHint {
    LibraryAppsAppended,   // apps from `used.ignored` or unlisted apps at the end: P1-P4 signature
    FolderVanished,        // P5
    WebItemReturned,       // P10
    HelperDropped,         // P11
    PagesTruncated,        // P15
    GapsClosedOnPinnedPage,// P19
}

pub fn canon(l: &Layout) -> Canon;                // keys pages and folders across reads (G5), names
pub fn fingerprint(c: &Canon) -> Fingerprint;     // mismatch content; never decides a match
```

The trees:

- `read` and `before` are the replies as the phone sent them. A `RawReply` is a binary plist only (`bplist00`): the real-phone probe showed SpringBoard replies in binary, and XML parsing is not one-to-one (the `plist` XML reader drops a CDATA section, `A<![CDATA[C]]>B` reads as `AB`, and folds a leap second, `23:59:60Z`, into the next instant). XML is a typed error (`RawError::NotBinary`). A binary date is accepted only in the one f64 form `plist` writes back for it, so two different dates never parse to one value. The check goes f64 → `SystemTime` → f64, so it depends on the step of `SystemTime`: 1 ns on macOS, 100 ns on Windows. Near 7.5e8 s an f64 steps about 119 ns, so on Windows many real phone dates with a fraction do not survive the trip and are refused (`RawError::NonCanonicalDate`). That refusal is safe and acceptable: tidy ships for macOS only. Tests that build fractional dates either use steps of 1/128 s, which survive on every platform, or compute the expected outcome from the platform's step (`tests/common/dates.rs`). A 4-byte binary real that is a NaN is refused (`RawError::FloatNan`): `plist` widens it to 8 bytes, which is exact for every other value, but the widening quiets a NaN, so two NaNs read as one. An 8-byte real reads bit for bit. lockdown and usbmuxd speak XML by protocol, and the Installation Proxy reply format is not measured: those go through `RawMessage`, which reads binary by the same rules or UTF-8 XML. Before `plist` reads XML, one allowlist validator walks the events of the tokenizer `plist` uses (quick-xml at the same pinned version and configuration) and accepts only this grammar: an optional `<?xml version="1.0"?>` declaration (encoding UTF-8 if named) and the standard plist DOCTYPE; one root `<plist>` with no attribute but `version="1.0"`; unprefixed plist DTD elements without attributes (`dict` of alternating `key` and value, `array`, `string`, `integer`, `real`, `date`, `data`, `true`, `false`) in valid nesting, with no nested `<plist>`; text only inside scalars and XML whitespace between elements; in `key` and `string` the five predefined entities and character references, no reference anywhere else; `integer` as `-?[0-9]+`; `real` as `-?[0-9]+(.[0-9]+)?([eE][-+]?[0-9]+)?`, finite, zero only when written as zero, and otherwise the shortest decimal that reads back as its f64 (a real reads as the nearest f64, so `0.1` and `0.10000000000000001` would read as one value; the second is refused, and so is the 17-digit `%.17g` form; no message field tidy reads is a real); `date` as `YYYY-MM-DDTHH:MM:SS[.1-9 digits](Z|±HH:MM)` with seconds under 60 and a fraction `SystemTime` keeps (`RawError::XmlDate`); `true` and `false` empty. Everything else is refused: CDATA (`RawError::XmlCdata`), comments and processing instructions anywhere, prefixes, other attributes, unknown entities, another DOCTYPE (`RawError::XmlForm`). The `plist` reader drops or ignores each of those, so a leap second, `A&foo;B` or a prefixed `<p:date>` would read as another value. A property test generates documents of this grammar: each reads as exactly its contents, reads the same after the `plist` XML writer, and two documents read as one value only when their decoded contents are equal. A `RawMessage` can never become a `RawReply`, so decode, compare, the session and backups see binary only.
- The target is the tree the write sends for `expect` (§5, §2.4), in the top-level form of the read `expect` came from: the list form `[dock, page, ...]`, or the dictionary form `{buttonBar, iconLists[, ignored]}` with `ignored` as the payload sends it (sorted). Items, widgets, stacks and opaque tiles are their raw dictionaries. A folder is rebuilt per §2.4. A container decode does not fully model (a bare string, a widget-like entry in a folder or the dock, an empty or malformed folder page) is its raw entries. A layout whose top level decode does not model (G3) is read-only, and its target is the whole reply. Pinned pages list tiles in screen order (P19). Empty pages are left out (P17). The P12 widget id fill is the payload builder's (PR 6): until then the target holds the widget as read, and a read with the filled id matches through `SingleWidgetIdMissing`.

Equality: every key, every value, the order of every list and the top-level shape (list or dictionary form, which top-level keys are present) must be equal. Only two things are normalized away: the volatile field `iconModDate` (by key, with a value of any type, at any depth) and the order of keys in a dictionary. Every other date compares exactly, to the nanosecond: the only date field a real-phone read showed is `iconModDate`, so a wider filter would only hide changes (an `elementType` date, say, that turns an app opaque). If the payload builder (PR 6) cuts `iconModDate` to whole seconds, the filter still covers it. Reals compare by bit pattern, and two value types never match.

Order of the checks:

1. `read` equals the target: `Match`, no tolerance.
2. `read` equals `before`: `Unchanged` (G9). Before every tolerance.
3. Before any transform, place every non-empty page of the untransformed `read` and of the target with tidy's placement model (first fit, §12). Every widget-like entry of the read (a widget, a stack or an opaque tile) must sit at the cell of the target's widget-like entry of the same rank on that page. Record each page where one does not, or where a cell cannot be established (an entry with no footprint, such as a bare string or an unsized opaque tile; a page that does not place, widget or not; another count of widget-like entries). Every non-empty page is placed, also one without a widget: a stray that overflows a full page of icons pushes an icon to the next page on the phone, so removing the stray proves nothing. Such a page gives `Inconclusive`, not `Mismatch`: the grid is inferred, and the read may fit the phone's real grid.
4. Apply the named transforms to `read`, each only where its precondition holds exactly, then compare exactly again. Equal, and step 3 recorded no page: `Match` with the transforms listed, unless `before` is also equal to the target under the same transforms (G9): then `Inconclusive { reason: BeforeToo }`.
5. Equal only once `WidgetsReflowed` moves widgets on their page, or equal with a page recorded in step 3: `Inconclusive { reason: WidgetsMoved }`, never `Match`. A stray removed before a widget moved that widget on the phone, so the lists compare equal while the screen differs. Step 3 runs on the read as sent, so no transform, in any order, can hide the move. Where SpringBoard puts a widget is inferred, not measured, and the real phone probed has no widgets. This holds also when other transforms applied with it.
6. Equal only if an ambiguous widget pairing is guessed: `Inconclusive { reason: AmbiguousWidgets }`, never `Match`.
7. Anything else: `Mismatch`, per site (top level, dock, page count, page), with a `PitfallHint` where the signature is known.

A tree whose top level is not a non-empty list of lists, or a dictionary with a list `buttonBar` and a list of lists `iconLists`, takes no transform. The dock, folders, the dictionary form's other keys and every unmodeled entry are only ever compared exactly: no transform touches them. So no transform adds or removes an entry of a folder page, also one that holds a widget. `EmptyPagesDropped` removes whole pages, never an entry of a page, and step 3 pairs pages after the empty ones are left out. `SingleWidgetIdMissing` and `StackSelectionReset` change only id fields, never a size. Only the stray transforms remove an entry from a page, and step 3 covers them.

The id census counts every string of a whole tree: every string value and every dictionary key, at any depth, in opaque tiles, stacks, folders and unknown dictionaries too. It skips `iconModDate` and all it holds, as every judgement does (`raw::visible`): only the write path and decode's "same bytes" check keep that field.

Named transforms, in the order they run, each on the read:

| Transform | Pitfall | Precondition (all must hold) | Effect |
| --- | --- | --- | --- |
| `EmptyPagesDropped` | P17 | A page is `[]`. | The page is removed. |
| `WebClipsAdded` | P25, G8 | Read and target have the same page count. A page entry (never the dock, never a folder) is a web clip: `displayIdentifier` and `webClipURL` are non-empty strings, and it has no `bundleIdentifier`. Neither of its ids is in the write's `ignored`. Each of its ids (`displayIdentifier`, `bundleIdentifier`) occurs nowhere else in the read, nowhere in the target and nowhere in `before` (census). | The entry is removed. |
| `AppInstalledDuringWrite` | C7 | As for a web clip (with no id in `ignored`), for an entry that classifies as an app, whose bundle id is not in the inventory the write used (which includes `ignored`), and the policy is `InstalledDuringWrite`. An offloaded icon never qualifies (G6). | The entry is removed. |
| `SingleWidgetIdMissing` | P26, P12, P14 | A single widget on a page has no exactly equal target widget left on that page. Its display id occurs only inside this entry in the read and only inside one target widget on the same page. Both are equal without `uniqueIdentifier` and `userSelectedElementIdentifier`; each of those is a non-empty string or absent on each side; all present values name one id. | The read widget takes the target's two fields. |
| `StackSelectionReset` | P14 | As for a single widget, for two stacks: equal without `userSelectedElementIdentifier`; it is a string or absent on each side; in the read it is absent or names the `uniqueIdentifier` of one of the stack's elements. | The read stack takes the target's selection. |
| `WidgetsReflowed` | P25 | On one page, the non-widget entries are equal in order, and every read widget pairs with a target widget: exactly (equal widgets are interchangeable), or by one of the two transforms above. | The read's widgets take the target's places. The verdict is at best `Inconclusive` (`WidgetsMoved`). |

Ambiguity: a widget with no exactly equal target widget whose display id occurs more than once in the read or the target makes its pairing a guess. No transform applies to it. If the trees are equal once those widgets lose `uniqueIdentifier` and `userSelectedElementIdentifier` and their order on a page, the verdict is `Inconclusive`; else `Mismatch`.

Rules:
- `Match` is never returned for a read that differs from the target outside the named transforms, nor for one where a widget moved. A mutation property test checks this over generated targets in every shape the phone sends (list and dictionary form; apps with dates, folders of several pages, offloaded icons, web-app-shaped items, web clips, widgets (some sharing a display id), stacks, opaque tiles, bare strings, malformed folders and docks): one random mutation of the read (a leaf value, a key added, removed or given another type, an entry inserted, deleted, moved or swapped in any container, the top-level shape) is never `Match` unless it is exactly one named transform other than `WidgetsReflowed`; widgets moved on a page are `Inconclusive`; changing `iconModDate` alone is `Match`. Compound mutations (one or two that no transform may absorb, plus one or two that one does) are never `Match`, unless the oracle finds that they net out to absorbed changes (an insert and a delete that leave an empty page, say). The oracle places every page itself (first fit on the target's grid: mostly 4 x 6, also 4 x 5, 5 x 6, 3 x 4 and 6 x 5): a read that the transforms make equal must be `Match` when every page of the read and the target places and every widget-like entry keeps its cell, else `Inconclusive`. A fresh stray on a page of icons that fills its grid is generated on purpose (never `Match`). A fresh stray inserted before or among the widgets of a page, and in a folder page (also one that holds a widget; never `Match`), is generated on purpose. The RNG seed is fixed, so every OS explores the same cases. An unparsable `PROPTEST_RNG_SEED` or `PROPTEST_CASES` panics.
- C7 narrowed: an extra app on a page is tolerated only if it was absent from the inventory used to build `ignored` (installed during the write). An extra entry with an id IN `used.ignored` is the P1/P2 bug signature and always fails, whatever its shape (a web-clip lookalike too). Reason: UJ's broad rule would hide exactly the bug tidy exists to prevent. `ReadbackPolicy::strict()` turns C7 off.
- `PitfallHint` costs nothing at runtime and turns a failed real-phone test into a named cause. `[inf]` value; cheap to keep.
- `Session::compare_readback(reply, grid, before_reply, used, p)` first requires `grid` to equal the draft's grid: a draft laid out on one grid proves nothing on another, so any other grid is a `Mismatch` at `Site::Grid`. Decode rejects a degenerate grid (no column, row, dock slot or folder slot, or more than 32 cells) with `DecodeError::BadGrid`, so no session or report is built on one. It judges only the phone's last answer in `Looks` (`NotTheLastLook` otherwise). It gives a `Match` its `TargetHeld` proof: the SHA-256 of the reply bytes, the grid, the session id, the number of that answer, and the revision of this compare, which goes up on every edit, undo, redo and look at the phone (a read or a compare, whatever its verdict) and never goes down. The apply engine (PR 7) passes that `TargetHeld` to `Session::readback_after_apply`, which takes the draft's page and folder keys by position (see §2.5). A reply the proof does not fit is `NotVerified` and takes no key.
- Untested on a phone: whether SpringBoard rewrites any non-date field on a write. If it does, the readback is a false mismatch, which is safe: nothing is ever called verified that is not.

---

## 7. Apply state machine

> **Decision 2026-12-01 (user, binding): no automatic rollback in v1.** The `RollingBack` state and the rollback rows of the table below are superseded. When a write leaves the phone in neither the state before nor the target, the apply ends in `Failed { kind: RecoveryRequired }`, the app shows the difference, and it offers a Restore. A Restore is a separate apply of the backup that a human approves. It runs the whole machine with its own fresh precheck (lock, identity, inventory, a new read), and it refuses when the phone changed since the human saw the difference. Nothing is sent automatically after a write, for any mismatch or pitfall hint: tidy cannot tell its own SpringBoard side effect from a user edit made during the write. Recovery after a crash judges by raw content: the journal keeps the content digest of the state before and of the exact target, `Verified` and `Restored` need the target's content exactly, and `NotApplied` needs the state before over a whole settle window. Grafts G10 and G11 in [core.md](core.md) state the rule.
>
> **Review round 2 (PR 14).** `NotApplied` needs a complete settle window in which every read is the state before, both after a send and in recovery: a mismatch anywhere in the window is `RecoveryRequired(Changed)`, a failed read anywhere leaves the journal open, and a recovery window shorter than `readbacks` keeps the apply pending. The journal intent (`tidy-journal-3`) also keeps the digest of the approved grid (`GridDigest`, equal exactly when the grids are `==`); recovery certifies nothing (`Verified`, `Restored`, `NotApplied`, `PinsUnknown`) from a read on another grid. Another phone after the send is `Failed(DeviceChanged)` with no end line: the first phone's intent stays open. A journal is published whole with its intent (temp file, sync, link), and a journal without a whole, valid intent is corrupt, never empty.
>
> **Review round 3 (PR 14).** One rule decides a settle window, live and in recovery: `tidy_core::judge` (module `settle`). Live, the runner turns each read into a `Seen` with the session (tolerances, G9); in recovery each read becomes a `Seen` by exact content on the approved grid. Then, in order: a mismatch anywhere, or any read on another grid, is `RecoveryRequired(Changed)`; a short window or a failed read anywhere is `RecoveryRequired(Unreadable)`; an `Inconclusive` read is `Failed(Inconclusive)`; a pin-only change in recovery is `PinsUnknown`; every read the state before is `NotApplied`; the state before and then only the target, at least once, is `Verified` (`Restored`); anything else (the target, then the state before) is `Changed`. The journal closes only when the window is complete and every read of it succeeded, also after a mismatch. The live readback reads the whole window after a match too. A success lists the target's limits (`Unverifiable`): the plan carries them (`Session::target_limits`) and the intent keeps them. The pin book keys every entry by grid digest and page signature (`tidy-pins-2`): before a send every target page, pinned or not, is unknown, and a layout is settled only when every entry is known, on its grid, and one of its pages with exactly those pins. On Unix every `begin`, pin book `save` and new key syncs each directory up to the file system's root.

> **Review round 2 (PR 15).** Right before the send, after the backup, the intent and the pin book are durable, the runner checks the look again: the phone gave no answer since the reply the look planned from (its number in `Looks`), and the approved content is still what goes out. Otherwise nothing is sent (`Event::Withheld`, the apply ends `Aborted` with an end line). Evidence comes only from a reply that is still the phone's last answer when it is used: a superseded readback is `Unreadable` and never becomes the session's base, and a superseded read in recovery keeps the journal open. A Restore offer names its phone (UDID) and the content digest of its backup: a Restore runs only on that phone, refuses a backup that loads with other content, and refuses a phone whose read is view-only (G3). When a verified write's pins are unknown (G13), every page that went out with pins is in `cells_not_claimed`.

> **Hardening (after PR 15).** Recovery waits the intent's interval before each read and holds the write lock for the whole window, so the settle policy has caps: at most `SettlePolicy::MAX_READBACKS` (20) reads, at most `SettlePolicy::MAX_INTERVAL` (60 s, 20 times the P24 default) apart, so a recovery window holds the lock for 20 minutes at most, plus device deadlines. A journal whose policy is past a cap, or whose numbers are not in the form the encoder writes (a sign, a leading zero), is `Corrupt`: recovery reads nothing and the journal stays open. `step` checks the `ApplyConfig` at `Start` (`ApplyConfig::check`): a config past a cap, or with `first_delay > interval`, ends `Aborted(Config)` before the lock, with nothing sent and no journal. Recovery waits the interval before its first read, so with `first_delay <= interval` its first read never comes earlier after the send than the live one; this needs no new journal field. `recover` gives every journal its own entry: a store error on one journal (a changed root too) is that journal's `store_error`, and the journals before it keep their outcomes and Restore offers. `recover` returns `Err` only when it cannot start (the lock, or the list of journals). A pin book whose header is a bare `tidy-pins-1` is `UnsupportedVersion(1)`.

> **Review of PR 17.** (History; the second review below replaces the offer format, the read for `seen`, and `Approval::of`.) (1) A Restore offer is durable. The journal format is `tidy-journal-6`: a `Changed` outcome ends with `end changed`, and an apply's journal that ends so holds an open offer (`tidy_core::open_offer`: its backup and the content before). Every `recover` offers it again (`Recovered::offer`, `closed: true`), with `seen` from one read of the phone now; when that read fails the entry says why (`RecoveryRequired(Unreadable)` or `DeviceChanged`) and the next recovery offers it again. The offer stays open until a human decides, recorded as a `decided` line after the end: `restored` when a Restore of it ends `Restored` or `AlreadyApplied` (appended under the lock, right before it is released), `kept` from `tidy_engine::keep_current`. A Restore whose offer is not open any more is `Aborted(OfferClosed)` before it reads the phone. A Restore journal holds no offer: a Restore that fails leaves the apply's offer open. An open offer blocks no new write. `tidy-journal-5` is `UnsupportedVersion(5)`. (2) The settle policy has a floor: `SettlePolicy::MIN_READBACKS` (2) reads, and a window of at least `SettlePolicy::MIN_WINDOW` (6 s: live `first_delay + (n-1) * interval`, in recovery `n * interval`). One read cannot tell a write SpringBoard shows late (P24) from one that did not land; 6 s is two P24 intervals, so a write one interval late still shows on a read of the window. P24 (6 reads 3 s apart) is the only timing evidence; the floor is a guard against degenerate configs, not a measured SpringBoard bound (needs a real phone). A config below the floor is `Aborted(Config(TooFewReadbacks | WindowTooShort))` before the lock; a journal below it is `Corrupt`. Tests keep real-scale values on tokio's paused clock. (3) An `ApplyRequest` carries an `Approval` (`Approval::of(&session)`): the approved draft and the content digest of the session's base. Drift compares the look's read with the approval's base, not with the session's base, so a drift that refreshed the session cannot make the same approval valid again. (4) A journal the store listed but cannot find any more (`records` empty) is `StoreError::Io(NotFound)`: recovery reports it as that journal's entry, and a write refuses (`Unresolved`). (5) `ApplyConfig::MAX_DEADLINE` (30 s, twice the default) and `ApplyConfig::MAX_REPLY_WAIT` (30 s, ten times the C5 default) are checked before the lock in apply and Restore; recovery checks the whole config, the deadline too, before its lock (`RecoverError::Config`). One `recover` counts the longest each journal can take (`SettlePolicy::hold`: `n * interval + (2n + 2) * deadline`, four calls for an open offer) against `SettlePolicy::MAX_HOLD` (41 min: one window at the caps, every call at 30 s), so the longest journal always fits and the lock is never held longer; a journal that does not fit is `RecoveryRequired(Unreadable)`, not closed, and the next recovery reads it.

> **Second review of PR 17.** The Restore offer's lifecycle moved to one place, `tidy_core::offer` (see "Restore-offer lifecycle" below), and the journal format is `tidy-journal-7` (`tidy-journal-6` is `UnsupportedVersion(6)`). (P1-1) A report shows an offer only once its journal holds it, read back under the lock: never from a pending journal, whatever the live window saw. (P1-2) An apply's `changed` end names the phone state it saw last (`changed <seen>`); `seen` never changes, and recovery never reads the phone for an offer, so a Restore sends only over the state the human was shown. A Restore's intent names the apply whose offer it restores; recovery of a Restore that closes `Restored` closes that offer before its own end line. A later apply that verifies, live or in recovery, closes (`decided superseded`) every other open offer of the phone before its own end line. (P1-3) `Approval::of(udid, session)` binds the phone and a digest of the approved draft (canonical form and pins); the look and the recheck right before the send check both. (P2-4) Recovery closes pending journals first; an open offer takes no device time. (P2-5) A decision line names the offer it closes (`decided <word> <before> <seen>`), and the store appends a line only where it follows the bytes it appends to, so a decision never lands on a journal that holds another offer. (P2-6) `SettlePolicy::MAX_HOLD` is a device-time budget; recovery also checks the time that really passed (a monotonic clock) before each pending journal after the first, and leaves the rest open. (P2-7) `ApplyConfig::check` compares the caps before any arithmetic and sums the window with checked math.

> **Issue 19 (after PR 17).** A decision line on another journal (`decided superseded`, `decided restored`) was written before the end line that caused it, on the assumption that a retry reaches the same end. It may not: a recovery read a stalled apply's target, superseded the open offer, and stopped before the end line; the phone changed, and the next recovery ended the apply `Changed`. The offer was closed by an apply that never verified. The journal format is `tidy-journal-8` (`tidy-journal-7` is `UnsupportedVersion(7)`: such a journal may hold that line). An end that causes lines elsewhere (an apply's `verified`, a Restore's `restored`) now takes two lines: `ending <word>` fixes it, then the decision lines go to the other journals, then `end <word>`. A journal that holds `ending` and no end is closing (`tidy_core::closing`): it blocks new writes as a pending one does, and recovery finishes it first, with that end, without a read of the phone, and sends the decision lines again (each a no-op the second time). So a decision line is written only for an end that is durable. A Restore's intent also copies the key of the offer it restores (`intent restore S <before> <seen>`, `OfferSource`) instead of rebuilding it from its target: a landed Restore closes exactly the offer it was approved for, also when its target tree is not the backup's content. The committed model run is 1024 cases of up to 12 steps, plus the shrunk failures that 4096 cases found from the seeds 1, 2, 5, 6 and 987654321.

> **Review r3 of PR 16.** A phone state is its content and its grid (`PhoneRead`): `Session::observed`, `Approval::base`, a Restore offer's `seen`, and the `Restore` event of the offer lifecycle all bind both, so a grid-only change (another column count, dock size or page cap) is drift. The journal format is `tidy-journal-9`: `changed <content> <grid>`, `decided <word> <before> <content> <grid>`, and a Restore intent's offer key with its grid; `tidy-journal-8` and older are `UnsupportedVersion`. `Report::last_read` names the newest read a write judged, so the app can tell a result from a later read that shows another state.

### Restore-offer lifecycle

`tidy_core::offer` holds one state per journal (`OfferState`) and one transition function, `offer::next(state, event) -> Result<Next, Refusal>`. `Next` is the new state, the journal line to write, and what the event causes on other journals of the phone (`Cause`). The engine feeds events and writes lines; it decides nothing about an offer on its own. The journal's line order is the same function (`OfferState::of` folds the lines), so a line the lifecycle does not accept is never written and never decodes. An offer is `OfferKey { before, seen }`: the backup's content and the phone state the apply saw last.

| State | Event | Next state | Line written |
| --- | --- | --- | --- |
| (new journal) | an apply's intent | `Pending` | `intent apply - - -` |
| (new journal) | a Restore's intent, of offer K of apply S | `Restoring { S, K }` | `intent restore S K` (K copied from S's open offer) |
| `Pending` | `End(Changed)` with the last read `seen` | `Open { backup, K = (before, seen) }` | `changed <seen>` |
| `Pending` | `End(Changed)` with no read | refused (`OutOfOrder`): stays pending | none |
| `Pending` | `End(Verified)` | `Closing(Verified)`, cause: `LaterVerified` to every other journal | `ending verified` |
| `Pending` | `End(other)` | `None` | `end <word>` |
| `Restoring { S, K }` | `End(Restored)` | `Closing(Restored)`, cause: `Restored { K }` to S | `ending restored` |
| `Restoring` | `End(other)` | `None` | `end <word>` |
| `Closing(e)` | `End(e)` | `None`, after its cause | `end <e>` |
| `Closing(e)` | `End(other)` | refused (`OutOfOrder`) | none |
| `Open K` | `Restore { K, phone }`, phone = `seen` or not read yet | `Open K`: the Restore may go on | none |
| `Open K` | `Restore { K, phone }`, phone ≠ `seen` | refused (`Drift`) | none |
| any other | `Restore` | refused (`Closed`) | none |
| `Open K` | `Restored { K }` | `Decided(Restored)` | `decided restored K` |
| `Open K` | `Keep { K }` | `Decided(Kept)` | `decided kept K` |
| any other | `Keep` | refused (`Closed`) | none |
| `Open K` | `LaterVerified` | `Decided(Superseded)` | `decided superseded K` |
| any other | `Restored`, `LaterVerified` | unchanged | none |
| `None`, `Decided` | `End` | refused (`OutOfOrder`) | none |
| any | a crash | the state of the durable lines | none |

Where the engine sends each event: `End` at every end, live and in recovery. An end with a `Cause` is sent twice: the first writes `ending <word>`, the second sends the cause to the other journals and then writes `end <word>`. A crash before `ending` leaves the journal pending, with no cause sent, and recovery reads the phone. A crash after it leaves the journal closing: recovery sends `End` again with that end, reads no phone, and sends the cause again (each event a no-op the second time). `Restore` at the Restore's look (phone not read yet) and again right before its send, under the lock, with the content of the look's read. `Restored` as the cause of a Restore's `End(Restored)`, and from a live Restore that finds the phone already restored (no journal) before the lock's release. `Keep` from `keep_current`, which reads no phone and leaves the pin book alone. `LaterVerified` as the cause of an apply's `End(Verified)`.

Two model checks cover it. `tidy-core/tests/offer_lifecycle.rs` walks every sequence of up to 5 events from an apply's and a Restore's intent (21,325 states) against a rule oracle, and after each line encodes, decodes and folds the journal again, as a restart would. `tidy-engine/tests/offer_model.rs` runs 1024 fixed-seed sequences of up to 12 steps, and five fixed regression sequences, of applies (clean, with a side effect, with a stalled readback, or both), Restores of any offer ever shown, keeps, recoveries and phone edits on the fake SpringBoard; writes crash after any effect and recoveries die after any journal line. Its oracle reads the journal lines raw, the sim's state and its own write order, and checks: an offer is shown only after its `changed` line is durable; a shown offer comes back until a decision line, and every decision has a reason the oracle saw and every such reason its decision; a Restore sends only over an open offer and its `seen`, never after a later verified apply; one decision per journal at most.

Pure `step` in `tidy-core::apply`, async runner in `tidy-engine`. Same pattern as `rune::machine`: each state carries only what is valid in it, `step` returns effects instead of doing them.

```rust
pub enum ApplyState {
    Approved   { req: Arc<ApplyRequest> },                       // plan + Approval (section 9)
    Gated      { req: Arc<ApplyRequest>, udid: Udid },           // lock held, identity checked
    BackedUp   { req: Arc<ApplyRequest>, before: Arc<Snapshot>, backup: BackupId },
    Sending    { ctx: Arc<WriteCtx>, attempt_id: u64 },          // journaled BEFORE bytes leave
    Written    { ctx: Arc<WriteCtx>, reply: SendResult },
    Reconnected{ ctx: Arc<WriteCtx> },
    ReadingBack{ ctx: Arc<WriteCtx>, attempt: u8, last: Option<Verdict> },
    RollingBack{ ctx: Arc<WriteCtx>, cause: Vec<Mismatch>, phase: RollbackPhase },
    // terminal
    Verified   { tolerated: Vec<Tolerance>, unverified: Vec<Unverifiable> },
    AlreadyApplied,                                              // fresh read == target: no write
    NotApplied,                                                  // every readback == before
    Restored   { verified: bool },
    Failed     { kind: FailKind, backup: Option<BackupId> },
    Aborted    { reason: AbortReason },                          // nothing was written
}
pub enum RollbackPhase { Sending, Reconnected, ReadingBack { attempt: u8 } }
pub enum AbortReason { LockBusy, OtherDevice { expected: Udid, actual: Option<Udid> },
                       Drift { expected: Fingerprint, actual: Fingerprint }, PlanChanged, Rejected(Rejection), Device(DeviceError) }
pub enum FailKind { DeviceChanged, RollbackMismatch, RollbackUnreadable, Interrupted }

pub enum Event { LockTaken, LockBusy, Identity(Result<Udid, DeviceError>), Read(Result<Snapshot, DeviceError>),
                 Inventory(Result<Inventory, DeviceError>), BackupSaved(BackupId), Sent(Result<SendResult, DeviceError>),
                 Reopened(Result<Udid, DeviceError>), ReadBack(Result<Layout, DeviceError>), Due }
pub enum Effect { TakeLock(Udid), Identify, ReadState, ReadInventory, SaveBackup(Arc<Snapshot>),
                  Journal(JournalEntry), Send(Arc<WirePayload>), Reopen, ReadAfter(Duration), ReleaseLock, Done(Outcome) }
pub fn step(s: ApplyState, e: Event, cfg: &ApplyConfig) -> (ApplyState, Effects<Effect>);
```

Transitions (happy path first):

| From | Event | To | Effects |
| --- | --- | --- | --- |
| Approved | start | Approved | `TakeLock(plan.udid)` |
| Approved | `LockBusy` | Aborted(LockBusy) | |
| Approved | `LockTaken` | (await) | `Identify` |
| Approved | `Identity(Ok(u))`, `u == plan.udid` | Gated | `ReadState`, `ReadInventory` |
| Approved | `Identity` other or Err | Aborted(OtherDevice) | `ReleaseLock` |
| Gated | `Read(s)` + `Inventory(i)` | checked in this order: AlreadyApplied if `canon(s) == canon(target)`; Aborted(Drift) if the read content digest differs from the approved base and `force` is off; else BackedUp | `SaveBackup(s)` (always, before any write) |
| BackedUp | `BackupSaved` | Sending, or Aborted(Rejected / PlanChanged) | revalidate with fresh inventory and grid, build payload, `Journal(Sending{hash})`, `Send` |
| Sending | `Sent(Ok(r))` | Written | `Reopen` |
| Sending | `Sent(Err)` | Written (unknown) | `Reopen`. A send error does not prove the write failed |
| Written | `Reopened(Ok(u))`, `u == udid` | ReadingBack{1} | `ReadAfter(cfg.first_delay)`; `first_delay <= interval`, checked at `Start` |
| Written | `Reopened(Ok(other))` | Failed(DeviceChanged) | no send to an unknown phone (P23, P28); no end line, the first phone's intent stays open |
| ReadingBack{n<N} | any read, a Match too | ReadingBack{n+1} | `ReadAfter(cfg.interval)` (P24, default 6 x 3 s): the whole window is read |
| ReadingBack{N} | any read of the window = Mismatch (a grid mismatch too) | Failed(RecoveryRequired(Changed)) | journal end only if no read failed; show the difference, offer a Restore. No send (decision 2026-12-01) |
| ReadingBack{N} | else any read = Err | Failed(RecoveryRequired(Unreadable)) | no end line: the journal stays pending, recovery reads the phone |
| ReadingBack{N} | else any read = Inconclusive | Failed(Inconclusive) | journal end (G9) |
| ReadingBack{N} | every read of the window = Unchanged | NotApplied | journal end |
| ReadingBack{N} | Unchanged reads, then only Match, at least one | Verified{tolerated, unverified = target's limits} | pin book, journal end, `ReleaseLock` |
| ReadingBack{N} | else (a Match, then Unchanged) | Failed(RecoveryRequired(Changed)) | journal end |
| Restore (own apply, human-approved) | readback == backup | Restored{tolerated, unverified} | fresh lock, identity of the offer's phone, inventory and read first; refused if the phone changed since the human saw it, if the backup loads with other content than the offer's, or if the read is view-only (G3) |

Crash and retry (idempotency):

- Journal: `<root>/<phone>/journal/<apply-id>.log`, where `<phone>` is a keyed hash of the UDID (`<root>/device-key`, made only for a root with no phone directory; a missing or damaged key fails closed). The intent is written to a temp file, synced, and linked to the journal's name, so a published journal always starts with a whole intent; later records are appended and fsync'd. On Unix every `begin`, pin book `save` and new key syncs each directory up to the file system's root (by the canonical path), on every call. Write-to-temp + rename for backups.
- Lock: `File::try_lock` holds the advisory lock on `<root>/<phone>/write.lock` for the whole run. The OS releases it when the process dies (P27). The file store resolves its configured root when it opens and uses that canonical path for the lock, journals, and pin book. A store operation fails if the configured root changes. On Unix, the check compares the device and inode with the open directory. On Windows, the check uses the canonical path and cannot detect a directory replaced at the same path.
- On start, the engine scans for journals without a terminal record and reconciles by reading the phone, never by trusting the journal:
  - last record before `Sending`: nothing left the host. Mark `Aborted(Interrupted)`.
  - `Sending` or later: read the phone over the settle window in the intent (`tidy-journal-9`). A journal that holds `ending <word>` and no end reads no phone: recovery finishes that end. Wait the recorded interval before each recovery read, including the first. A policy past the caps (20 reads, 60 s) or below the floor (2 reads, a 6 s window) is a corrupt journal. Use the recorded read count, raw content digests, approved grid digest, and target's limits to decide with the same `judge` as the live readback. A complete window, every read on that grid, `== before` and then only `== target` exactly: `Verified` (a Restore: `Restored`), listing the target's limits. Every read of a complete window `== before`, on that grid: `NotApplied`. A read on another grid or of a third content anywhere: "interrupted write; phone matches neither" (`Changed`). A read fails, the window is short, or another phone answers: the journal stays pending, whatever the outcome. Offer Restore through the normal approval path. No silent automatic write after a crash.
- Re-running an approved plan whose target is already on the phone ends in `AlreadyApplied` with no write.
- Each `setIconState` uses a connection that is closed after the reply wait (P21, P22). Every read opens a new connection.

Identity gate (P28, P29): `ApplyRequest.plan.udid` is a `Udid`, not `Option`. `Identify` reads lockdown `UniqueDeviceID` on a fresh connection. Mismatch or unknown fails closed. `force` exists only for drift (overwrite on-phone edits since the read). It never skips identity. Backups without a UDID cannot be restored (type: `Backup.udid: Udid`).

Wi-Fi reconnect (P23, P30-P32): `Reopen` on `IdeviceDevice` drops the tunnel, races a direct connect to the last address against an mDNS browse, runs pair-verify only, rebuilds the RSD adapter with the process-wide handshake UUID, and reads `UniqueDeviceID`. On USB, `Reopen` only re-identifies.

### Older journals and pin books

An older journal or pin book format blocks writes. The error gives the file kind and format
version, such as `tidy-journal-5` or `tidy-pins-1`, with no path or phone data. Check the
phone's layout before you move the file out of the store. Keep the file as evidence. If the
layout needs a Restore, approve it through the normal Restore path. Plan PR 9 will add a CLI
command for this procedure.

---

## 8. Device abstraction

```rust
// tidy-core/src/device.rs  (a port; core performs no I/O)
pub trait Device: Send + Sync {
    fn info(&self) -> &DeviceInfo;                                         // from discovery
    fn identify(&self) -> impl Future<Output = Result<Udid, DeviceError>> + Send;
    fn read_icon_state(&self) -> impl Future<Output = Result<RawReply, DeviceError>> + Send;   // new connection, formatVersion "2"
    fn read_inventory(&self) -> impl Future<Output = Result<RawInventory, DeviceError>> + Send;
    fn read_metrics(&self) -> impl Future<Output = Result<RawMetrics, DeviceError>> + Send;
    fn send_icon_state(&self, p: &WireBytes, reply_wait: Duration)
        -> impl Future<Output = Result<SendResult, DeviceError>> + Send;   // closes its connection
    fn icon_png(&self, id: &BundleId) -> impl Future<Output = Result<Option<PngBytes>, DeviceError>> + Send;
    fn wallpaper_png(&self) -> impl Future<Output = Result<Option<PngBytes>, DeviceError>> + Send;  // optional, short timeout (C6)
    fn reopen(&self) -> impl Future<Output = Result<Udid, DeviceError>> + Send;
}
pub enum SendResult { NoReply, Replied(Bytes) }      // C5: bytes kept for research, never trusted
pub enum DeviceError { Transport(..), Timeout(Op), Protocol(..), DeviceSaid(Arc<str>), TooLarge(u32), PairingLost, Gone }
```

The trait returns raw bytes. Parsing happens in core. Reason: the Fake SpringBoard then exercises our real decoder and encoder too.

`IdeviceDevice` (`tidy-device`):

```rust
pub struct IdeviceDevice { info: DeviceInfo, udid: Udid, link: Link, limits: FrameLimits }
enum Link {
    Usb  { mux: UsbmuxdAddr },
    Wifi { pairing: RpPairingFile /* in Keychain, owner-only */, last_addr: Mutex<Option<SocketAddr>>,
           tunnel: tokio::sync::Mutex<Option<Tunnel>> /* one per process [inf], OQ12 */ },
}
static HANDSHAKE_UUID: OnceLock<Uuid>;   // set once before the first RSD handshake (P30)
```

- Cargo features (pin `idevice = "=0.1.68"`): `usbmuxd`, `springboardservices`, `installation_proxy`, `remote_pairing`, `rsd`, `tunnel_tcp_stack`, `xpc`, `tcp` (spec §10).
- P31: the PIN callback returns an error. If `RemotePairingClient::connect` falls back to pair-setup, the callback fires, the reconnect fails with `PairingLost`, and the UI asks the human to re-pair over USB. `[inf]` that a failing callback aborts cleanly; check in the Wi-Fi PR.
- Several phones and no `--udid`: refuse (spec §9).

`SimDevice` (`tidy-sim`): a model of SpringBoard, not a stub. It keeps internal state (dock, pages with cell positions, App Library set, installed apps, pins, chosen stack element) and speaks the wire: it receives framed XML, parses it with `plist`, and replies with bytes (binary plist with fractional dates, so the no-truncation path is exercised).

```rust
pub struct SimDevice { state: Mutex<SbState>, quirks: Quirks, faults: Mutex<Faults>, clock: SimClock, log: Mutex<Vec<WireEvent>> }
pub struct Quirks {
    pub list_form_readds_apps: bool,         // P1 / W1
    pub short_ignored_readds: bool,          // P2-P4 / W2-W4, W12 (placeholders only listed with ShowPlaceholders)
    pub icontype_folder_vanishes: bool,      // P5 / W5
    pub max_pages: Option<u8>,               // P15 / W6: drop pages past 15
    pub overflow_spills: bool,               // W7 [fake]
    pub web_item_returns: WebReturn,         // P10 / W8: NewLastPage (iOS 27) | FirstFreeSpot (26.6.2)
    pub helpers_dropped: bool,               // P11 / W9
    pub widget_without_unique_gets_new_id: bool, // P12 / W10
    pub gaps_close_without_pins: bool,       // P18 / W11; pinned pages read back in cell order (P19)
    pub stack_selection_dropped: bool,       // P14
    pub reply: ReplyMode,                    // P21 / C5: None | FourBytes | Late(Duration) on the same socket
    pub widget_reflow_when_full: bool,       // P25
    pub stray_webclip_after_write: bool,     // P25
    pub widgets_carry_empty_iconlists: bool, // P38
    pub app_predictions_item: bool,          // P37
    pub reject_fractional_dates: bool,       // OQ3 experiment
    pub apply_delay_reads: u8,               // P24: N reads still show the old state
}
impl Quirks { pub fn ios26_6() -> Self; pub fn ios27_0() -> Self; pub fn ios27_2() -> Self; pub fn ideal() -> Self; }
pub struct Faults { pub drop_tunnel_on_send: bool /* P23 */, pub swap_udid_on_reopen: bool, pub fail_reads: u8,
                    pub install_app_during_write: Option<BundleId> /* C7 */, pub crash_after: Option<WireStep> }
```

Demo mode = `SimDevice` with `Quirks::ios27_2()`, a synthetic seed layout (`tidy_sim::fixture::demo()`), fixed fake UDID `00000000-0000000000000000`, and a latency model. Demo state persists in `demo/state.plist`. Reason: one simulator serves tests and Demo, and Demo shows real behaviour (gap warnings, stack reset) instead of a happy fake.

The sim records `WireEvent`s, so tests can assert "no `setIconState` was sent" or "no command reused a connection after a send".

---

## 9. Tools layer (one surface for CLI, MCP, chat, app)

```rust
// tidy-engine/src/tools/
pub struct ModelTools { session: SessionHandle, proposals: ProposalStore, queue: ApprovalQueue }
pub struct HumanTools { model: ModelTools, runner: ApplyRunner, backups: BackupStore }

pub struct ToolSpec { pub name: &'static str, pub description: &'static str,
                      pub input_schema: serde_json::Value, pub effect: ToolEffect }
pub enum ToolEffect { Read, Proposal, RequestsHumanApproval }

impl ModelTools {
    pub fn specs() -> &'static [ToolSpec];
    pub async fn call(&self, name: &str, args: serde_json::Value) -> Result<serde_json::Value, ToolError>; // parses at the boundary
    // typed forms of the same tools:
    pub async fn read_layout(&self, a: ReadLayoutArgs) -> Result<LayoutView, ToolError>;
    pub async fn list_library(&self, a: ListLibraryArgs) -> Result<Vec<AppView>, ToolError>;
    pub async fn propose(&self, a: ProposeArgs) -> Result<ProposalView, ToolError>;     // ops -> target, diff, validate
    pub async fn validate(&self, id: ProposalId) -> Result<ValidationView, ToolError>;
    pub async fn request_apply(&self, id: ProposalId) -> Result<RequestView, ToolError>; // files a request; never writes
    pub async fn request_status(&self, id: RequestId) -> Result<RequestView, ToolError>;
    pub async fn list_backups(&self) -> Result<Vec<BackupView>, ToolError>;
    pub async fn request_restore(&self, id: BackupId) -> Result<RequestView, ToolError>;
    pub async fn annotations(&self) -> Result<AnnotationContext, ToolError>;            // section 10
    pub async fn mark(&self, a: MarkArgs) -> Result<MarkId, ToolError>;                 // AI overlay marks
}
#[cfg(feature = "human-gate")]           // the whole human API is absent without the feature
impl HumanTools {
    pub fn model(&self) -> &ModelTools;
    pub fn approve(&self, id: RequestId, g: HumanGesture) -> Result<Approval, ToolError>;
    pub fn reject(&self, id: RequestId) -> Result<(), ToolError>;
    pub async fn apply(&self, a: Approval, obs: &dyn ApplyObserver) -> Outcome;          // runs the state machine
}

#[cfg(feature = "human-gate")]
pub struct HumanGesture { _private: (), via: ApprovalVia, at: UnixMillis }
#[cfg(feature = "human-gate")]
impl HumanGesture { pub fn app_click(sheet: &ApprovalSheetToken) -> Self; pub fn cli_tty(confirm: &TtyConfirmation) -> Self; }
pub enum ApprovalVia { AppSheet, CliTty }
/// Private ctor. Bound to one plan hash and one UDID. Expires after `approval_ttl` (default 10 min).
/// Consumed by `apply`; a second `apply` with the same approval is refused, and a re-run plan ends in `AlreadyApplied`.
pub struct Approval { request: RequestId, plan_hash: PlanHash, udid: Udid, via: ApprovalVia, at: UnixMillis }
```

`ProposeArgs` carries the `Fingerprint` the model last read. If the session layout changed since then, `propose` returns `StaleBase` with the new fingerprint, so the model re-reads instead of editing a layout it never saw.

Model-facing edit ops (JSON, relative anchors so the model never computes indices):

```rust
pub enum EditOp {
    Move        { item: ItemRef, to: Target },
    ToLibrary   { item: ItemRef },
    FromLibrary { app: BundleId, to: Target },
    CreateFolder{ name: String, items: Vec<ItemRef>, at: Target },
    RenameFolder{ folder: ItemRef, name: String },
    Dissolve    { folder: ItemRef, to: Target },
    Pin         { item: ItemRef, cell: u8 },   Unpin { item: ItemRef },
    SetLayout   { spec: LayoutSpec },          // whole layout, same shape as the TOML file
}
pub enum Target { Dock { index: Option<u8> }, Page { page: u8 /* 1-based */, index: Option<u8> },
                  NewPageAfter { page: u8 }, Folder { folder: ItemRef, index: Option<u8> },
                  Before { item: ItemRef }, After { item: ItemRef } }
pub struct ItemRef(String);   // the id `read_layout` printed: display id, "folder:<n>", or "anon:<hex>"
pub fn resolve(ops: &[EditOp], base: &Layout, lib: &Library) -> Result<Layout, OpError>;  // pure, in core
```

Approval rules:
- A model surface (MCP, chat) holds `ModelTools` only. It has no path to `ApplyRunner`. `request_apply` puts a request in the `ApprovalQueue` and returns `Pending`.
- The queue is a directory (`requests/<id>.json`: a temp file, synced and renamed, under an OS lock) so it works across processes. At most 32 requests, each with a deadline on a clock both processes read; a file that does not parse is removed. No file holds a UDID (a hash names the phone). The app watches it and opens a native approval sheet. `tidy approve` lists pending requests and asks on a TTY.
- A request file holds only data that means the same in every process: the phone, the base's content digest, the grid, the ops, and the proposal as the model saw it (with its change lines). No draft digest: `DraftDigest` hashes through `Hash` and is valid in one process only. The approving process reads the phone, refuses any other content or grid (`stale`), plans the ops again on that read, refuses change lines other than the proposal's, and shows its own lines from that plan (`Grant::changes`). It mints the `Approval` itself, in the process that runs the write. `ApprovalQueue::new` keeps these fields in memory; `ApprovalQueue::open` stores the same fields in the directory (PR 13).
- Request states: `pending` → `approved` → `applying` → `done`; `pending` or `approved` → `denied` or `expired`; `pending` → `stale`. `applying` has no deadline, so a write that started ends `done`, never `expired`. One open request per phone, base, grid and ops: asking again returns it, so a model cannot fill the queue (at most 32 requests) with one change.
- The approving process runs the apply (it takes the device lock) and writes the outcome into the request file. `request_status` reads it.
- The sheet shows tidy's own `ChangeSet::describe` output and warnings, rendered from the plan, never model-written text. Reason: a prompt-injected model cannot spoof the approval UI.
- CLI TTY prompt: `std::io::stdin().is_terminal()` required; the human types a short confirmation derived from the plan (for example `apply 7`). Non-TTY stdin refuses.
- Structural proof, in an isolated build: CI runs `cargo check -p tidy-mcp` and `cargo check -p tidy-chat` alone, where `human-gate` is off, plus a `trybuild` compile-fail test that calls `HumanTools::approve`, `Approval::of`, the runner and `WriteDevice::send_icon_state` from model code. A workspace build unifies features (`tidy-engine`'s tests turn `human-gate` on), so it proves nothing here: `scripts/model-side-guard.sh` runs the isolated build for every model crate it lists, checks each one's feature graph (`cargo tree -e features`) and manifest (`cargo metadata`), and refuses a crate that depends on `tidy-engine` without being listed as model or human.
- Threat-model limit, stated plainly: a local agent with unrestricted shell can run anything the user can. Out of scope.

TOML layout file (CLI `tidy plan layout.toml`, also `EditOp::SetLayout`). `tidy read --format toml` exports the current layout as a starting file:

```toml
version = 1
device = "00008110-001A2B3C4D5E6F70"   # optional; mismatch refuses (P28)
unlisted = "error"                      # error | library | keep-end. Web clips and widgets: always error if unlisted (P10)

dock = ["com.apple.mobilephone", "com.apple.mobilesafari", "com.apple.MobileSMS", "com.apple.camera"]

[[page]]
items = ["com.apple.Maps",
         { folder = "Utilities", pages = [["com.apple.calculator", "com.apple.compass"]] },
         { widget = "8F0C1A2E-0000-0000-0000-000000000001" }]
pins = { "com.apple.Maps" = 5 }
```

Privacy: tool views sent to a model carry app names, bundle ids and item ids. They never carry the UDID, device name, `iconData`, or raw dictionaries.

---

## 10. Annotations

Coordinates are grid units, not pixels: `x ∈ [0, cols]`, `y ∈ [0, rows]` on a page, `x ∈ [0, dock_slots]` on the dock. Reason: resolution-independent, compact, and readable by a model ("rows 1-2, columns 0-1").

```rust
// tidy-core/src/annot.rs
pub struct Annotations { layers: Vec<Layer> }
pub struct Layer { pub id: LayerId, pub author: Author, pub marks: Vec<Mark>, pub visible: bool }
pub enum Author { User, Assistant { proposal: Option<ProposalId> } }
pub enum Surface { Dock, Page(PageKey), Folder(FolderKey) }

pub enum Mark {
    Item   { id: MarkId, item: ItemId, note: Option<String>, tone: Tone },
    Region { id: MarkId, on: Surface, rect: GridRect, note: Option<String>, tone: Tone },
    Stroke { id: MarkId, on: Surface, points: Arc<[GridPt]>, width: f32, closed: bool, note: Option<String> },
    Arrow  { id: MarkId, from: Anchor, to: Anchor, note: Option<String> },
}
pub enum Anchor { Item(ItemId), Cell { on: Surface, cell: Cell }, Point { on: Surface, at: GridPt } }
pub struct GridPt { pub x: f32, pub y: f32 }
pub enum Tone { Note, Keep, Move, Remove }

pub struct ProposalOverlay { pub proposal: ProposalId, pub arrows: Vec<Mark>, pub ghosts: Vec<(ItemId, Place)>, pub badges: Vec<(ItemId, ChangeTag)> }
pub fn overlay_for(before: &Layout, after: &Layout, cs: &ChangeSet) -> ProposalOverlay;   // pure, derived, never stored
pub fn covered_items(m: &Mark, l: &Layout) -> Vec<ItemId>;    // closed stroke: point-in-polygon on cell centres; open: distance <= 0.5 cell
pub fn simplify(points: &[GridPt], eps: f32) -> Vec<GridPt>; // Ramer-Douglas-Peucker at stroke end
```

- Page and folder anchors use `PageKey`/`FolderKey`, which edits and re-reads preserve (section 2.5). Marks on a page that vanished become `orphaned` and are shown in a side list.
- Proposal overlays are computed from the `ChangeSet`, so they always match what would be written. The model can add explanatory marks with the `mark` tool into an `Assistant` layer.
- Serialization into chat and MCP context (`AnnotationContext`, JSON):
  - each mark with its resolved meaning: `{"mark":"m3","kind":"stroke","on":"page 2","covers":["com.apple.Maps","com.apple.weather"],"note":"group these"}`;
  - strokes as a bounding `GridRect` + covered items, never raw points (token cost);
  - optional PNG of the annotated page from a headless Rune render, attached only when the model accepts images and the user turned it on.

---

## 11. Conflicts: defaults and flags

All flags live in `WireFlags` / `ReadbackPolicy`, are set in `tidy.toml` `[experimental]`, and are copied into every backup and journal record so a phone result can be traced to the flags that produced it.

| # | Default | Reason | Flag until a phone settles it |
| --- | --- | --- | --- |
| C1 hidden apps in `ignored` | Include (IS) | The failure of a missing id is visible (P1/P2: app lands on a page). An extra id in `ignored` is at worst ignored `[inf]` | `ignored_hidden = "include" \| "exclude"` (OQ5) |
| C2 missing web clip | Refuse the layout (IS) | Only safe choice with no 27.x evidence for the `ignored` trick | `web_item_removal = "refuse" \| "ignored_list"` (OQ7) |
| C3 item form | Dictionaries as read (IS/RJ) | Keeps P6/P12 metadata; device-tested on 26 and 27 | `item_form = "dict" \| "string"` (OQ4) |
| C4 widget `iconLists` | Keep (IS/RJ) | Follows the pass-through rule | `strip_widget_iconlists = false` (OQ6) |
| C5 reply | Wait up to 3 s for any bytes, then close; never trust or reuse | Covers both IS and IDB; bytes logged for research | `reply_wait_ms = 3000` (OQ2) |
| C6 wallpaper | Raw `getHomeScreenWallpaperPNGData` (not in `idevice`, sent via `send_raw`); never use the preview as background; skip on Wi-Fi iOS 27 | IS evidence; decoration only | `wallpaper = "auto" \| "off"` |
| C7 added apps | Strict, plus the narrow "installed during write" tolerance (section 6) | Broad tolerance hides P1/P2 | `accept_added_apps = "never" \| "installed_during_write" \| "any"` |
| C8 no `bundleIdentifier` | Key on shape (`IconKind::Offloaded`); label "Offloaded" when inventory has `IsDemotedApp`, else "Offloaded or App Clip" | All sources describe the same shape | none |
| C9 page cap | 15 on every iOS version | Known cap; unknown on 17/18 is treated as the known one | `max_pages` (hidden, OQ11) |

Also flagged: `date_precision` (OQ3), `folder_page_slots` (OQ10), `pins_enabled` (default on for 4 x 6, refused otherwise).

---

## 12. Performance

Hot paths and the structure that keeps them cheap:

| Path | Structure | Cost per event |
| --- | --- | --- |
| Drag at 120 Hz | Dragged icon position in Rune `Live` values with `tx.live_only()` (no view re-run, no layout). Pointer-to-cell is arithmetic. The preview reflow runs only when the hovered cell changes | O(1) per frame; O(24) on a cell change |
| Placement / fit | `u32` occupancy mask per page (24 cells). Precomputed table `FOOTPRINT[shape][cell] -> Option<u32>` | O(tiles) mask ANDs per page |
| Edit + undo | `Vec<Arc<Page>>` + `Arc::make_mut`: an edit copies one page. Undo = stack of `Layout` values | O(pages) pointer copies |
| Live change list | `diff` skips `Arc::ptr_eq` pages; `HashMap` with `ahash` | O(changed pages · log) |
| Validation | Per-page result cached by page pointer; inventory lookups in `HashSet` | O(changed pages) |
| Fingerprint | Streaming SHA-256 over the canonical encoding | O(n) |
| Decode | One pass over the parsed plist; `Arc<str>` ids interned per snapshot | O(n) |

Icon pipeline:
- Disk cache `~/Library/Caches/tidy/icons/<sha256(bundle | iconModDate | bundleVersion)>.png`. Key is device-independent, so two phones share icons.
- Fetch: one dedicated read connection, sequential `getIconPNGData`, visible page first, then neighbours, then folders. Paused while an apply holds the device. Web clips use their own `iconData`; widgets get a drawn placeholder (spec §1.3).
- Decode and GPU: Rune `ImageCache::load_scaled(bytes, size_pt, scale)` (worker decode, mipmaps) and Rune's own image atlas (1024² pages, LRU). tidy builds no atlas of its own. Reason: Rune already batches by atlas page; a second atlas adds code and no draw-call win `[inf]`.
- Placeholder tile (initial + hashed colour) until the image lands.

Async boundaries:
- The engine runs on its own tokio runtime thread. The UI holds an `EngineHandle` (mpsc commands) and receives `EngineEvent`s through a channel that wakes Rune's `poll`. No device call ever runs in a Rune handler.
- Reads in the UI use `rune::Latest` semantics (newest wins) for "refresh layout".
- CLI and MCP run the engine on `#[tokio::main]` directly.

Benchmarks to write (criterion, synthetic fixtures S/M/L from `tidy_sim::fixture::synth(seed, pages, folders, widgets)`). No targets are stated until measured:
1. `decode` and `encode` round trip per fixture size.
2. `build_payload` including `ignored` over inventories of 100/500/2000 apps.
3. `canon` + `fingerprint`.
4. `diff` for 1, 10, 100 random edits; `replay`.
5. `place_page` worst case (pins + mixed widgets); `preview_move`.
6. `validate` cold vs cached.
7. `covered_items` and `simplify` on long strokes.
8. Headless Rune: frame CPU and allocations during a scripted 120-frame drag (Rune `frame-profile` feature).
9. Icon cache cold vs warm for a 15-page layout (sim latency model).
10. End-to-end sim apply wall time with the virtual clock off.

---

## 13. Tests

Property tests (`proptest`), generators in `tidy-sim::arb` so engine and core share them: `arb_raw_state(quirks)` (unknown keys, fractional dates, `Data`, int vs real, widget `iconLists`, `appPredictions`), `arb_layout`, `arb_edit_ops`, `arb_inventory`.

| # | Invariant |
| --- | --- |
| 1 | Codec round trip: `encode(decode(r))` item values equal the read's, except the spec §7.2 transforms (P6, P12, P5) |
| 2 | Unknown keys and value types survive any sequence of edit ops on moved items |
| 3 | Diff-apply identity: `canon(replay(a, diff(a, b))) == canon(b)`; `diff(a, a)` is empty |
| 4 | Every `Layout` reachable by edits satisfies `Layout::new` limits |
| 5 | Payload partition: `ignored ∩ on_screen = ∅` and `ignored ∪ on_screen ⊇ home_eligible` (P2, P3) |
| 6 | Pinned pages are emitted in cell order (P19) |
| 7 | `compare(t, t, b)` is `Match{[]}`, also with only volatile fields changed; one mutation of the raw read is never `Match` unless it is exactly a named transform (§6) |
| 8 | Sim agreement: for random valid plans on each quirk profile, write then read gives `Match` |
| 9 | Crash enumeration (exhaustive, not random): crash after each effect; recovery ends in target, before, or restored backup, or reports `Failed`. Never a silent third state |
| 10 | Applying an approved plan twice: second run is `AlreadyApplied`, sim log shows one `setIconState` |

Pitfall tests against the Fake SpringBoard, one per testable pitfall, both directions:
- `pNN_sim_catches_*`: a deliberately wrong payload (list form, short `ignored`, `iconType` folder, missing web clip, helper on page, reused connection after send with `ReplyMode::Late`) fails readback in the sim. This proves the oracle.
- `pNN_tidy_avoids_*`: the real builder and engine path passes on the same profile.

cargo-fuzz targets: `frame_reader` (length cap), `raw_reply_decode` (bytes to `Layout`, no panic), `inventory_decode`, `toml_spec`, `tool_call_json` (`ModelTools::call` arg parsing), `edit_ops` (structured ops on a fixture; invariants 4 and 5 hold), `readback_compare`. CI runs each for a short smoke time.

Golden fixtures (P40): synthetic only. Each file carries `synthetic: true`. UDIDs must match the fake pattern `0000000x-...`. A CI script refuses fixtures that break either rule. Hand-written XML fixtures cite the spec section whose shape they copy. Snapshots (`insta`): change-list text, payload XML, verdicts, tool JSON schemas.

Engine tests: tokio `time::pause()` virtual clock; Wi-Fi tunnel drop and UDID swap via `Faults`.

Approval tests: `trybuild` compile-fail for model-side approval; isolated `cargo check` of `tidy-mcp` and `tidy-chat`; a test that the MCP server never sends `setIconState` (sim log empty) whatever tools it calls.

Headless Rune tests (`App::headless_runtime`): editor render, drag by `pointer_down/move/up` with element-tree assertions (`rt.elements()` keys and rects) as the primary check, PNG snapshots as the secondary check; change list; approval sheet; chat panel with a recorded transcript; annotation overlay. `[inf]` Windows CI needs a software wgpu adapter for PNGs. Element-tree checks run everywhere.

Real phone: `tidy research <oq>` subcommands run one open question each, with a backup first, and append results to `docs/device-matrix.md`.

---

## 14. Implementation PRs (in order)

Each PR is small and lands with its check. Core first, so the risky decisions are tested before any device or UI work.

| # | PR | Check |
| --- | --- | --- |
| 1 | core: ids, `RawReply`/`RawDict`, item classification, `decode` (lenient, locks) | unit tests per item kind from spec §3; fuzz `raw_reply_decode` |
| 2 | core: `Grid`, footprint tables, `place_page`, `Layout::new`, edit ops, undo | proptest invariant 4; benches compile |
| 3 | core: `canon`, `fingerprint`, `compare` with tolerances and hints | proptest 7; golden verdicts |
| 4 | core: `diff`, `replay`, `describe` | proptest 3; golden change lists |
| 5 | sim: SpringBoard model, quirk profiles, faults, fixtures, `arb_*` | `pNN_sim_catches_*` tests |
| 6 | core: inventory decode, `validate`, `build_payload`, wire encode | proptest 1, 2, 5, 6, 8; `pNN_tidy_avoids_*` |
| 7 | core+engine: apply `step` + runner, backup store, journal, lock, pin book | proptest 9, 10; engine tests on virtual clock |
| 8 | device: USB `IdeviceDevice`, raw framing, raw `Lookup`, metrics | framing unit tests; Mac read-only run: read + backup, bytes saved |
| 9 | cli: `read`, `plan` (TOML), `apply` (TTY), `backups`, `restore`, `demo` | CLI e2e on Demo in CI |
| 10 | device: first real write on a test phone, USB, `research` subcommands | manual run log; matrix rows for OQ2-OQ7 |
| 11 | device: Wi-Fi (pair over USB, mDNS race, verify-only, reopen) | sim fault tests; manual Wi-Fi run |
| 12 | engine: `ModelTools`/`HumanTools`, approval queue | trybuild; isolated checks |
| 13 | mcp: `tidy mcp` (rmcp stdio), `tidy approve` | in-process MCP client test against Demo; CLI e2e: `tidy mcp --demo` as a child process, `tidy approve --demo` on the same `--root` |
| 14 | app: read-only editor render + icon cache | headless snapshot |
| 15 | app: drag edit, change list, approval sheet, apply progress | headless drag test; Demo e2e |
| 16 | chat: sign-in, streaming, tool loop; app chat panel | mock-server tests; headless snapshot |
| 17 | annotations: model, canvas tools, overlays, context serialization | hit-test unit tests; snapshot |
| 18 | perf: bench baselines recorded, frame-profile job | numbers recorded with method, not targets |

PR 10 is the gate for flags: the C1-C9 defaults stay until its matrix rows exist.
