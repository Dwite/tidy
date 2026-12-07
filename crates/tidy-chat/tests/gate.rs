//! O§9: a model surface cannot approve a write. `tidy-chat` holds `tidy-engine` without the
//! feature `human-gate`, in its normal, build and dev dependencies alike. This reads the
//! resolved feature tree and fails when the feature shows up.
//!
//! CI runs the same check in `scripts/model-side-guard.sh`, with `cargo check -p tidy-chat` alone
//! as the build proof. `tidy-model-side` holds the compile-fail proof of what code without the feature cannot
//! call.

use std::process::Command;

fn feature_tree(package: &str) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let out = Command::new(cargo)
        .args([
            "tree",
            "-e",
            "features",
            "--locked",
            "--offline",
            "-p",
            package,
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo runs");
    assert!(
        out.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("cargo tree prints UTF-8")
}

#[test]
fn tidy_chat_never_turns_human_gate_on() {
    let tree = feature_tree("tidy-chat");
    assert!(
        tree.contains("tidy-engine"),
        "the tree must show the engine, or this test sees nothing:\n{tree}"
    );
    let hits: Vec<&str> = tree.lines().filter(|l| l.contains("human-gate")).collect();
    assert!(
        hits.is_empty(),
        "human-gate is in tidy-chat's tree: {hits:#?}"
    );
}

/// The control: the same read does see the feature where it is on (tidy-engine's own tests
/// turn it on), so an empty result above means the feature is absent and not that the reader is
/// blind.
#[test]
fn the_reader_sees_human_gate_where_it_is_on() {
    assert!(feature_tree("tidy-engine").contains("human-gate"));
}
