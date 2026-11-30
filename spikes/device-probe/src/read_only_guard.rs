//! Test-only guard: the probe reads the phone and never changes it.
//!
//! The scan covers every `.rs` file under `src/`, code and comments, except
//! this file, which must name the forbidden tokens. `main.rs` includes this
//! file only under `#[cfg(test)]`, so nothing in it reaches the binary.
//!
//! This guard is a tripwire: it catches the obvious ways to add a write, and
//! its denylist is not complete. Code review is the real control.
//!
//! The probe has no raw send. If a read ever needs one, route it through a
//! single function that takes a closed enum of read-only commands, allow
//! that function here, and assert the enum's variants.

use std::path::{Path, PathBuf};

const THIS_FILE: &str = "read_only_guard.rs";

/// Methods of the idevice 0.1.68 clients the probe links (usbmuxd, lockdown,
/// SpringBoard services, RemotePairing) that send a request to the device or
/// to usbmuxd. `true`: a read the probe needs; it must be called.
/// `false`: it must not be called.
const DEVICE_METHODS: &[(&str, bool)] = &[
    // UsbmuxdConnection
    ("get_devices", true),
    ("get_device", false),
    ("get_buid", false),
    ("get_pair_record", false),
    ("connect_to_device", false),
    ("save_pair_record", false),
    ("delete_pair_record", false),
    // UsbmuxdProvider
    ("get_pairing_file", true),
    // LockdownClient
    ("get_value", true),
    ("start_session", true),
    ("set_value", false),
    ("remove_value", false),
    ("unpair", false),
    ("stop_session", false),
    ("start_service", false),
    ("start_service_with_escrow", false),
    ("pair", false),
    ("pair_once", false),
    ("enter_recovery", false),
    // SpringBoardServicesClient
    ("get_icon_state", true),
    ("get_icon_pngdata", true),
    ("get_home_screen_wallpaper_preview_pngdata", true),
    ("get_lock_screen_wallpaper_preview_pngdata", false),
    ("get_interface_orientation", false),
    ("get_homescreen_icon_metrics", false),
    ("set_icon_state", false),
    ("set_icon_state_with_version", false),
    // RemotePairingClient
    ("attempt_pair_verify", true),
    ("validate_pairing", true),
    ("create_tcp_listener", true),
    ("send_pair_verified_failed", false),
    ("send_receive_encrypted_request", false),
];

/// Substrings that must not appear anywhere in the scanned sources.
const FORBIDDEN: &[&str] = &[
    // Home Screen writes, by method or by wire command name.
    "set_icon_state",
    "setIconState",
    "iconState",
    // Raw sends and raw socket access that bypass the typed reads.
    "send_raw",
    "send_plist",
    "send_bplist",
    "send_receive",
    ".idevice",
    "\"command\"",
    "\"Command\"",
    // Install and uninstall services.
    "installation_proxy",
    "InstallationProxy",
    "installcoordination",
    "misagent",
    "afc::",
    ".install(",
    "uninstall",
    // Pairing record deletion, on the phone or on the host.
    "unpair",
    "delete_pair_record",
    "remove_value",
    "remove_file",
    ".remove(",
];

/// idevice features that add install, file or profile services.
const FORBIDDEN_FEATURES: &[&str] = &[
    "\"installation_proxy\"",
    "\"installcoordination_proxy\"",
    "\"afc\"",
    "\"misagent\"",
    "\"house_arrest\"",
    "\"full\"",
];

/// `\r\n` to `\n`, so every text check also passes on a CRLF checkout.
fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn read_normalized(path: &Path) -> String {
    normalize(&std::fs::read_to_string(path).unwrap())
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `(file name, contents)` of every scanned source file.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let scanned: Vec<(String, String)> = files
        .into_iter()
        .filter(|p| !p.ends_with(THIS_FILE))
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, read_normalized(&p))
        })
        .collect();
    let names: Vec<&str> = scanned.iter().map(|(n, _)| n.as_str()).collect();
    for expected in ["main.rs", "usb.rs", "wifi.rs", "summary.rs", "output.rs"] {
        assert!(names.contains(&expected), "scan missed {expected}");
    }
    scanned
}

/// A call of `method`: `.method(`, `Type::method(`, with optional whitespace
/// around the dot and before `(`. A lowercase qualifier is a module path
/// (`wifi::pair(`), not a call on a device client type.
fn called(src: &str, method: &str) -> bool {
    src.match_indices(method).any(|(at, _)| {
        let after = src[at + method.len()..].trim_start();
        let before = src[..at].trim_end();
        after.starts_with('(')
            && (before.ends_with('.')
                || before.strip_suffix("::").is_some_and(|path| {
                    path.chars()
                        .rev()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .last()
                        .is_some_and(char::is_uppercase)
                }))
    })
}

#[test]
fn guard_is_test_only() {
    let main = read_normalized(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs"));
    assert!(main.contains("#[cfg(test)]\nmod read_only_guard;"));
}

#[test]
fn no_forbidden_tokens() {
    for (name, src) in sources() {
        for token in FORBIDDEN {
            assert!(!src.contains(token), "{name} contains forbidden `{token}`");
        }
    }
}

#[test]
fn device_calls_are_exactly_the_allowed_reads() {
    let sources = sources();
    for (method, allowed) in DEVICE_METHODS {
        let users: Vec<&str> = sources
            .iter()
            .filter(|(_, src)| called(src, method))
            .map(|(name, _)| name.as_str())
            .collect();
        if *allowed {
            assert!(!users.is_empty(), "allowed read `{method}` is unused");
        } else {
            assert!(users.is_empty(), "{users:?} call `{method}`");
        }
    }
}

#[test]
fn wifi_read_never_pair_setups() {
    let (_, wifi) = sources().into_iter().find(|(n, _)| n == "wifi.rs").unwrap();
    let start = wifi
        .find("pub async fn read(")
        .expect("wifi::read not found");
    let read_path = &wifi[start..];
    // Pair-setup is `RemotePairingClient::connect(file, pin_callback)` or
    // `pair(..)`; both take a PIN callback closure.
    for token in ["async ||", "|| async", ".pair(", "into_client("] {
        assert!(!read_path.contains(token), "wifi-read contains `{token}`");
    }
}

#[test]
fn no_write_capable_idevice_features() {
    let manifest = normalize(include_str!("../Cargo.toml"));
    let line = manifest
        .lines()
        .find(|l| l.starts_with("idevice ="))
        .unwrap();
    assert!(line.contains("default-features = false"));
    for feature in FORBIDDEN_FEATURES {
        assert!(!line.contains(feature), "idevice feature {feature} enabled");
    }
}

#[test]
fn crlf_sources_are_normalized() {
    assert_eq!(normalize("a\r\nb\n"), "a\nb\n");
    assert!(
        normalize("#[cfg(test)]\r\nmod read_only_guard;")
            .contains("#[cfg(test)]\nmod read_only_guard;")
    );
}

#[test]
fn call_check_tolerates_whitespace_and_qualified_calls() {
    for src in [
        "c.set_value(1)",
        "c.set_value (1)",
        "c\n    .set_value\n    (1)",
        "c. set_value(1)",
        "LockdownClient::set_value(&mut c, 1)",
        "Self::set_value (c)",
    ] {
        assert!(called(src, "set_value"), "{src}");
    }
    assert!(!called("fn set_value(&self)", "set_value"));
    assert!(!called("c.set_value_later(1)", "set_value"));
    assert!(!called("c.reset_value(1)", "set_value"));
    assert!(!called("wifi::pair(&t)", "pair"));
    assert!(!called("// set_value is forbidden", "set_value"));
    assert!(!called("let f = c.set_value;", "set_value"));
}
