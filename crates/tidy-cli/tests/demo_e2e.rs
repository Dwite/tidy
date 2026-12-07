//! The CLI end to end on the Demo phone (plan PR 9): read, plan from a layout file, apply with
//! the person's approval, backups, and restore. Each call is the CLI's `run`, as the binary runs
//! it, with its own files under one root: the Demo phone and the engine's journals and backups
//! live there between calls, as they do between processes.
//!
//! Unix only: the backup store is (tidy ships on macOS).
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use common::{Scratch, Script, golden, tidy, tidy_with};

fn page_text(read: &str, page: usize) -> Vec<String> {
    let head = format!("Page {page}");
    read.lines()
        .skip_while(|l| !l.starts_with(&head))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .map(|l| l.trim().to_owned())
        .collect()
}

// One story, read top to bottom: each step needs the one before.
#[allow(clippy::too_many_lines)]
#[test]
fn read_plan_apply_backups_and_restore_on_the_demo_phone() {
    let root = Scratch::new("e2e");
    let root = root.path();
    let golden = golden();
    let golden = golden.to_str().unwrap();

    // read: the seed. Its layout as a file is the starting point; planned back, it changes nothing.
    let start = tidy(root, &["demo", "read", "--format", "toml"], &[]);
    assert_eq!(start.code, 0, "{}", start.err);
    let seed_file = root.join("seed.toml");
    std::fs::write(&seed_file, &start.out).unwrap();
    let seed_file = seed_file.to_str().unwrap();
    let again = tidy(root, &["demo", "plan", seed_file], &[]);
    assert_eq!(again.code, 0, "{}", again.err);
    assert!(again.out.contains("No changes"), "{}", again.out);

    let before = tidy(root, &["demo", "read"], &[]);
    assert_eq!(before.code, 0, "{}", before.err);
    assert!(before.out.contains("Dock"), "{}", before.out);
    assert!(before.out.contains("Mailroom  (app.tidy.demo.mailroom)"));

    // plan: tidy's own lines for what the file changes. Nothing is written.
    let planned = tidy(root, &["demo", "plan", golden], &[]);
    assert_eq!(planned.code, 0, "{}", planned.err);
    assert!(planned.out.starts_with("7 change(s):"), "{}", planned.out);
    assert!(
        planned.out.contains("Create folder \"Money\""),
        "{}",
        planned.out
    );
    assert!(planned.asked.is_empty(), "plan asks nothing");
    assert_eq!(
        tidy(root, &["demo", "read"], &[]).out,
        before.out,
        "plan wrote"
    );
    assert!(
        tidy(root, &["demo", "backups"], &[])
            .out
            .contains("No backups yet")
    );

    // apply: the person sees the lines and types the confirmation tidy asks for.
    let applied = tidy(root, &["demo", "apply", golden], &["apply 7"]);
    assert_eq!(applied.code, 0, "{}\n{}", applied.out, applied.err);
    assert_eq!(applied.asked.len(), 1);
    assert!(
        applied.asked[0].contains("`apply 7`"),
        "{:?}",
        applied.asked
    );
    assert!(applied.out.contains("Done."), "{}", applied.out);
    assert!(applied.out.contains("Backup: "), "{}", applied.out);

    // The phone shows the file's layout: the same file now plans to no change.
    let after = tidy(root, &["demo", "read"], &[]);
    assert_ne!(after.out, before.out);
    assert!(
        after.out.contains("Money"),
        "the new folder is on the phone:\n{}",
        after.out
    );
    let dock = page_text(&after.out, 1);
    assert!(dock[0].contains("Maps Atlas"), "{dock:?}");
    let now = tidy(root, &["demo", "plan", golden], &[]);
    assert!(now.out.contains("No changes"), "{}", now.out);

    // backups: one, saved before that write, which verified.
    let backups = tidy(root, &["demo", "backups"], &[]);
    assert_eq!(backups.code, 0, "{}", backups.err);
    assert_eq!(backups.out.lines().count(), 1, "{}", backups.out);
    assert!(backups.out.contains("apply"), "{}", backups.out);
    assert!(backups.out.contains("verified"), "{}", backups.out);

    // No offer yet: a verified write has nothing to restore.
    let none = tidy(root, &["demo", "restore"], &[]);
    assert_eq!(none.code, 0, "{}", none.err);
    assert!(
        none.out.contains("No Restore offer is open"),
        "{}",
        none.out
    );

    // A write that ends in a state tidy did not write (the Demo phone changes by itself right
    // after it): the seed layout again, with --glitch.
    let glitched = tidy(
        root,
        &["demo", "apply", seed_file, "--glitch"],
        &["apply 7"],
    );
    assert_eq!(glitched.code, 1, "{}", glitched.out);
    assert!(
        glitched
            .out
            .contains("What the phone shows against the layout tidy wrote:\n  Page 1: "),
        "the difference is shown:\n{}",
        glitched.out
    );
    assert!(
        glitched
            .out
            .contains("Run `tidy restore` to undo the write."),
        "{}",
        glitched.out
    );
    assert!(
        tidy(root, &["demo", "backups"], &[])
            .out
            .contains("changed"),
    );

    // restore: the person sees what it changes and confirms. The phone shows the backup again:
    // the layout of the first write.
    let shown = tidy(root, &["demo", "restore"], &["no"]);
    assert_eq!(shown.code, 1, "a cancel is a no");
    assert!(shown.err.contains("Cancelled"), "{}", shown.err);
    let n = shown
        .out
        .lines()
        .find_map(|l| l.strip_suffix(" change(s) to go back to the backup:"))
        .unwrap_or_else(|| panic!("no change count:\n{}", shown.out));
    assert_eq!(
        shown.asked,
        [format!(
            "Type `restore {n}` to restore the backup to the phone; anything else cancels: "
        )]
    );
    let restored = tidy(root, &["demo", "restore"], &[&format!("restore {n}")]);
    assert_eq!(restored.code, 0, "{}\n{}", restored.out, restored.err);
    assert!(
        restored.out.contains("change(s) to go back"),
        "{}",
        restored.out
    );
    assert!(restored.out.contains("Restored."), "{}", restored.out);
    let back = tidy(root, &["demo", "plan", golden], &[]);
    assert!(back.out.contains("No changes"), "{}", back.out);

    // The offer is closed: asking again finds none.
    let closed = tidy(root, &["demo", "restore"], &[]);
    assert!(
        closed.out.contains("No Restore offer is open"),
        "{}",
        closed.out
    );
    let all = tidy(root, &["demo", "backups"], &[]);
    assert_eq!(all.out.lines().count(), 3, "{}", all.out);
    assert!(all.out.contains("restore"), "{}", all.out);

    // reset: back to the seed, with no backup.
    assert_eq!(tidy(root, &["demo", "reset"], &[]).code, 0);
    assert_eq!(tidy(root, &["demo", "read"], &[]).out, before.out);
    assert!(
        tidy(root, &["demo", "backups"], &[])
            .out
            .contains("No backups yet")
    );
}

#[test]
fn a_wrong_confirmation_or_a_pipe_writes_nothing() {
    let root = Scratch::new("refuse");
    let root = root.path();
    let golden = golden();
    let golden = golden.to_str().unwrap();
    let before = tidy(root, &["demo", "read"], &[]).out;

    // The person types something else: cancelled.
    let no = tidy(root, &["demo", "apply", golden], &["yes"]);
    assert_eq!(no.code, 1, "a cancel is a no");
    assert!(
        no.err.contains("Cancelled. Nothing was written."),
        "{}",
        no.err
    );

    // No terminal: refused, with the plan shown first.
    let piped = tidy_with(root, &["demo", "apply", golden], Script::pipe());
    assert_eq!(piped.code, 1);
    assert!(piped.err.contains("needs a terminal"), "{}", piped.err);
    assert_eq!(piped.asked.len(), 0);

    assert_eq!(
        tidy(root, &["demo", "read"], &[]).out,
        before,
        "something was written"
    );
    assert!(
        tidy(root, &["demo", "backups"], &[])
            .out
            .contains("No backups yet")
    );
}

/// The id a write ran as: `Writing as <id>.`
fn write_id(out: &str) -> &str {
    let at = out.find("Writing as ").expect("a write") + "Writing as ".len();
    let rest = &out[at..];
    &rest[..rest.find('.').expect("an id")]
}

/// The number of changes a plan shows: `<n> change(s):`.
fn change_count(out: &str) -> usize {
    out.lines()
        .find_map(|l| l.strip_suffix(" change(s):"))
        .unwrap_or_else(|| panic!("no plan:\n{out}"))
        .parse()
        .expect("a count")
}

/// The Demo phone's history directory, made read-only. `false` when the permission does not
/// hold (a test run as root): the caller skips.
fn read_only(phone: &Path, read_only: bool) -> bool {
    std::fs::create_dir_all(phone).unwrap();
    let mode = if read_only { 0o555 } else { 0o755 };
    std::fs::set_permissions(phone, std::fs::Permissions::from_mode(mode)).unwrap();
    !read_only || std::fs::write(phone.join("probe"), b"").is_err()
}

// The Demo phone's log is the phone: a send it cannot keep did not happen, in this process and
// in the next one.
#[test]
fn a_send_the_demo_phone_cannot_keep_did_not_happen() {
    let root = Scratch::new("unkept-send");
    let root = root.path();
    let golden = golden();
    let golden = golden.to_str().unwrap();
    let before = tidy(root, &["demo", "read"], &[]).out;

    let phone = root.join("demo/phone");
    if !read_only(&phone, true) {
        eprintln!("skipped: a read-only directory takes writes here (root?)");
        return;
    }
    let applied = tidy(root, &["demo", "apply", golden], &["apply 7"]);
    read_only(&phone, false);
    assert_eq!(applied.code, 1, "{}", applied.out);
    assert!(!applied.out.contains("Done."), "{}", applied.out);
    assert!(
        applied.out.contains("Nothing was written."),
        "{}",
        applied.out
    );

    // The journal says the write did not land, and the phone agrees: the seed, as before.
    let backups = tidy(root, &["demo", "backups"], &[]).out;
    assert_eq!(backups.lines().count(), 1, "{backups}");
    assert!(!backups.contains("verified"), "{backups}");
    assert!(!backups.contains("open"), "{backups}");
    assert_eq!(tidy(root, &["demo", "read"], &[]).out, before);
    let again = tidy(root, &["demo", "plan", golden], &[]);
    assert_eq!(change_count(&again.out), 7, "{}", again.out);
}

// A glitch the Demo phone cannot keep does not happen: the write stands alone and verifies, and
// the next process shows it.
#[test]
fn a_glitch_the_demo_phone_cannot_keep_does_not_happen() {
    let root = Scratch::new("unkept-glitch");
    let root = root.path();
    let golden = golden();
    let golden = golden.to_str().unwrap();

    // The send is step 1; a directory where step 2's temporary file goes (it is named for the
    // process, and the CLI runs in this one) makes that file fail.
    let phone = root.join("demo/phone");
    std::fs::create_dir_all(phone.join(format!("00000002.glitch.{}.tmp", std::process::id())))
        .unwrap();
    let applied = tidy(root, &["demo", "apply", golden, "--glitch"], &["apply 7"]);
    assert_eq!(applied.code, 0, "{}\n{}", applied.out, applied.err);
    assert!(applied.out.contains("Done."), "{}", applied.out);

    let backups = tidy(root, &["demo", "backups"], &[]).out;
    assert!(backups.contains("verified"), "{backups}");
    let now = tidy(root, &["demo", "plan", golden], &[]);
    assert!(now.out.contains("No changes"), "{}", now.out);
}

// An offer whose phone moved on since is refused before the person is asked; `tidy apply` lists
// the open offer before its plan.
#[test]
fn a_restore_refuses_a_phone_that_changed_since_its_offer() {
    let root = Scratch::new("moved-offer");
    let root = root.path();
    let golden = golden();
    let golden = golden.to_str().unwrap();
    let seed = tidy(root, &["demo", "read", "--format", "toml"], &[]);
    let seed_file = root.join("seed.toml");
    std::fs::write(&seed_file, &seed.out).unwrap();
    let seed_file = seed_file.to_str().unwrap();

    let first = tidy(root, &["demo", "apply", golden, "--glitch"], &["apply 7"]);
    assert_eq!(first.code, 1, "{}", first.out);
    let first_id = write_id(&first.out).to_owned();

    // A second write that ends the same way: the phone moves on, the first offer stays open.
    let n = change_count(&tidy(root, &["demo", "plan", seed_file], &[]).out);
    let second = tidy(
        root,
        &["demo", "apply", seed_file, "--glitch"],
        &[&format!("apply {n}")],
    );
    assert_eq!(second.code, 1, "{}", second.out);
    let offer = format!("A Restore offer is open for write {first_id}");
    let listed = second.out.find(&offer).unwrap_or_else(|| {
        panic!("the open offer is listed:\n{}", second.out);
    });
    let plan = second.out.find(" change(s):").expect("a plan");
    assert!(listed < plan, "listed before the plan:\n{}", second.out);

    let phone = tidy(root, &["demo", "read"], &[]).out;
    let refused = tidy(root, &["demo", "restore", &first_id], &["restore 1"]);
    assert_eq!(refused.code, 1, "{}", refused.out);
    assert!(refused.asked.is_empty(), "asked: {:?}", refused.asked);
    assert!(
        refused.err.contains("the phone changed since that write"),
        "{}",
        refused.err
    );
    assert!(!refused.out.contains("to go back"), "{}", refused.out);
    assert_eq!(tidy(root, &["demo", "read"], &[]).out, phone, "sent");
}
