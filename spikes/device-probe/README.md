# device-probe (read-only spike)

`device-probe` checks that the [`idevice`](https://github.com/jkcoxson/idevice) crate can read a real iPhone Home Screen from macOS, over USB and over Wi-Fi.

The probe is read-only. It never sends `setIconState` and has no code path that changes the Home Screen. A unit test (`never_calls_set_icon_state`) fails if a module calls `set_icon_state*`. The only state it creates on the phone is the RemotePairing host record from `wifi-pair`, the same kind of record that tapping **Trust** creates.

## Dependency pin

`idevice = "=0.1.68"` from crates.io (git tag `v0.1.68`, commit `d32c8189c51c2789496b0768039419c3705498c3`), default features off, features `aws-lc usbmuxd springboardservices remote_pairing rsd tunnel_tcp_stack tcp`. `Cargo.lock` is committed.

Bonjour browsing uses `mdns-sd` (pure Rust). The `idevice` `mdns` feature only computes auth tags; it does not browse.

## Build

The crate has its own empty `[workspace]` table, so it builds alone. The repo workspace excludes `spikes/*`.

```sh
cd spikes/device-probe
cargo build
cargo test
```

## Commands

| Command | Path | Output |
| --- | --- | --- |
| `list [--show-udid]` | usbmuxd `ListDevices`, then lockdown per device | UDID (redacted unless `--show-udid`), name, iOS version, build, model, connection type |
| `read [--udid X] [--via any\|usb\|network] [--format-version N]` | usbmuxd → lockdown session → `com.apple.springboardservices` → `getIconState` | `out/<timestamp>.plist` (binary) and `out/<timestamp>.xml.plist`, summary, timings |
| `icons [--udid X] <bundle-id>...` | same service, `getIconPNGData` | `out/icons-<timestamp>/NNN.png` in argument order, size and timing per icon |
| `wallpaper [--udid X]` | same service, `getWallpaperPreviewImage homescreen` | `out/wallpaper-<timestamp>.png` |
| `wifi-pair [--transport usb\|wifi]` | one-time RemotePairing setup | RPPairing keys file |
| `wifi-read [--pairing-file P] [--addr ip:port] [--format-version N]` | Bonjour `_remotepairing._tcp` → pair-verify → `createListener` → TLS-PSK + CDTunnel → userspace TCP (jktcp) → RSD → `com.apple.springboardservices.shim.remote` → `getIconState` | `out/<timestamp>-wifi.plist`, summary, per-step timings |

`--udid` takes the full UDID or a unique suffix. `--via network` picks a usbmuxd Wi-Fi entry (Finder: "Show this iPhone when on Wi-Fi"); that is the legacy Wi-Fi path and needs no extra pairing.

The summary prints counts and Apple's key names only: dock count, page count, items per page, apps, folders (pages and items inside), widgets by `gridSize`, and a histogram of item key sets. It never prints bundle ids or folder names.

## Privacy

`out/` holds the user's Home Screen layout, icons and wallpaper. Git ignores `spikes/device-probe/out/`. Do not commit or paste its files.

The RPPairing keys file holds a private key. It lives outside the repo, by default at `~/Library/Application Support/tidy/device-probe/rp_pairing_file.plist`, with mode `0600`.

## Wi-Fi setup (iOS 17+)

`wifi-read` needs a RemotePairing host record on the phone. Create it once:

1. Connect the iPhone by USB, unlock it, and tap **Trust** if the phone asks.
2. Run `cargo run -- wifi-pair`. The command writes the keys file. Upstream idevice says the trusted USB link needs no PIN; this is untested here.
3. Disconnect USB. Keep the iPhone unlocked on the same Wi-Fi network as the Mac.
4. Run `cargo run -- wifi-read`.

`wifi-pair --transport wifi` pairs without USB through `_remotepairing._tcp` and asks for the PIN that the phone shows. This variant is untested.

To remove the record, delete the keys file. The phone keeps the host entry `tidy-device-probe` until you reset trust (Settings → General → Transfer or Reset iPhone → Reset → Reset Location & Privacy).

## Findings (2026-11-30, macOS 27.2.1, Apple Silicon)

- No iPhone was attached over USB. `list` returned 0 usbmuxd entries. `read`, `icons`, `wallpaper` and `wifi-pair` stop with "no matching device in usbmuxd". Their device-side behaviour is untested.
- usbmuxd did not list the phone as a network entry, although the phone was on the same Wi-Fi.
- The phone advertised `_remotepairing._tcp` (TXT `ver=26`). `wifi-read` with a throwaway, unpaired key reached the phone over Wi-Fi: Bonjour discovery, TCP connect and the RPPairing handshake worked, and pair-verify failed with `Pair verify failed`, as expected for an unknown key. The tunnel, RSD and SpringBoard shim steps after pair-verify are untested.

## idevice API gaps found

- `SpringBoardServicesClient::get_icon_state` returns a parsed `plist::Value` and truncates dates to whole seconds. There is no way to get the raw reply bytes. The saved `.plist` files are re-serialised, not byte-exact.
- If the device replies with an error dictionary, `get_icon_state` returns `UnexpectedResponse("device returned error in icon state response")` and drops the device's error text.
- `RpPairingFile::read_from_file` reports a missing file as `device socket io failed`.
- The `mdns` feature does not browse Bonjour. A client must bring its own browser.
- The probe does not reuse the Mac's own Xcode/CoreDevice RemotePairing record (idevice has no access to it). It needs its own host record.
