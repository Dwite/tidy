//! The command line around the engine: usage, refusals and the Demo's own commands. None of it
//! needs a phone or writes to one.

mod common;

use common::{Scratch, Script, golden, tidy, tidy_with};

#[test]
fn help_and_version_print_and_exit_zero() {
    let root = Scratch::new("help");
    let help = tidy(root.path(), &["--help"], &[]);
    assert_eq!(help.code, 0);
    for word in [
        "read", "plan", "apply", "backups", "restore", "mcp", "approve", "demo", "--demo",
    ] {
        assert!(help.out.contains(word), "{word}: {}", help.out);
    }
    let version = tidy(root.path(), &["--version"], &[]);
    assert_eq!(version.code, 0);
    assert!(version.out.starts_with("tidy "), "{}", version.out);
}

#[test]
fn a_command_line_that_does_not_parse_exits_two_and_points_to_help() {
    let root = Scratch::new("usage");
    for args in [
        &["frobnicate"][..],
        &["plan"],
        &["read", "--format", "xml"],
        &["--glitch", "read"],
    ] {
        let ran = tidy(root.path(), args, &[]);
        assert_eq!(ran.code, 2, "{args:?}: {}", ran.err);
        assert!(ran.err.starts_with("error: "), "{}", ran.err);
        assert!(ran.err.contains("tidy --help"), "{}", ran.err);
        assert_eq!(ran.out, "");
    }
}

#[test]
fn write_commands_refuse_a_real_phone_before_they_open_one() {
    // No `--demo`: the phone would be a real one. Nothing is opened, asked or written, with a
    // phone or without one.
    let root = Scratch::new("real");
    let golden = golden();
    for args in [
        &["apply", golden.to_str().unwrap()][..],
        &["restore"],
        &["restore", "apply-1"],
    ] {
        let ran = tidy_with(root.path(), args, Script::person(&["apply 1", "restore 1"]));
        assert_eq!(ran.code, 1, "{args:?}: {}", ran.out);
        assert!(
            ran.err.contains("cannot write to a real phone"),
            "{}",
            ran.err
        );
        assert_eq!(ran.asked.len(), 0, "asked on a real phone");
        assert_eq!(ran.out, "");
    }
    // It made no file either.
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn a_missing_or_wrong_layout_file_is_a_failure_with_a_reason() {
    let root = Scratch::new("file");
    let dir = root.path().join("files");
    std::fs::create_dir_all(&dir).unwrap();
    let missing = tidy(
        root.path(),
        &["demo", "plan", dir.join("none.toml").to_str().unwrap()],
        &[],
    );
    assert_eq!(missing.code, 1);
    assert!(
        missing.err.contains("cannot read the layout file"),
        "{}",
        missing.err
    );

    let bad = dir.join("bad.toml");
    std::fs::write(
        &bad,
        "version = 1\n[[page]]\nitems = [\"app.tidy.demo.nothing\"]\n",
    )
    .unwrap();
    let ran = tidy(root.path(), &["demo", "plan", bad.to_str().unwrap()], &[]);
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("names no item"), "{}", ran.err);

    // A file for another phone is refused, whatever else it says.
    let other = dir.join("other.toml");
    let golden = std::fs::read_to_string(golden()).unwrap();
    std::fs::write(
        &other,
        golden.replace("00000000-0000000000000000", "00000000-0000000000000001"),
    )
    .unwrap();
    let ran = tidy(root.path(), &["demo", "plan", other.to_str().unwrap()], &[]);
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("another phone"), "{}", ran.err);

    // The golden file is for the Demo phone.
    let ran = tidy(root.path(), &["demo", "plan", golden_path().as_str()], &[]);
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert!(ran.out.starts_with("7 change(s):"), "{}", ran.out);
}

fn golden_path() -> String {
    golden().to_str().unwrap().to_owned()
}

#[test]
fn read_prints_the_demo_phone_in_all_three_forms() {
    let root = Scratch::new("read");
    let text = tidy(root.path(), &["demo", "read"], &[]);
    assert_eq!(text.code, 0, "{}", text.err);
    assert!(text.out.contains("Page 4"), "{}", text.out);
    assert!(text.out.contains("[widget, large]"), "{}", text.out);

    let json = tidy(root.path(), &["--demo", "read", "--format", "json"], &[]);
    assert_eq!(json.code, 0, "{}", json.err);
    let v: serde_json::Value = serde_json::from_str(&json.out).expect("JSON");
    assert_eq!(v["pages"].as_array().map(Vec::len), Some(4));
    // The view a model gets: no phone id, no device name.
    assert!(!json.out.contains("00000000-0000000000000000"));

    let toml = tidy(root.path(), &["demo", "read", "--format", "toml"], &[]);
    assert!(toml.out.contains("version = 1"), "{}", toml.out);
}

#[test]
fn demo_status_and_reset_work_with_no_history() {
    let root = Scratch::new("demo");
    let status = tidy(root.path(), &["demo"], &[]);
    assert_eq!(status.code, 0, "{}", status.err);
    assert!(status.out.contains("simulated phone"), "{}", status.out);
    assert!(status.out.contains("4 page(s)"), "{}", status.out);
    let reset = tidy(root.path(), &["demo", "reset"], &[]);
    assert_eq!(reset.code, 0, "{}", reset.err);
}

#[test]
fn a_command_with_no_root_says_where_to_set_one() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut term = Script::pipe();
    let code = tidy_cli::run(
        ["demo", "read"],
        tidy_cli::Env {
            out: &mut out,
            err: &mut err,
            terminal: &mut term,
            pace: tidy_cli::Pace::real(),
            default_root: None,
        },
    );
    assert_eq!(code, 2);
    assert!(String::from_utf8(err).unwrap().contains("--root"));
}
