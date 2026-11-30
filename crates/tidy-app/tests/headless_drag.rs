//! Drives the real `tidy` binary through Rune's headless tooling: render the Home Screen, drag
//! "App 1" onto slot 6 with a script, render again, and read the order back from the element
//! tree. Snapshots, element trees and the script land in `artifacts/` at the workspace root.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const GRID_APPS: u32 = 24;

fn artifacts() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts");
    std::fs::create_dir_all(&dir).expect("create artifacts/");
    dir.canonicalize().expect("artifacts/ path")
}

fn tidy(args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_tidy"))
        .args(args)
        .env("RUNE_SYSTEM_FONTS", "off")
        .output()
        .expect("run tidy");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    println!("tidy {}\n{log}", args.join(" "));
    assert!(
        out.status.success(),
        "tidy {} failed with {}:\n{log}",
        args.join(" "),
        out.status
    );
}

fn tree(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read tree")).expect("parse tree")
}

fn rect(tree: &Value, key: &str) -> [f64; 4] {
    let element = tree["elements"]
        .as_array()
        .expect("elements")
        .iter()
        .find(|e| e["key"] == key)
        .unwrap_or_else(|| panic!("no element keyed {key}"));
    let r: Vec<f64> = element["rect"]
        .as_array()
        .expect("rect")
        .iter()
        .map(|v| v.as_f64().expect("number"))
        .collect();
    [r[0], r[1], r[2], r[3]]
}

/// The grid's labels in reading order (top to bottom, then left to right), taken from where
/// each icon is drawn.
fn reading_order(tree: &Value) -> Vec<String> {
    let mut cells: Vec<([f64; 4], String)> = (1..=GRID_APPS)
        .map(|n| {
            let key = format!("app-{n}");
            let label = tree["elements"]
                .as_array()
                .expect("elements")
                .iter()
                .find(|e| e["key"] == key.as_str())
                .and_then(|e| e["label"].as_str())
                .unwrap_or_else(|| panic!("{key} has no label"))
                .to_owned();
            (rect(tree, &key), label)
        })
        .collect();
    cells.sort_by(|(a, _), (b, _)| {
        a[1].round()
            .total_cmp(&b[1].round())
            .then(a[0].total_cmp(&b[0]))
    });
    cells.into_iter().map(|(_, label)| label).collect()
}

fn center(r: [f64; 4]) -> [f64; 2] {
    [r[0] + r[2] / 2.0, r[1] + r[3] / 2.0]
}

#[test]
fn dragging_app_1_onto_slot_6_reorders_the_grid() {
    let dir = artifacts();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();

    for theme in ["light", "dark"] {
        tidy(&[
            "--snap",
            &path(&format!("before-{theme}.png")),
            "--tree",
            &path(&format!("tree-before-{theme}.json")),
            "--scale",
            "2",
            "--theme",
            theme,
        ]);
    }
    let before = tree(&dir.join("tree-before-light.json"));
    let initial: Vec<String> = (1..=GRID_APPS).map(|n| format!("App {n}")).collect();
    assert_eq!(reading_order(&before), initial);

    let [x1, y1] = center(rect(&before, "app-1"));
    let [x6, y6] = center(rect(&before, "app-6"));
    let script = json!({"events": [
        {"t": 0.2, "type": "drag", "key": "app-1", "dx": x6 - x1, "dy": y6 - y1, "dur": 0.6},
        {"t": 0.75, "type": "mark", "name": "mid"},
        {"t": 2.0, "type": "mark", "name": "end"},
    ]});
    let script_path = dir.join("drag-app-1-to-slot-6.json");
    std::fs::write(
        &script_path,
        serde_json::to_string_pretty(&script).expect("script json"),
    )
    .expect("write script");
    let script_path = script_path.to_string_lossy().into_owned();

    tidy(&[
        "--script",
        &script_path,
        "--snap",
        &path("during-light.png"),
        "--tree",
        &path("tree-during-light.json"),
        "--at",
        "mark:mid",
        "--scale",
        "2",
        "--theme",
        "light",
    ]);
    for theme in ["light", "dark"] {
        tidy(&[
            "--script",
            &script_path,
            "--snap",
            &path(&format!("after-{theme}.png")),
            "--tree",
            &path(&format!("tree-after-{theme}.json")),
            "--at",
            "mark:end",
            "--scale",
            "2",
            "--theme",
            theme,
        ]);
    }

    let during = tree(&dir.join("tree-during-light.json"));
    assert_eq!(during["animating"], true, "icons are still moving mid-drag");
    let (x2_before, x2_during) = (rect(&before, "app-2")[0], rect(&during, "app-2")[0]);
    assert!(
        x2_during < x2_before - 1.0,
        "App 2 steps aside toward slot 1 while App 1 is held: x {x2_before} -> {x2_during}"
    );

    let after = tree(&dir.join("tree-after-light.json"));
    assert_eq!(
        after["animating"], false,
        "the drop has settled by the end mark"
    );
    let order = reading_order(&after);
    println!("order after drag: {}", order.join(", "));
    let mut expected: Vec<String> = (2..=6).map(|n| format!("App {n}")).collect();
    expected.push("App 1".into());
    expected.extend((7..=GRID_APPS).map(|n| format!("App {n}")));
    assert_eq!(order, expected);

    let [x, y, ..] = rect(&after, "app-1");
    let [x6_before, y6_before, ..] = rect(&before, "app-6");
    assert!(
        (x - x6_before).abs() < 0.5 && (y - y6_before).abs() < 0.5,
        "App 1 rests in slot 6's cell: {x},{y} vs {x6_before},{y6_before}"
    );
}
