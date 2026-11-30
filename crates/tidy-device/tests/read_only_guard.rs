//! Tripwire: tidy-device reads the phone and never changes it.
//!
//! This scans every `.rs` file under `src/`, code and comments, plus the crate manifest and the
//! `tidy-core` device port. It is a tripwire, not a proof: it catches the obvious ways to add a write, and
//! its lists are not complete. Code review is the real control. The write path is a later PR and needs the
//! user's approval. When that PR lands it changes this test on purpose.
//!
//! What it holds:
//! - No write command name or write-capable `idevice` call in the sources.
//! - `Command` has exactly the read variants, and `command.rs` holds no string literal outside a list of
//!   read command names, request keys and values.
//! - Raw sends exist in `usb.rs` only, and framed requests go out from `session.rs` only.
//! - `idevice` has no feature that adds install, file or profile services.
//! - The `Device` port has no send method.

use std::path::{Path, PathBuf};

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn read(path: &Path) -> String {
    normalize(&std::fs::read_to_string(path).unwrap())
}

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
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

/// `(file name, contents)` of every file under `src/`.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(&manifest_dir().join("src"), &mut files);
    let all: Vec<(String, String)> = files
        .iter()
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                read(p),
            )
        })
        .collect();
    let names: Vec<&str> = all.iter().map(|(n, _)| n.as_str()).collect();
    for expected in [
        "command.rs",
        "usb.rs",
        "session.rs",
        "frame.rs",
        "backup.rs",
        "lib.rs",
    ] {
        assert!(names.contains(&expected), "scan missed {expected}");
    }
    all
}

fn source(name: &str) -> String {
    sources().into_iter().find(|(n, _)| n == name).unwrap().1
}

/// Substrings that must not appear in any scanned file.
const FORBIDDEN: &[&str] = &[
    // The Home Screen write, by wire name, by method name and by request key.
    "setIconState",
    "set_icon_state",
    "SetIconState",
    "iconState",
    // Other writes that `idevice` or SpringBoard offer.
    "setHomeScreen",
    "set_value",
    "remove_value",
    "unpair",
    "delete_pair_record",
    "save_pair_record",
    "pair_once",
    "enter_recovery",
    "\"Install\"",
    "\"Uninstall\"",
    "\"Upgrade\"",
    "\"Archive\"",
    "\"Restore\"",
    "\"Remove\"",
    "\"Browse\"",
    "uninstall",
    "installcoordination",
    "misagent",
    "afc::",
    // Typed idevice calls that hide a raw frame or send a plist of their own.
    "send_plist",
    "send_bplist",
    "send_raw_vectored",
    "send_raw_with_progress",
];

/// Every string literal `command.rs` may hold: command names, request keys and request values.
const ALLOWED_COMMAND_LITERALS: &[&str] = &[
    // SpringBoard
    "command",
    "getIconState",
    "formatVersion",
    "2",
    "getIconPNGData",
    "bundleId",
    "getHomeScreenWallpaperPNGData",
    "getHomeScreenIconMetrics",
    // Installation Proxy Lookup
    "Command",
    "Lookup",
    "ClientOptions",
    "ApplicationType",
    "Any",
    "ShowPlaceholders",
    "ReturnAttributes",
    "CFBundleIdentifier",
    "CFBundleDisplayName",
    "CFBundleName",
    "SBAppTags",
    "IsDemotedApp",
    "IsPlaceholder",
    // The panic text of an XML write to a Vec.
    "an XML plist write to a Vec cannot fail",
];

/// The string literals of `src`, without escapes handling beyond `\"`. Comments are skipped.
fn string_literals(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        let line = line.split("//").next().unwrap();
        let mut rest = line;
        while let Some(start) = rest.find('"') {
            let after = &rest[start + 1..];
            let mut end = None;
            let mut escaped = false;
            for (i, c) in after.char_indices() {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    end = Some(i);
                    break;
                }
            }
            let Some(end) = end else { break };
            out.push(after[..end].to_owned());
            rest = &after[end + 1..];
        }
    }
    out
}

#[test]
fn no_forbidden_tokens_in_the_sources() {
    for (name, src) in sources() {
        for token in FORBIDDEN {
            assert!(!src.contains(token), "{name} contains forbidden `{token}`");
        }
    }
}

#[test]
fn the_device_port_has_no_send_method() {
    let core = read(&manifest_dir().join("../tidy-core/src/device.rs"));
    // Only the doc test module of the port may name the tokens, and it does not.
    for token in [
        "setIconState",
        "set_icon_state",
        "send_icon_state",
        "fn send",
    ] {
        assert!(
            !core.contains(token),
            "tidy-core device.rs contains `{token}`"
        );
    }
}

#[test]
fn command_is_a_closed_set_of_reads() {
    let src = source("command.rs");
    let start = src.find("pub enum Command {").expect("Command enum");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").unwrap()];
    let variants: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//") && !l.starts_with('#') && !l.is_empty())
        .skip(1)
        .map(|l| l.split(['(', ',']).next().unwrap())
        .collect();
    assert_eq!(
        variants,
        [
            "GetIconState",
            "GetIconPng",
            "GetWallpaper",
            "GetMetrics",
            "LookupApps"
        ]
    );
}

#[test]
fn command_literals_are_the_allowed_reads() {
    for lit in string_literals(&source("command.rs")) {
        assert!(
            ALLOWED_COMMAND_LITERALS.contains(&lit.as_str()),
            "command.rs holds the literal {lit:?}. If it is a new read, add it to the list in this test. \
             If it is a write, it does not belong in this PR."
        );
    }
}

#[test]
fn raw_io_happens_in_one_place_each() {
    for (name, src) in sources() {
        if name != "usb.rs" {
            for token in [".send_raw(", ".read_raw(", ".idevice"] {
                assert!(!src.contains(token), "{name} contains `{token}`");
            }
        }
        if name != "session.rs" && name != "frame.rs" {
            assert!(!src.contains("write_frame("), "{name} calls write_frame");
        }
    }
    // The one place that frames and writes a request takes a `Command`, never raw bytes of its own.
    let session = source("session.rs");
    assert_eq!(session.matches("write_frame(&mut wire").count(), 1);
    assert!(session.contains("write_frame(&mut wire, &command.xml())"));
}

#[test]
fn idevice_has_no_write_capable_features() {
    let manifest = normalize(include_str!("../Cargo.toml"));
    let line = manifest
        .lines()
        .find(|l| l.starts_with("idevice ="))
        .unwrap();
    assert!(line.contains("default-features = false"));
    assert!(line.contains("version = \"=0.1.68\""));
    for feature in [
        "installation_proxy",
        "installcoordination_proxy",
        "afc",
        "misagent",
        "house_arrest",
        "mobilebackup2",
        "restore",
        "pair",
        "full",
        "debug_proxy",
        "remote_pairing",
    ] {
        assert!(
            !line.contains(&format!("\"{feature}\"")),
            "idevice feature {feature} enabled"
        );
    }
}

#[test]
fn the_guard_helpers_work() {
    assert_eq!(normalize("a\r\nb"), "a\nb");
    assert_eq!(
        string_literals(r#"x("a", "b\"c"); // "no""#),
        ["a", "b\\\"c"]
    );
    assert_eq!(string_literals("let n = 1; // \"x\"").len(), 0);
}
