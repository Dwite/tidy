//! The `tidy` binary itself, as a process: its real terminal check. A test process has no
//! terminal on stdin, so `apply` must refuse, and write nothing.

mod common;

use std::process::{Command, Stdio};

use common::{Scratch, golden};

fn tidy(root: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tidy"))
        .args(args)
        .arg("--root")
        .arg(root)
        .stdin(Stdio::null())
        .env_remove("TIDY_HOME")
        .output()
        .expect("the tidy binary runs")
}

#[test]
fn apply_in_a_process_with_no_terminal_refuses_and_writes_nothing() {
    let root = Scratch::new("binary");
    let golden = golden();
    let golden = golden.to_str().unwrap();

    let before = tidy(root.path(), &["demo", "read"]);
    assert!(before.status.success());

    let applied = tidy(root.path(), &["demo", "apply", golden]);
    assert_eq!(applied.status.code(), Some(1));
    let (out, err) = (
        String::from_utf8_lossy(&applied.stdout),
        String::from_utf8_lossy(&applied.stderr),
    );
    assert!(out.starts_with("7 change(s):"), "{out}");
    assert!(err.contains("needs a terminal"), "{err}");

    let after = tidy(root.path(), &["demo", "read"]);
    assert_eq!(after.stdout, before.stdout, "something was written");
}

#[test]
fn the_binary_exits_two_on_a_bad_command_line() {
    let root = Scratch::new("binary-usage");
    let ran = tidy(root.path(), &["frobnicate"]);
    assert_eq!(ran.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&ran.stderr).contains("frobnicate"));
}

#[test]
fn approve_in_a_process_with_no_terminal_refuses_and_leaves_the_request_waiting() {
    let root = Scratch::new("binary-approve");
    // Nothing was filed, so the request is unknown: the refusal for a missing terminal comes
    // first, before the queue or the phone is opened.
    let ran = tidy(root.path(), &["demo", "approve", "r-0000000000000001"]);
    assert_eq!(ran.status.code(), Some(1));
    let err = String::from_utf8_lossy(&ran.stderr);
    assert!(err.contains("needs a terminal"), "{err}");
    assert!(!root.path().join("demo").join("requests").exists());
}
