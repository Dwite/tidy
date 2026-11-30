# tidy core design

Input: [icon-state.md](icon-state.md), especially ``5–10 and P1–P40. Read-only source checks against IconShuffle 2c0c83f, Rejig a0b6a97, idevice c8fff6d and Rune c4b588c. Device behavior cited by the spec has not been reproduced here. **[inf]** marks assumptions about iOS that need qualification. Unmarked choices specify tidy behavior. Rust blocks show interfaces, with routine aliases, imports and error details omitted.

## 1. Workspace

| Crate | Owns | Dependencies between workspace crates |
|---|---|---|
| `tidy-core` | Pure plist codec and layout model, edit operations, diff, validation, payload builder, readback comparison, annotation types | None |
| `tidy-service` | Shared `tools` API, transaction coordinator, journal/backups, device trait, idevice and Demo adapters | core |
| `tidy` | Native Rune app and chat panel, `tidy` CLI, `tidy mcp` stdio server. Separate binary entry points if packaging needs them | service and core |

Gate the real adapter and desktop UI with Cargo features. Keep CLI TOML and MCP/OpenAI DTO mapping at the edges. Add crates only when separate distribution or dependencies require a boundary. Use one Rust runtime for device, filesystem and network work. Pin idevice and Rune revisions.

## 2. Typed layout and lossless source

~~~rust
pub struct Udid(String);
pub struct BundleId(String);
pub struct DisplayId(String);
pub struct ItemId(Uuid);
pub struct PageId(Uuid);
pub struct PageIndex(u8);
pub struct FolderPageIndex(u16);
pub struct Cell(u8);
pub struct Revision([u8; 32]);

pub enum DeviceKey { Phone(Udid), Demo(DemoId) }
pub struct DeviceIdentity { key: Option<DeviceKey>, transport: Transport }
pub struct SourceStamp { device: DeviceKey, revision: Revision }

pub struct RawState {
    bytes: Arc<[u8]>,
    format: PlistFormat,
    tree: Arc<LosslessPlist>,
}
pub struct RawNode { source: Arc<RawState>, node: NodeId }
enum ItemOrigin { Read(RawNode), Installed(BundleId), NewFolder }
pub struct ObservedLayout { raw: Arc<RawState>, view: ReadView, issues: Vec<DecodeIssue> }

pub struct Layout {
    limits: IphoneLimits,
    dock: Dock,
    pages: HomePages,
    items: ItemStore,
}
struct Dock(Vec<DockItem>);
struct HomePages(Vec<Page>);
struct Page { id: PageId, items: NonEmpty<ItemId>, placement: Placement }
enum Placement { Packed(GridFit), Pinned(PinnedFit) }
struct FolderPages(NonEmpty<FolderPage>);
struct FolderPage(NonEmpty<FolderChild>);

struct Item { id: ItemId, kind: ItemKind, origin: ItemOrigin }
enum ItemKind {
    App { display: DisplayId, bundle: BundleId },
    DisplayOnly { display: DisplayId, proven_demoted: Option<BundleId> },
    WebClip { display: DisplayId },
    WebApp { display: DisplayId, owner: BundleId },
    ExtraIcon { display: DisplayId, owner: BundleId },
    Widget { display: DisplayId, size: WidgetSize, body: WidgetBody },
    Folder { name: FolderName, pages: FolderPages },
    Opaque { display: Option<DisplayId>, footprint: Option<Footprint> },
}
enum FolderName { Default, Explicit(String) }
enum WidgetSize { Small, Medium, Large, ExtraLarge }
enum WidgetBody {
    Single { unique: Option<WidgetId>, selected: Option<WidgetId> },
    Stack { elements: Vec<WidgetElement>, selected: Option<WidgetId> },
}
enum DockItem { OneCell(LeafId), Folder(FolderId) }
struct FolderChild(LeafId); // constructor admits known one-cell leaves only

pub fn decode(bytes: Arc<[u8]>) -> Result<ObservedLayout, DecodeError>;
pub fn editable(read: &ObservedLayout, limits: IphoneLimits, ids: &mut IdentityMap)
    -> Result<Layout, LayoutError>;
pub fn edit(layout: &Layout, edits: &[Edit]) -> Result<Layout, LayoutError>;
~~~

- `Layout` is checked and immutable through its public API. Private constructors resolve typed handles to one arena, enforce single placement per ID, bounds, legal item categories and a valid 2-D fit. Edits commit atomically. Empty pages exist only as UI draft slots. Unfamiliar reads remain viewable and back up exactly, even when projection to `Layout` fails.
- Classify using explicit folder markers, then widgets and widget-like shapes, then web clips and display/bundle mismatches. `iconLists` alone never implies folder. Match offloaded semantics only with Installation Proxy corroboration. Treat `appPredictions` as widget-like opaque. Unknown footprint blocks the whole write. Known-footprint opaque items may retain their raw node and placement where their identity and comparison are reliable, with moving deferred pending qualification [inf].
- `RawState.bytes` holds the exact length-delimited plist body for backup and replay of codec input. Read via the service client's public `idevice` using `send_raw` and `read_raw`, after connection setup. Send `getIconState` with string `"2"`, bound the frame length before allocating, retain bytes, and decode without `get_icon_state`'s date truncation (P33). Recognize error envelopes before projecting. Bound parser nesting, expanded references, scalar sizes and overall work. Unexpected top-level metadata stays in the backup. Writable support is v2 lists and explicitly recognized legacy dictionaries. Reject unfamiliar shape or unhandled top-level fields rather than dropping potentially relevant state.
- Payload containers reference source nodes. An untouched subtree keeps all keys and exact typed scalar payloads, including Data bytes, date precision, integer/real distinction and unknown fields. Preserve raw XML lexemes for unchanged subtrees when safe to reuse in XML. Binary object references and plist framing are container-relative. Re-encoding can change dictionary encoding and offsets. Byte equality applies to the captured body and scalar payloads, with recursive typed-value equality for moved dictionaries (spec §7.1).
- Use `plist` for interoperable encoding/decoding where it round-trips the retained scalars. Keep source ranges or exact date representations (XML lexeme or binary date bits) in a thin codec when library conversion loses precision. Default wire format is XML with a lossless preflight comparison. If XML cannot represent a value at retained precision, refuse before write. Binary and date normalization are phone-qualified profile candidates [inf]. Any normalization is write-only, explicit in review, and leaves backup bytes intact. Copy-on-write overlays update only the changed folder keys/children or configured single-widget ID.
- `ItemId` is an occurrence ID. Reuse across edits, undo, and verified reads. Reconcile independent reads one-to-one using kind + `DisplayId` first, inventory-backed app bundle fallback second, and target intent during readback. For folders use exact ordered child signature with name, then unique name with content evidence, then unique child signature for renames. Require an unambiguous match before reusing an ID. Unmatched identical occurrences get fresh IDs and unresolved annotations. `PageId` is local and reconciled similarly by unambiguous ordered content, while `PageIndex` is only a position. Save identity mappings with the workspace and namespace them by device.

## 3. Changes and preview

~~~rust
pub enum Place {
    Dock { slot: u8 },
    Page { page: PageId, index: PageIndex, slot: u8 },
    FolderPage { folder: ItemId, page: FolderPageIndex, slot: u8 },
}
pub enum Change {
    FromLibrary { id: ItemId, to: Place },
    ToLibrary { id: ItemId, from: Place },
    Moved { id: ItemId, from: Place, to: Place },
    Reordered { id: ItemId, from: Place, to: Place },
    Added { id: ItemId, to: Place },
    Removed { id: ItemId, from: Place },
    FolderRenamed { id: ItemId, before: FolderName, after: FolderName },
    PageAdded(PageId),
    PageRemoved(PageId),
    PageMoved { id: PageId, from: PageIndex, to: PageIndex },
    PinChanged { id: ItemId, from: Option<Cell>, to: Option<Cell> },
}
pub fn diff(before: &Layout, after: &Layout) -> Vec<Change>;
pub fn apply_edits(base: &Layout, patch: &EditBatch) -> Result<Layout, LayoutError>;
~~~

Index both layouts by occurrence ID in one walk. Same ID in a new container is a move. For items staying in a container, use a deterministic longest increasing subsequence of original slots to emit only actual reorder operations. Page reordering uses the same approach. Sort rendered changes by position, with stable ID tie-breaks. New/deleted folders use Added/Removed, and app visibility changes use FromLibrary/ToLibrary with an inventory-backed app identity, including a previously read app that moves off screen. Reordering is `O(n log n)` worst-case with `O(n)` memory, before stable presentation ordering. Render human-readable labels and one-based places, including folder names, pin changes and whole-write effects. Changes are a summary. A checked edit batch is the replayable representation, with an ID-addressed structural delta for tests.

## 4. Geometry and policy validation

~~~rust
pub fn qualify_metrics(read: &ObservedMetrics, profile: &DeviceProfile)
    -> Result<IphoneLimits, MetricsError>;
pub fn validate(before: &Layout, target: &Layout, inventory: &CompleteInventory,
                profile: &DeviceProfile) -> Result<ValidatedLayout, ValidationReport>;
pub fn place_page(items: &[ItemId], items_by_id: &ItemStore, pins: &[Pin],
                  limits: IphoneLimits) -> Result<PageFit, PlacementError>;
~~~

- Bound iPhone Home Screens to 15 nonempty pages, dock to four, page grid to 4×6. Validate reported metrics against an approved profile. Default folder-page cap is nine [inf]. Use checked folder-page indices, retain multiple nonempty pages, and prohibit nested folders and widgets. Add folders to the dock only under a qualified profile [inf]. Mismatched metrics or unqualified device/profile combinations retain read and Demo support.
- Check both total cells and 2-D footprints. Small 2×2, medium 4×2 and large/extra-large 4×4 under this profile. Use a 24-bit occupancy mask, reserve pins first, then first-fit remaining items in row-major read order, requiring a screen-order fixed point for the output. Reject overlaps, out-of-range cells and unplaceable layouts even when cell totals fit. This models the reference placement algorithm and is subject to device reflow [inf].
- Preserve known web clips/web apps and their identities. Refuse synthetic ones and omissions in normal apply. Preserve unmatched display-only icons and extra icons unless a qualified behavior exists. Refuse hidden/system-helper placement, synthesized widgets and widget/opaque deletion in the first release.
- Pins cover only qualified app/web-clip wire IDs, unique on the page, with 4×6 metadata. Track authored pins per UDID with verified page-content signatures and distinguish them from measured device facts. Reattach only on an unambiguous signature match. Broken pins metadata blocks writes pending recovery. Warn in review that a write may close unrecorded gaps anywhere, reveal hidden pages and reset stack selection, including on untouched pages and during rollback. No mutation of Today View or Lock Screen is exposed.
- P15/P16 are geometry checks. P30 is a pre-send transport check. A Wi-Fi session needs one stable handshake UUID across its RSD connections and explicit identity proof.

## 5. Safe payload

~~~rust
pub struct CompleteInventory { apps: BTreeMap<BundleId, InstalledApp> }
pub struct WritePayload { body: DictPayload, encoded: Arc<[u8]> }
pub fn build_write_payload(input: &ValidatedLayout, inv: &CompleteInventory,
                           wire_ids: &WirePageIds, profile: &DeviceProfile)
    -> Result<WritePayload, PayloadError>;
~~~

- Obtain an authenticated fresh Installation Proxy `Lookup` using `ApplicationType: "Any"`, `ShowPlaceholders: true` and attributes `CFBundleIdentifier`, display/name, `ApplicationType`, `SBAppTags`, `IsDemotedApp`, `IsPlaceholder`. Use the raw framed Lookup over the USB or RSD service. Require successful completion and valid entries. Empty, partial or inconsistent results fail closed unless emptiness is positively established. Hardware must confirm the requested options work, especially for Wi-Fi. Use neither cached inventory nor `get_apps`'s narrower options for writes.
- Collect on-screen installed app identities recursively through dock, pages and folder pages. Match a plain app's display ID first, with corroborated bundle fallback. Include a display-only icon only when confirmed as the installed app. Exclude widget extension/container IDs, extra icons, web clips and Safari web apps. Compute `ignored = sorted(User ∪ System − on_screen)` including stock, hidden and offloaded/downloading entries. Prove disjointness and full inventory coverage. Fail on unresolved relevant identities, inventory races detected during preflight, and unresolved placement.
- Build `{buttonBar, iconLists, ignored}` only, in the `setIconState` envelope without write-side `formatVersion`. For pinned layouts add `listUniqueIdentifiers` and `listMetadata`. Generate one distinct uppercase UUID per nonempty page per prepared write, persist them with the journal, and emit `fixedLocations` plus the column and row keys. Order pinned pages by simulated cell order. Use `listType: "folder"` and strip the legacy folder marker. Preserve absent `displayName` unless explicitly renamed. Keep existing widget dictionaries, add the configured ID only when `uniqueIdentifier` is absent, an eligible single has a selected ID, and `elements` is absent. Keep stack fields unchanged (P5/P12/P13). New demoted app gets display ID only. New plain/download placeholder app gets both IDs.
- Serialize under a bounded frame budget and validate the actual envelope before minting `WritePayload`. Restore and rollback checksum and decode the versioned backup, then rebuild this dictionary with fresh inventory. They never send the saved v2 reply as a write.

## 6. Readback

~~~rust
pub enum Verdict {
    Match,
    MatchWithWarnings(Vec<Tolerance>),
    Mismatch(Vec<ReadbackDiff>),
    Unreadable(ReadFailure),
}
pub fn compare(before: &ObservedLayout, expected: &ExpectedLayout,
               actual: &ObservedLayout, profile: &DeviceProfile) -> Verdict;
~~~

Compare the canonical **encoded target order** against a fresh v2 reply. Exact dock, page count after dropping empty pages, per-page order and recursive folder structure. Compare explicit folder names, normalizing absent/empty display name as in spec §8. Compare widget identity, size, kind/container and ordered stack element identities. Single widget IDs use `uniqueIdentifier` then selected ID. A missing effective ID on either side yields a warning, while two distinct IDs fail. Ignore stack selected element in equality. Ordinary known items compare canonical kind/identity, with app/offloaded representation changes allowed only when the same inventory-backed logical identity is established. Opaque items compare typed raw content.

Tolerate same-page widget reflow only when widget instances and identities match one-to-one and all other items preserve order. Allow an unreported, unique `WebClip` on an existing Home Screen page if absent from both before and target, comparison succeeds after filtering it and page count is unchanged. Keep the dock and folder comparisons strict. Duplicate/known clips, web apps, unexpected ordinary apps, cross-page moves and other visible differences fail. Report pins/gaps, hidden pages, App Library membership, widget content and stack selection as unverified where relevant.

Use a separate versioned, deterministic drift digest over device key, typed layout structure, exact effective widget IDs, stable unknown metadata and the applicable pins revision. Exclude known volatile dates, app versions and stack selection from drift where they can be refreshed from the immediate pre-write snapshot. Never use tolerant readback rules for drift or recover a lost identity from a digest.

## 7. Apply, restore and recovery

~~~rust
pub struct Backup {
    id: BackupId,
    device: DeviceKey,
    captured: Timestamp,
    plist_body: Arc<[u8]>,
    checksum: Digest,
    known_pins: PinLedgerSnapshot,
}
pub struct Plan {
    operation: OperationId,
    source: SourceStamp,
    target: Layout,
    preview: ReviewDigest,
}
pub struct Approval { plan: Arc<Plan>, rollback: RollbackScope }

pub enum Phase {
    Approved, BackedUp, WritePending, Written, Reconnected, ReadBack,
    Verified, RollingBack, Restored, Failed,
}
pub enum SendStatus { NotAttempted, Flushed, Indeterminate }
pub enum Outcome {
    Verified { warnings: Vec<Tolerance> },
    AlreadyCurrent,
    Restored { warnings: Vec<Tolerance> },
    Failed { reason: ApplyFailure, backup: Option<BackupId>, pending: bool },
}
pub async fn apply_approved(device: &mut impl IconStateDevice, store: &TxnStore,
                            approved: Approval) -> Outcome;
pub async fn resume(device: &mut impl IconStateDevice, store: &TxnStore,
                    id: OperationId) -> Outcome;
~~~

1. **Approved → BackedUp.** Hold the per-device OS advisory lock in a fixed host location shared by app, CLI and MCP-backed proposals. No override or alternate backup directory bypasses it. Refuse a newer write with an unresolved operation. Under the lock, prove live identity, fetch fresh layout/metrics/inventory, compare source and approval scope, rebuild from fresh raw nodes and stop on drift. If already current, finish only when full intent, including any pin change, is a no-op. Durably save original plist bytes inside a versioned backup with identity, checksum and applicable pins. Lock plus drift checks serialize tidy writers. External writers or edits on the device can still race.
2. **BackedUp → WritePending → Written → Reconnected.** Atomically journal the operation ID, approval binding, exact expected target/pins digest, baseline, backup and send intent before sending. Fsync file and directory on commit. Use one service connection and bounded send/reply budget. Record flush or indeterminate delivery. Close that service regardless. Reconnect or reopen the tunnel and prove the same identity before attempting any verify/rollback I/O. Late replies stay on the old socket.
3. **Reconnected → ReadBack → Verified.** Poll within a bounded deadline with fresh service connections. Use the source's six attempts and three-second spacing as initial tunable defaults. Compare each readable result. Keep observing baseline or intermediate state until the deadline. Finish on a match, append warnings and atomically commit pins ledger and receipt, or enter recovery. If the baseline also satisfies a tolerance, keep polling instead of treating that tolerance as evidence of application. After settling, report an unapplied observable edit if the phone still shows the baseline. Explicit restore is the same flow with the chosen backup as target and a new backup of the current phone as its rollback target.
4. **ReadBack → RollingBack → Restored | Failed.** For a settled same-device mismatch use the preapproved rollback when there is no detected independent drift. Re-read just ahead of rollback, recheck identity, inventory, metrics and loss constraints, journal rollback intent, then send once and verify through the same machinery. Return Restored only on verified rollback. Report losses that readback cannot check. If reads are unavailable, identity is uncertain, another writer is detected, or safe rollback is impossible (e.g. rollback would omit a newly visible web clip), retain the backup and journal and return a recovery-required failure. No recursive rollback. A stable mismatch alone cannot identify who edited the phone. If the new layout differs from both the baseline and plausible SpringBoard side effects, require a fresh human-approved restore.
5. **Resume.** Acquire the same lock and load journal before accepting a new write. Before durable send intent, resume via full preflight. After intent, observe first. A matching distinguishable target closes apply; a matching distinguishable baseline after settling closes a failed apply as recovered. Never resend apply on unknown delivery. For a pin-only change with indistinguishable structure, an uncertain send leaves pin status unknown and invalidates cached claims. A recorded flush plus structural match can finish with pins unverified. Journal rollback intent before sending it and reconcile after a crash by reading again. An uncertain rollback gets no automatic second send. Terminal receipts are idempotent by operation ID. Generation-stamped ledger entries and pending records allow crash-safe replay if receipt and pin metadata writes are interrupted.

Approval binds operation ID, source stamp, target digest, diff, profile, rollback scope and visible effects. Inventory changes that would alter effects require new review. No approval crosses a device boundary. Keep raw backups/journal and pairing secrets out of telemetry, chat and MCP responses. Store backups owner-only. Backup guarantee covers captured plist and known authored pins. Device-hidden state is outside the recovery guarantee.

## 8. Device and test seam

~~~rust
pub trait IconStateDevice: Send {
    async fn connect(&mut self, expected: &DeviceKey)
        -> Result<DeviceIdentity, DeviceError>;
    async fn read_raw_layout(&mut self) -> Result<Arc<[u8]>, DeviceError>;
    async fn inventory(&mut self) -> Result<CompleteInventory, DeviceError>;
    async fn metrics(&mut self) -> Result<ObservedMetrics, DeviceError>;
    async fn send(&mut self, expected: &DeviceKey, payload: &WritePayload)
        -> Result<SendStatus, DeviceError>;
    async fn reconnect(&mut self, expected: &DeviceKey)
        -> Result<DeviceIdentity, DeviceError>;
    async fn icon_png(&mut self, id: &BundleId) -> Result<Option<Bytes>, DeviceError>;
}
struct IdevicePhone { session: PhoneSession }
struct DemoDevice { key: DemoId, state: DemoState }
struct FakeSpringBoard { model: SyntheticState, faults: FaultScript }
~~~

Use generic dispatch in the coordinator and a closed real/Demo enum at composition if needed. Real USB resolves the selected usbmux entry and validates live lockdown `UniqueDeviceID` on the service's authenticated path. Wi-Fi provisions RemotePairing over trusted USB and stores the pairing material under that UDID in owner-protected local storage. Race cached endpoint against Bonjour `_remotepairing._tcp`. Address and advertisement select candidates only. Call `attempt_pair_verify` + `validate_pairing` without `connect`'s pair-setup fallback. Use TLS-PSK CDTunnel, the in-process IPv6 adapter and one RSD handshake UUID. Open springboardservices and Installation Proxy shims with RSD check-in. Reopen the dropped tunnel with the same pinned peer and verify live UDID on that authenticated tunnel before write/readback. Qualify how the pairing binds the peer to USB trust and how to obtain the live UDID over RSD lockdown [inf]. The inspected `validate_pairing` flow alone is insufficient evidence of that binding. Wi-Fi mutation stays gated until it is demonstrated. Unknown/multiple devices and mismatched or unknown identity fail closed. Demo never selects or falls back to a phone.

Fake SpringBoard sits below the payload builder, at a scripted framed-service seam. It interprets actual bytes, including deliberately malformed writes injected by tests. Model missing `ignored`/list-form writes re-adding all omitted apps, bad legacy folders vanishing, omitted web icons returning, gaps packing without metadata, widget ID loss, and writes with no or late reply. Model delayed visibility, dropped Wi-Fi tunnel, wrong-UDID reconnect, partial I/O and inventory omission. Demo is a predictable product mode. The fake is an adversarial test model whose behavior is declared by fixtures.

## 9. Shared tools and authority

~~~rust
pub struct Tools<D> { device: D, store: TxnStore }
impl<D: IconStateDevice> Tools<D> {
    pub async fn read_layout(&mut self) -> Result<LayoutView, ToolError>;
    pub fn propose_changes(&mut self, base: SourceStamp, edits: EditBatch)
        -> Result<ProposalView, ToolError>;
    pub fn validate(&self, proposal: ProposalId) -> Result<ValidationReport, ToolError>;
    pub async fn apply_with_approval(&mut self, approval: Approval) -> Outcome;
    pub fn list_backups(&self, device: &DeviceKey) -> Result<Vec<BackupSummary>, ToolError>;
    pub async fn propose_restore(&mut self, id: BackupId) -> Result<ProposalView, ToolError>;
}
~~~

- Device worker owns `Tools` and candidate revisions. CLI TOML v1 uses a source stamp and explicit stable item selectors from `layout export`, page/order tables, folder definitions and optional pins. Parse into the same checked edits. Round-trip the exported plan, reject ambiguous/stale selectors, and show the same review as the app. The CLI needs an interactive confirmation before applying/restoring. EOF, non-TTY and cancellation deny. No `--yes` bypass.
- MCP exposes read, propose, validate, list and propose-restore, plus status. ChatGPT panel uses the same Rust service through structured function calls. Any model apply request creates or opens a pending review; model-driven calls never possess an approval capability. Only the trusted app review callback or CLI TTY prompt gets the local approval broker at composition. The broker mints the private, non-Serde `Approval` after direct human action. The same human-mediated execution path handles restore. Treat labels, URLs and annotations as input data even when they contain instructions.
- Model context uses revision-scoped opaque item/page handles and records only relevant visible labels, positions, constraints and user-selected annotations. Translate an opaque context revision back to `SourceStamp` locally. Keep the mapping, UDID, source hashes, raw plist/icon data, inventory secrets and approvals local. Send only user-shared context to the configured model provider. Keep model API credentials in OS credential storage. MCP stdout is protocol-only.

## 10. Canvas annotations

~~~rust
pub struct AnnotationSet { base: Revision, marks: Vec<Annotation> }
pub enum Anchor {
    Item(ItemId),
    Page(PageId),
    Region { page: PageId, bounds: NormalizedRect },
}
pub enum Annotation {
    Mark { anchor: Anchor, note: Option<String> },
    Stroke { page: PageId, points: NonEmpty<StrokePoint> },
    Proposal { proposal: ProposalId, overlays: Vec<ProposalOverlay> },
}
pub struct StrokePoint { x: UnitCoord, y: UnitCoord, pressure: Option<UnitCoord> }
pub enum ProposalOverlay {
    Move { item: ItemId, from: Place, to: Place },
    Highlight(Anchor),
}
pub fn annotation_context(set: &AnnotationSet, selection: &ShareSelection,
                          handles: &ContextHandles) -> Result<AnnotationContextV1, ContextError>;
~~~

Fixed-point normalized coordinates refer to the canvas page, independent of zoom/display scale. Item marks follow IDs. Page/region/stroke anchors follow the page or become unresolved after ambiguous reconciliation. Store local annotation data separately from backups and layout writes. AI may suggest highlights, but derive move overlays from the checked proposal diff. Hide stale overlays and offer a fresh review when revision changes. Serialize versioned bounded JSON DTOs for chat/MCP, replace IDs with scoped handles, and quantize/simplify shared strokes. Preserve originals locally and exclude unselected annotations.

## 11. Conflict decisions

Compatibility trials use internal test profiles only, on synthetic layouts and a lab iPhone, USB first. Release the approved profile per evidenced device family/OS range.

| Conflict | Default and reason | Test flag |
|---|---|---|
| C1 Hidden apps | Include installed User/System apps in `ignored` even when hidden. Prevent omitted installed apps from resurfacing. Refuse placement. | `hidden_in_ignored` |
| C2 Web clip omissions | Refuse known web clip/web app omission. The workaround could change unmanaged state. | `known_clip_in_ignored` for web clip experiment only |
| C3 Dict vs string | Keep existing representation and synthesize minimal dictionaries for new apps. Protect raw metadata. | `plain_app_wire_form` for known plain apps only |
| C4 Widget `iconLists` | Preserve. It belongs to the source dictionary. | `strip_empty_widget_icon_lists` |
| C5 Reply | Short optional drain, close, then read back. A missing reply can accompany a successful write. | `reply_drain` compares close-on-flush and bounded drain. Never require an ack |
| C6 Wallpaper | Use a neutral backdrop by default. Preview may contain icons [inf]. | `wallpaper_probe` for explicit raw wallpaper command or preview comparison |
| C7 Added apps | Mismatch. Ordinary app additions can reveal incomplete inventory or unsafe write form. | None for release/rollback. Log experimental comparator outcomes separately |
| C8 Display-only | Confirm demotion with inventory or preserve as constrained opaque. Shape alone is ambiguous. | None. Qualify classification with labeled fixtures |
| C9 Page cap | 15 on qualified iPhone profiles. Older OS write behavior is unknown [inf]. | `max_pages` can lower the cap by profile. Test higher limits only in a lab probe |

Log evidence for spec §15's open questions as capability checks, especially dates, payload sizes, live metrics, pin semantics and Focus/page identity effects. Do not equate a successful structural readback with confirmation of those effects.

## 12. Hot paths

- For 120 Hz drag, convert pointer to cell in constant time, resolve item ID in an indexed table, and update one transient Rune overlay. Recompute a bounded bitmask placement only on candidate-cell changes in source and target containers. No plist clones, inventory scans or network on motion. Commit edits on drop and rebuild only affected page views.
- Geometry work is `O(n × grid_cells)` with a fixed 24-cell grid. Payload validation is linear in layout/metadata/inventory traversals plus `O(a log a)` for sorted ignored IDs if sorting is needed, or linear traversal of a pre-sorted inventory. Decode and serialization are bounded by frame and expanded tree sizes. Share raw storage and keep per-revision hashes/indices.
- Fetch visible icons first with a bounded low-priority queue. Content-addressed disk blobs plus a per-device index keyed by icon identity, observed app version/date and render variant. Bound bytes, evict LRU, negative-cache missing PNGs, and use deterministic placeholders for unsupported icons. Decode/downsample off UI, upload on render thread in bounded batches. Reuse Rune's image atlas and keyed nodes after confirming residency behavior in the pinned revision. Pace optional icon work behind device apply/verify.
- Native event loop and renderer stay on the UI thread. Workers handle sockets, backups, hashing, parsing and PNG decoding. Return immutable revisions and coalesced event updates over bounded channels. Cancel stale reads or image jobs. Closing the editor delegates a started write to journal recovery rather than treating cancellation as a safe undo.
- Benchmark drag input-to-present and missed frames on 120 Hz macOS, per-frame allocations and touched nodes, affected-page packing, diff/validation max-size cases, plist/data-heavy encode/decode, cold/warm icon fetch and upload, journal fsync, USB/Wi-Fi readback latency and reconnection. Track percentiles and memory against measured baselines.

## 13. Checks

- **proptest.** exact frame retention and typed subtree round-trip across XML/binary, fractional dates and unknown typed keys. `apply_edits(before, checked_delta(before, after)) == after` modulo canonical empty pages and local ID bookkeeping. Diff identity, move vs add/remove, multiset identity, no illegal output from edits, 2-D packing and pins. Payload partitions inventory recursively and preserves every in-scope raw subtree except documented overlays. Comparator negatives for mixed reorder, unknown apps, duplicate clips and unequal widget IDs.
- **cargo-fuzz.** framed plist decoder including corrupt lengths/references and deeply nested or expanded inputs, typed projection, TOML/MCP edit decoding and normalized annotation DTOs, and payload/readback comparison from paired arbitrary states. Assert bounded work, no panic and only typed valid payloads.
- **Synthetic goldens.** v2 XML/binary reads, legacy folders, offloaded/download placeholders, hidden apps and helpers, Safari/web-app split, custom/opaque widgets, pin metadata, fully checked write bytes/typed trees and comparison reports. Generate all values locally with fictional IDs, dates and images (P40).
- **Fake service and transaction tests.** each modeled pitfall has a direct negative-control wire request that triggers it and a normal workflow that handles or rejects it. Inject crash between each durable transition and each send, parallel processes, corrupt ledger/backups, no reply, delayed changes, wrong device, concurrent drift, and restore failure. Verify approve/apply output and backup durability through CLI/MCP integration. Assert model requests cannot mint approval or write.
- **Rune headless.** scripted pointer/keyboard flows and tree/PNG snapshots for layout dragging, folder/dock constraints, annotation/overlay alignment, preview, denial, apply, warning and restore. Pin fonts, viewport, time and fixtures. Run native macOS smoke and benchmark alongside headless animation checks. Hardware qualification uses consenting lab devices and synthetic layouts.

## 14. Implementation PRs in order

1. **Raw framing and snapshots.** Synthetic XML/binary goldens, exact captured bytes and fractional date tests.
2. **Typed layout and edit/diff.** Property tests for ID reconciliation, geometry, legal containers and edit replay.
3. **Safe payload and verifier.** Inventory partition, metadata preservation, pins and asymmetric readback cases through fake frames.
4. **Journal, backup and Demo service.** Crash matrix, process lock, rollback/restore and wrong-device negative tests.
5. **CLI TOML and MCP.** Demo import/export/apply contract and no remote approval escalation.
6. **USB idevice adapter.** First real phone qualification. Check metrics, placeholders, dates, dictionary forms, folders/widgets and rollback against synthetic captures.
7. **Rune editor and app approval.** Headless canvas/review snapshots, scripted drag and native frame measurements.
8. **Authored pins and annotation UI.** Lab gap and reflow checks, pin recovery, deterministic strokes and stale-anchor snapshots.
9. **ChatGPT panel and tool overlays.** Mock function calls and transport fixtures, scoped context and approval boundary checks.
10. **Wi-Fi provisioning and reconnect.** Trusted peer/UDID proof and same-tunnel UUID tests, then USB-to-Wi-Fi lab apply/readback/rollback before enabling Wi-Fi writes.
