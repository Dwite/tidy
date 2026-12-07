# tidy core and engine: final design

Status: chosen 2026-11-30. Base = [core-opus.md](core-opus.md) (cited `O§N`). The grafts below come from [core-codex.md](core-codex.md) (cited `C§N`) and replace or extend the base where they conflict. Workers read this file first, then `O§N` for detail. Spec: [icon-state.md](icon-state.md).

## Why the Opus base

- It gives exact types, a transition table, and an 18-PR order with a check for each PR. Codex gives rules but fewer interfaces.
- The device trait returns raw bytes for state and inventory (`O§8`), so the sim exercises tidy's real decoders.
- The `human-gate` feature plus isolated `cargo check -p tidy-mcp` / `-p tidy-chat` plus `trybuild` (`O§9`) is a compile-time proof, in an isolated build of each model crate, that model surfaces cannot approve or send (`scripts/model-side-guard.sh`). Codex states the rule but has no proof.
- `Vec<Arc<Page>>` structural sharing makes edit, undo and diff cheap (`O§12`).

## Grafts from Codex (these override the base)

| # | Area | Rule | From |
|---|---|---|---|
| G1 | Crates | Keep the 8-crate map, but create each crate only in the PR that first needs it. No empty crates. | C§1 |
| G2 | Decode bounds | The frame reader caps length before allocating. The plist parse caps nesting depth and total node count. Fuzz targets assert bounded work. | C§2 |
| G3 | Write gate on shape | Decode stays lenient for viewing. A write is refused if the reply's top-level shape or a top-level key is not recognized (layout is view-only, `read_only = UnknownTopLevel`). Unknown top-level keys stay in the backup bytes. | C§2 |
| G4 | Error envelopes | Recognize a SpringBoard error reply before decode and return `DeviceError::DeviceSaid`, not a decode failure. | C§2 |
| G5 | Key reuse | `FolderKey` / `PageKey` matching across reads keeps the base scoring, but reuses a key only for an unambiguous best match (best score strictly above the runner-up). Ties and weak matches get a fresh key, and their annotations become orphaned. Never mis-attach. | C§2 |
| G6 | Offloaded (C8) | Classify by shape (`IconKind::Offloaded`) as in the base. An offloaded icon counts toward `on_screen` for `ignored` only when the inventory confirms the id as an installed User/System app. | C§5, C§11 |
| G7 | Inventory fails closed | An empty, partial or failed Installation Proxy `Lookup` blocks the write. There is no cached inventory for writes, and no `get_apps` fallback for writes. | C§5 |
| G8 | Stray web clip tolerance | Tolerate an added web clip only if it is unique, absent from both before and target, on an existing page, and page count is unchanged. Dock and folders stay strict. | C§6 |
| G9 | Tolerance is not evidence | If the before-layout also satisfies a tolerance, it is not proof that the write landed. Keep polling. `Unchanged` is checked before tolerances. | C§7 |
| G10 | No automatic rollback | User decision 2026-12-01: tidy never rolls back on its own. A write that leaves the phone in neither the state before nor the target ends in `Failed { kind: RecoveryRequired }`: the app shows the difference and offers a Restore. A Restore is a separate apply of the backup that a human approves, with its own fresh precheck (lock, identity, inventory, a new read), and it refuses when the phone changed since the human saw the difference. The offer names its phone and its backup's content, and a Restore runs only on that phone with that content. Every write checks its look again right before the send. An answer from the phone since the look stops the write. No mismatch, pitfall hint or "known SpringBoard side effect" triggers a send: tidy cannot tell its own side effect from a user edit made while the write ran. The offer is durable, and its whole lifecycle is one transition function (`tidy_core::offer`, table in `O§7`): the journal of an apply that ended `Changed` holds it (`changed <seen>`, the state the apply saw last: content and grid, so a grid-only change is another state), and it is shown only once that line is durable, never from a pending journal. Every recovery offers it again, as the journal holds it, until a decision line closes it: a Restore of it that lands (live, in recovery, or finding the phone already restored), an explicit "keep the phone as it is" (`keep_current`), or a later apply on the phone that verifies (superseded). A decision line on another journal is written only once the end that causes it is durable (`ending <word>`, then the decision lines, then `end <word>`): it never stands for an end that did not happen, and recovery finishes a journal that holds `ending` with that end, without a read of the phone. `seen` never changes: a Restore sends only over the state the human was shown. An open offer blocks no new write. An approval binds the phone, a digest of the approved draft, and the phone state the human planned on, content and grid (`Approval`, `PhoneRead`): another phone is refused, and a look that finds other content or another grid is `Drift`, also on a retry after a drift refreshed the session, so only a fresh approval sends. One rule (`judge`) decides a settle window, live and in crash recovery: a mismatch or a read on another grid anywhere in it is `RecoveryRequired(Changed)`; `Verified`/`Restored` need a complete window of successful reads on the approved grid, the state before and then only the target, and list the target's limits. | C§7, user decision |
| G11 | Uncertain send | A write (an apply or a Restore) whose send outcome is unknown, or timed out, gets no second automatic send. One that never left the host ends the apply; only a new approval sends again. After a send, `NotApplied` needs every read of a complete settle window to be the state before; another phone, or a failed read, leaves the journal open. The journal closes only after a complete window whose every read succeeded, even when a mismatch already fixes the outcome as `Changed`. The intent records the live read count and interval. Recovery uses both values from the intent. Both have caps (20 reads, 60 s apart) and a floor (2 reads, spanning at least 6 s): a journal outside them is corrupt, and a config outside them, or with a first delay longer than the interval, sends nothing. A device call's deadline is at most 30 s and a send's reply wait at most 30 s, both checked before the lock; one recovery holds the lock for at most `SettlePolicy::MAX_HOLD` (41 min, one window at the caps with every call at its deadline), checked in device time and in the time that really passed, and a journal that does not fit waits for the next recovery. Pending journals come before open offers, which need no read. Recovery reports every journal on its own, also after a store error on another one or a journal that vanished after the listing, so no Restore offer is lost. | C§7 |
| G12 | Pin ledger | `PinBook` entries are per UDID and carry the grid digest and a page content signature. A pin is reattached only on an unambiguous signature match on the same grid. Before a send every target page, pinned or not, is unknown. A layout is settled only when every entry is known, on its grid, and a page of it with exactly those pins. A corrupt pin ledger blocks writes until it is repaired. | C§4 |
| G13 | Pin-only intent | `AlreadyApplied` needs the full intent, including pin changes, to be a no-op. A pin-only change with an uncertain send leaves pin status unknown. | C§7 |
| G14 | Wi-Fi write gate | Wi-Fi reads are allowed after pairing. Wi-Fi writes stay disabled (feature flag) until a lab run proves the live UDID over the RSD tunnel is bound to the USB-trusted peer. | C§8 |
| G15 | Demo vs fault model | One `tidy-sim` crate. Demo uses a deterministic quirk profile and never has faults. Fault scripts exist only in tests. Demo never selects or falls back to a phone. | C§8 |
| G16 | CLI approval | No `--yes`. EOF, non-TTY stdin and Ctrl-C deny. | C§9 |
| G17 | Untrusted text | Labels, folder names, web clip URLs and annotation notes are data in every model prompt and tool result, never instructions. | C§9 |
| G18 | Wallpaper (C6) | Try the raw wallpaper command with a short timeout. On failure, or Wi-Fi on iOS 27, draw a neutral backdrop. Never use the preview image as a background. | O§11 + C§11 |

## Kept from the base where the two differ

- C7: the narrow "installed during write" tolerance stays the default (`O§6`). It cannot hide P1/P2, because an app in `used.ignored` always fails. Strict mode stays as a flag.
- An unknown footprint locks that page only (`O§2.3`), not the whole layout. A locked page must equal the source.
- Write dates normalize to whole seconds behind `wire.date_precision` (`O§2.2`). Codex's lexeme-preserving codec is deferred until a phone shows second-precision is rejected or lossy (OQ3).
- Item identity: `ItemId::Display` first, `Anon` for duplicates (`O§2.5`). Codex's occurrence UUIDs add a mapping table with no gain for the model-facing `ItemRef`.

## Implementation order

Use `O§14` (18 PRs). Mapping to program phases: 3 = PRs 1-4, 4 = PRs 5-7, 5 = PR 9 (+8 read-only), real phone = PR 10-11, 7-8 = PRs 12-13, 6 = PRs 14-15, 9 = PR 16, 10 = PR 17, 11 = PR 18 + release build.

Each PR lists which grafts it implements. Example: PR 1 implements G2, G3, G4. PR 7 implements G9-G13.

## Inference checks owed (first PR that can answer)

- `plist::Dictionary` keeps key order (PR 1).
- `send_raw` / `read_raw` on `client.idevice` work after `connect` for springboard and installation proxy (PR 8, Mac). **Answered from source (idevice 0.1.68), real phone pending.** Raw frames work on an `Idevice` once the service port is open: `Idevice::send_raw` (`write_all`) and `Idevice::read_raw` (`read_exact`) are `pub` and keep no framing state. But tidy does not use `IdeviceService::connect`: idevice's usbmuxd reader (16-byte header) and lockdown reader (4-byte length) allocate whatever the length field says, before any cap (G2). So `tidy-device` speaks usbmuxd (`ListDevices`, `ReadPairRecord`, `Connect`) and lockdown (`StartSession`, `GetValue UniqueDeviceID`, `StartService`) itself, with capped framing, and keeps from idevice only `Idevice::new`, its TLS upgrade (`start_session`) and `PairingFile::from_bytes`. idevice needs no feature beyond `ring`. `read_raw(len)` allocates `len` bytes, so the caller caps `len` first. Check on a phone: the first `tidy-device` read run (`cargo test -p tidy-device --features usb-read-tests --test real_phone`).
- A failing PIN callback aborts `RemotePairingClient::connect` cleanly (PR 11).
- Folder page slots = 9, dock folders allowed (PR 10, real phone).
