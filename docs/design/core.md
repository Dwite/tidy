# tidy core and engine: final design

Status: chosen 2026-11-30. Base = [core-opus.md](core-opus.md) (cited `O§N`). The grafts below come from [core-codex.md](core-codex.md) (cited `C§N`) and replace or extend the base where they conflict. Workers read this file first, then `O§N` for detail. Spec: [icon-state.md](icon-state.md).

## Why the Opus base

- It gives exact types, a transition table, and an 18-PR order with a check for each PR. Codex gives rules but fewer interfaces.
- The device trait returns raw bytes for state and inventory (`O§8`), so the sim exercises tidy's real decoders.
- The `human-gate` feature plus isolated `cargo check -p tidy-mcp` / `-p tidy-chat` plus `trybuild` (`O§9`) is a compile-time proof that model surfaces cannot approve. Codex states the rule but has no proof.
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
| G10 | Rollback precheck | Before a rollback send, re-read the phone and recheck identity and inventory. If the phone differs from both before and target beyond the tolerances (another writer or a user edit), do not auto-rollback. End in `Failed { kind: RecoveryRequired }` and offer a human-approved Restore. | C§7 |
| G11 | Uncertain rollback | A rollback whose send outcome is unknown gets no second automatic send. | C§7 |
| G12 | Pin ledger | `PinBook` entries are per UDID and carry a page content signature. A pin is reattached only on an unambiguous signature match. A corrupt pin ledger blocks writes until it is repaired. | C§4 |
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
- `send_raw` / `read_raw` on `client.idevice` work after `connect` for springboard and installation proxy (PR 8, Mac). **Answered from source (idevice 0.1.68), real phone pending.** Yes. `IdeviceService::connect` runs lockdown `start_session`, `start_service`, and the TLS upgrade when the service asks for it. It then calls `from_stream`, which only wraps the `Idevice`. No framing state is kept, so the socket is ready for raw bytes. `Idevice::send_raw` (`write_all`) and `Idevice::read_raw` (`read_exact`) are `pub`, and the `idevice` field of `SpringBoardServicesClient` and `InstallationProxyClient` is `pub`. The typed calls frame the same way (4-byte big-endian length, then the plist), so raw frames interoperate. Two cautions: `read_raw(len)` allocates `len` bytes before reading, so the caller caps `len` first (G2); and the `installation_proxy` cargo feature is not needed, because `IdeviceService` is public and a 10-line type connects to `com.apple.mobile.installation_proxy`. Check on a phone: the first `tidy-device` read run (`cargo test -p tidy-device --test real_phone -- --ignored`).
- A failing PIN callback aborts `RemotePairingClient::connect` cleanly (PR 11).
- Folder page slots = 9, dock folders allowed (PR 10, real phone).
