//! One contract for both stores (memory and files): the write lock is exclusive per phone, a
//! journal is begun once, keeps whole records, cuts a torn tail before it appends and refuses a
//! corrupt one, a pin book is empty, kept, or refused, and no path or `Debug` shows a UDID. Fake
//! UDIDs only.

use std::path::PathBuf;

use tidy_core::{
    BackupId, ContentDigest, Ended, GridDigest, JournalError, PinBook, PinBookError, Record, Udid,
    WriteKind,
};
use tidy_engine::{ApplyId, FileStore, Journals, Locks, MemStore, PinLedger, StoreError};

fn udid() -> Udid {
    Udid::parse("0000000a-000000000000000b").unwrap()
}

fn upper() -> Udid {
    Udid::parse("0000000A-000000000000000B").unwrap()
}

fn other() -> Udid {
    Udid::parse("00000001-0000000000000000").unwrap()
}

fn apply(n: &str) -> ApplyId {
    ApplyId::parse(n).unwrap()
}

fn intent() -> Record {
    Record::Intent {
        kind: WriteKind::Apply,
        source: None,
        backup: BackupId::parse("icon-state-1.plist").unwrap(),
        payload: [3; 32],
        before: ContentDigest::from_hex(&"01".repeat(32)).unwrap(),
        target: ContentDigest::from_hex(&"02".repeat(32)).unwrap(),
        grid: GridDigest::from_hex(&"05".repeat(32)).unwrap(),
        pins_only: false,
        limits: vec![tidy_core::Unverifiable::HiddenPages],
        settle: tidy_core::ApplyConfig::default().settle_policy(),
    }
}

/// The one phone directory under `root`: its name is opaque.
fn phone_dir(root: &std::path::Path) -> PathBuf {
    let dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    dirs[0].clone()
}

/// A fresh directory under the user's temp folder, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("tidy-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lock_contract(a: &dyn Locks, b: &dyn Locks) {
    let held = a.try_lock(&udid()).unwrap().expect("free");
    assert!(b.try_lock(&udid()).unwrap().is_none(), "second holder");
    assert!(
        b.try_lock(&upper()).unwrap().is_none(),
        "case does not matter"
    );
    assert!(
        b.try_lock(&other()).unwrap().is_some(),
        "another phone is free"
    );
    drop(held);
    assert!(b.try_lock(&udid()).unwrap().is_some(), "released on drop");
}

fn journal_contract(j: &dyn Journals) {
    assert_eq!(j.applies(&udid()).unwrap(), vec![]);
    assert_eq!(j.records(&udid(), &apply("a1")).unwrap(), vec![]);
    assert!(
        j.append(&udid(), &apply("a1"), &Record::End(Ended::Failed))
            .is_err(),
        "no journal to append to"
    );
    j.begin(&udid(), &apply("a1"), &intent()).unwrap();
    for line in [
        Record::Ending(Ended::Verified),
        Record::End(Ended::Verified),
    ] {
        j.append(&udid(), &apply("a1"), &line).unwrap();
    }
    j.begin(&upper(), &apply("a2"), &intent()).unwrap();
    assert_eq!(
        j.records(&udid(), &apply("a1")).unwrap(),
        vec![
            intent(),
            Record::Ending(Ended::Verified),
            Record::End(Ended::Verified)
        ]
    );
    assert_eq!(j.applies(&udid()).unwrap(), vec![apply("a1"), apply("a2")]);
    assert_eq!(j.applies(&other()).unwrap(), vec![]);
    // Review round 1 (PR 15): an apply id is used once. A second intent never lands on a
    // journal, ended or not, and the journal stays readable.
    for id in ["a1", "a2"] {
        assert!(matches!(
            j.begin(&upper(), &apply(id), &intent()),
            Err(StoreError::Exists)
        ));
    }
    assert!(matches!(
        j.append(&udid(), &apply("a1"), &Record::End(Ended::Failed)),
        Err(StoreError::Journal(JournalError::OutOfOrder))
    ));
    assert!(matches!(
        j.begin(&udid(), &apply("a3"), &Record::End(Ended::Failed)),
        Err(StoreError::Journal(JournalError::OutOfOrder))
    ));
    assert_eq!(
        j.records(&udid(), &apply("a1")).unwrap(),
        vec![
            intent(),
            Record::Ending(Ended::Verified),
            Record::End(Ended::Verified)
        ]
    );
    // Review of PR 17 (second round), P2-5: a decision lands only on the journal whose offer
    // it names, checked on the bytes the store appends to.
    let seen = |n: &str| tidy_core::PhoneRead {
        content: ContentDigest::from_hex(&n.repeat(32)).unwrap(),
        grid: tidy_core::GridDigest::from_hex(&"05".repeat(32)).unwrap(),
    };
    j.begin(&udid(), &apply("o1"), &intent()).unwrap();
    j.append(&udid(), &apply("o1"), &Record::Changed { seen: seen("09") })
        .unwrap();
    let decided = |s: &str| Record::Decided {
        decision: tidy_core::Decision::Kept,
        offer: tidy_core::OfferKey {
            before: ContentDigest::from_hex(&"01".repeat(32)).unwrap(),
            seen: seen(s),
        },
    };
    assert!(matches!(
        j.append(&udid(), &apply("o1"), &decided("08")),
        Err(StoreError::Journal(JournalError::OutOfOrder))
    ));
    j.append(&udid(), &apply("o1"), &decided("09")).unwrap();
    assert_eq!(
        tidy_core::OfferState::of(&j.records(&udid(), &apply("o1")).unwrap()),
        tidy_core::OfferState::Decided(tidy_core::Decision::Kept)
    );
}

fn pins_contract(p: &dyn PinLedger) {
    assert!(p.load(&udid()).unwrap().is_empty());
    p.save(&PinBook::new(udid())).unwrap();
    assert_eq!(p.load(&udid()).unwrap(), PinBook::new(udid()));
}

#[test]
fn memory_store_keeps_the_contract() {
    let m = MemStore::new();
    lock_contract(&m, &m.clone());
    journal_contract(&m);
    pins_contract(&m);
}

#[test]
fn file_store_keeps_the_contract() {
    let d = Dir::new("contract");
    lock_contract(
        &FileStore::new(&d.0).unwrap(),
        &FileStore::new(&d.0).unwrap(),
    );
    journal_contract(&FileStore::new(&d.0).unwrap());
    pins_contract(&FileStore::new(&d.0).unwrap());
}

#[test]
fn a_torn_journal_line_is_left_out_and_a_corrupt_one_refused() {
    let d = Dir::new("torn");
    let f = FileStore::new(&d.0).unwrap();
    let m = MemStore::new();
    let id = apply("t1");
    f.begin(&udid(), &id, &intent()).unwrap();
    let path = phone_dir(&d.0).join("journal/t1.log");
    let whole = std::fs::read(&path).unwrap();
    let end = Record::End(Ended::Failed).encode();
    let torn = [whole.clone(), end.as_bytes()[..10].to_vec()].concat();
    std::fs::write(&path, &torn).unwrap();
    m.set_journal_bytes(&udid(), &id, torn);
    for j in [&f as &dyn Journals, &m] {
        assert_eq!(j.records(&udid(), &id).unwrap(), vec![intent()]);
    }
    let mut bad = whole.clone();
    bad[20] ^= 1;
    std::fs::write(&path, &bad).unwrap();
    m.set_journal_bytes(&udid(), &id, bad);
    for j in [&f as &dyn Journals, &m] {
        assert!(matches!(
            j.records(&udid(), &id),
            Err(StoreError::Journal(JournalError::Corrupt(1)))
        ));
    }
}

/// Review round 1 (PR 14): a durable intent and a torn end line read as pending; recovery
/// appended its end after the torn bytes, and the next load said `Corrupt`. The store cuts the
/// torn tail off first, for every cut point.
#[test]
fn an_append_after_a_torn_line_cuts_it_off() {
    let d = Dir::new("torn-append");
    let f = FileStore::new(&d.0).unwrap();
    let m = MemStore::new();
    let end = Record::End(Ended::Failed).encode();
    for cut in 1..end.len() {
        let id = apply(&format!("c{cut}"));
        f.begin(&udid(), &id, &intent()).unwrap();
        let path = phone_dir(&d.0).join(format!("journal/{}.log", id.as_str()));
        let torn = [
            std::fs::read(&path).unwrap(),
            end.as_bytes()[..cut].to_vec(),
        ]
        .concat();
        std::fs::write(&path, &torn).unwrap();
        m.begin(&udid(), &id, &intent()).unwrap();
        m.set_journal_bytes(&udid(), &id, torn);
        for j in [&f as &dyn Journals, &m] {
            j.append(&udid(), &id, &Record::End(Ended::NotApplied))
                .unwrap();
            assert_eq!(
                j.records(&udid(), &id).unwrap(),
                vec![intent(), Record::End(Ended::NotApplied)],
                "cut {cut}"
            );
        }
    }
}

/// Follow-up of review round 1 (PR 14): no store path names a phone by its UDID, and the
/// memory store's `Debug` shows counts only.
#[test]
fn no_path_or_debug_shows_the_udid() {
    let d = Dir::new("opaque");
    let f = FileStore::new(&d.0).unwrap();
    let m = MemStore::new();
    for s in [&f as &dyn Journals, &m] {
        s.begin(&udid(), &apply("o1"), &intent()).unwrap();
    }
    f.save(&PinBook::new(udid())).unwrap();
    m.save(&PinBook::new(udid())).unwrap();
    let _lock = f.try_lock(&udid()).unwrap().unwrap();
    let _held = m.try_lock(&udid()).unwrap().unwrap();
    let mut names = Vec::new();
    let mut todo = vec![d.0.clone()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            names.push(
                p.strip_prefix(&d.0)
                    .unwrap()
                    .to_string_lossy()
                    .to_lowercase(),
            );
            if p.is_dir() {
                todo.push(p);
            }
        }
    }
    let shown = format!("{m:?} {f:?}");
    for part in ["0000000a", "000000000000000b"] {
        assert!(names.iter().all(|n| !n.contains(part)), "{names:?}");
        assert!(!shown.to_lowercase().contains(part), "{shown}");
    }
    // Another root names the same phone otherwise: its key is its own.
    let d2 = Dir::new("opaque-2");
    let f2 = FileStore::new(&d2.0).unwrap();
    f2.save(&PinBook::new(upper())).unwrap();
    assert_ne!(phone_dir(&d.0).file_name(), phone_dir(&d2.0).file_name());
    // One phone, whatever the case of its UDID.
    f.save(&PinBook::new(upper())).unwrap();
    phone_dir(&d.0);
}

#[test]
fn a_corrupt_or_foreign_pin_book_is_refused() {
    let d = Dir::new("pins");
    let f = FileStore::new(&d.0).unwrap();
    let m = MemStore::new();
    let text = PinBook::new(udid()).encode();
    f.save(&PinBook::new(udid())).unwrap();
    let path = phone_dir(&d.0).join("pins.ledger");
    let corrupt = text.replace("tidy-pins-2", "tidy-pins-3");
    std::fs::write(&path, &corrupt).unwrap();
    m.set_pins_text(&udid(), &corrupt);
    for p in [&f as &dyn PinLedger, &m] {
        assert!(matches!(
            p.load(&udid()),
            Err(StoreError::Pins(PinBookError::Corrupt))
        ));
    }
    let foreign = PinBook::new(other()).encode();
    std::fs::write(&path, &foreign).unwrap();
    m.set_pins_text(&udid(), &foreign);
    for p in [&f as &dyn PinLedger, &m] {
        assert!(matches!(
            p.load(&udid()),
            Err(StoreError::Pins(PinBookError::OtherPhone))
        ));
    }
    std::fs::write(&path, vec![b'x'; (1 << 20) + 1]).unwrap();
    assert!(matches!(f.load(&udid()), Err(StoreError::TooLarge)));
}

#[test]
fn a_saved_pin_book_leaves_no_temp_file() {
    let d = Dir::new("pins-tmp");
    let f = FileStore::new(&d.0).unwrap();
    f.save(&PinBook::new(udid())).unwrap();
    f.save(&PinBook::new(udid())).unwrap();
    let names: Vec<String> = std::fs::read_dir(phone_dir(&d.0))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["pins.ledger".to_owned()]);
}

#[cfg(unix)]
#[test]
fn files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let d = Dir::new("modes");
    let f = FileStore::new(&d.0).unwrap();
    let _lock = f.try_lock(&udid()).unwrap().unwrap();
    f.begin(&udid(), &apply("m1"), &intent()).unwrap();
    f.save(&PinBook::new(udid())).unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let phone = phone_dir(&d.0);
    assert_eq!(mode(&d.0), 0o700);
    assert_eq!(mode(&d.0.join("device-key")), 0o600);
    assert_eq!(mode(&phone), 0o700);
    assert_eq!(mode(&phone.join("journal")), 0o700);
    for file in ["write.lock", "pins.ledger", "journal/m1.log"] {
        assert_eq!(mode(&phone.join(file)), 0o600, "{file}");
    }
}

#[cfg(unix)]
#[test]
fn retargeting_the_root_link_cannot_write_under_another_lock() {
    use std::os::unix::fs::symlink;

    let d = Dir::new("root-link");
    let a = d.0.join("a");
    let b = d.0.join("b");
    let alias = d.0.join("alias");
    let original = FileStore::new(&a).unwrap();
    let other = FileStore::new(&b).unwrap();
    symlink(&a, &alias).unwrap();

    let first = FileStore::new(&alias).unwrap();
    let held_a = first.try_lock(&udid()).unwrap().expect("lock in A");
    assert!(original.try_lock(&udid()).unwrap().is_none());
    first.begin(&udid(), &apply("a1"), &intent()).unwrap();
    std::fs::remove_file(&alias).unwrap();
    symlink(&b, &alias).unwrap();
    let held_b = other.try_lock(&udid()).unwrap().expect("lock in B");
    other.begin(&udid(), &apply("a1"), &intent()).unwrap();

    assert!(matches!(
        first.begin(&udid(), &apply("a2"), &intent()),
        Err(StoreError::RootChanged)
    ));
    assert!(matches!(
        first.append(&udid(), &apply("a1"), &Record::End(Ended::NotApplied)),
        Err(StoreError::RootChanged)
    ));
    assert!(matches!(
        first.save(&PinBook::new(udid())),
        Err(StoreError::RootChanged)
    ));
    assert_eq!(other.applies(&udid()).unwrap(), vec![apply("a1")]);
    for store in [&original, &other] {
        assert_eq!(
            store.records(&udid(), &apply("a1")).unwrap(),
            vec![intent()]
        );
        assert_eq!(store.records(&udid(), &apply("a2")).unwrap(), vec![]);
    }
    assert!(!phone_dir(&b).join("pins.ledger").exists());
    drop((held_a, held_b));
}

#[cfg(unix)]
#[test]
fn replacing_a_root_at_the_same_path_fails_closed() {
    let d = Dir::new("root-replacement");
    let root = d.0.join("store");
    let first = FileStore::new(&root).unwrap();
    let held = first.try_lock(&udid()).unwrap().expect("lock in original");

    std::fs::rename(&root, d.0.join("moved")).unwrap();
    let other = FileStore::new(&root).unwrap();
    let other_held = other
        .try_lock(&udid())
        .unwrap()
        .expect("lock in replacement");
    assert!(matches!(
        first.begin(&udid(), &apply("a1"), &intent()),
        Err(StoreError::RootChanged)
    ));
    assert_eq!(other.applies(&udid()).unwrap(), vec![]);
    drop((held, other_held));
}

#[test]
fn apply_ids_are_file_names() {
    for ok in ["a", "0-1", &"z".repeat(64)] {
        assert!(ApplyId::parse(ok).is_ok(), "{ok}");
    }
    for bad in ["", "A", "a/b", "a.log", "../x", &"z".repeat(65)] {
        assert!(ApplyId::parse(bad).is_err(), "{bad}");
    }
}

/// Review round 2 (PR 14), finding 4: with only `device-key` removed, a second store on the same
/// root made a new key, listed no journals and took a second lock for the same phone. A store
/// that holds a phone directory never makes a key again: a missing or damaged key fails closed.
#[test]
fn a_lost_or_damaged_device_key_fails_closed() {
    let d = Dir::new("key-lost");
    let f = FileStore::new(&d.0).unwrap();
    f.begin(&udid(), &apply("k1"), &intent()).unwrap();
    let held = f.try_lock(&udid()).unwrap().expect("free");
    let key = d.0.join("device-key");
    let bytes = std::fs::read(&key).unwrap();
    std::fs::remove_file(&key).unwrap();
    let g = FileStore::new(&d.0).unwrap();
    assert!(matches!(g.applies(&udid()), Err(StoreError::MissingKey)));
    assert!(matches!(g.try_lock(&udid()), Err(StoreError::MissingKey)));
    assert!(matches!(g.load(&udid()), Err(StoreError::MissingKey)));
    assert!(!key.exists(), "no new key on an initialized store");
    for i in 0..bytes.len() {
        let mut bad = bytes.clone();
        bad[i] ^= 1;
        std::fs::write(&key, &bad).unwrap();
        assert!(
            matches!(g.applies(&udid()), Err(StoreError::BadKey)),
            "byte {i}"
        );
        assert!(matches!(g.try_lock(&udid()), Err(StoreError::BadKey)));
    }
    std::fs::write(&key, &bytes).unwrap();
    assert_eq!(g.applies(&udid()).unwrap(), vec![apply("k1")]);
    assert!(g.try_lock(&udid()).unwrap().is_none(), "one lock per phone");
    drop(held);
}

/// A new root, and an empty one, get a key. A root that holds anything of the store's does not.
#[test]
fn only_a_new_or_empty_root_gets_a_key() {
    let d = Dir::new("key-new");
    FileStore::new(&d.0)
        .unwrap()
        .save(&PinBook::new(udid()))
        .unwrap();
    assert!(d.0.join("device-key").exists());
    let e = Dir::new("key-empty");
    std::fs::create_dir_all(&e.0).unwrap();
    FileStore::new(&e.0)
        .unwrap()
        .save(&PinBook::new(udid()))
        .unwrap();
    assert!(e.0.join("device-key").exists());
}

/// Review round 2 (PR 14), finding 5: a published journal whose intent line lost a byte (its
/// newline) read as empty, so the pending apply disappeared. A journal without a whole, valid
/// intent is corrupt; only later lines may be torn.
#[test]
fn a_journal_without_a_whole_intent_is_corrupt() {
    let d = Dir::new("torn-intent");
    let f = FileStore::new(&d.0).unwrap();
    let m = MemStore::new();
    let id = apply("i1");
    f.begin(&udid(), &id, &intent()).unwrap();
    let path = phone_dir(&d.0).join("journal/i1.log");
    let whole = std::fs::read(&path).unwrap();
    let mut cases = vec![Vec::new()];
    cases.extend((1..whole.len()).map(|cut| whole[..cut].to_vec()));
    let mut no_newline = whole.clone();
    *no_newline.last_mut().unwrap() = b' ';
    cases.push(no_newline);
    for bytes in cases {
        std::fs::write(&path, &bytes).unwrap();
        m.set_journal_bytes(&udid(), &id, bytes.clone());
        for j in [&f as &dyn Journals, &m] {
            assert!(
                matches!(
                    j.records(&udid(), &id),
                    Err(StoreError::Journal(JournalError::Corrupt(1)))
                ),
                "{} bytes",
                bytes.len()
            );
            assert!(j.append(&udid(), &id, &Record::End(Ended::Failed)).is_err());
        }
    }
}
