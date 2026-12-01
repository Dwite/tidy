//! One contract for both stores (memory and files): the write lock is exclusive per phone, a
//! journal keeps whole records and refuses a corrupt one, and a pin book is empty, kept, or
//! refused. Fake UDIDs only.

use std::path::PathBuf;

use tidy_core::{BackupId, Ended, Fingerprint, JournalError, PinBook, PinBookError, Record, Udid};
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
        backup: BackupId::parse("icon-state-1.plist").unwrap(),
        payload: [3; 32],
        before: Fingerprint::from_hex(&"01".repeat(32)).unwrap(),
        target: Fingerprint::from_hex(&"02".repeat(32)).unwrap(),
        pins_only: false,
    }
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
    j.append(&udid(), &apply("a1"), &intent()).unwrap();
    j.append(&udid(), &apply("a1"), &Record::End(Ended::Verified))
        .unwrap();
    j.append(&upper(), &apply("a2"), &intent()).unwrap();
    assert_eq!(
        j.records(&udid(), &apply("a1")).unwrap(),
        vec![intent(), Record::End(Ended::Verified)]
    );
    assert_eq!(j.applies(&udid()).unwrap(), vec![apply("a1"), apply("a2")]);
    assert_eq!(j.applies(&other()).unwrap(), vec![]);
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
    lock_contract(&FileStore::new(&d.0), &FileStore::new(&d.0));
    journal_contract(&FileStore::new(&d.0));
    pins_contract(&FileStore::new(&d.0));
}

#[test]
fn a_torn_journal_line_is_left_out_and_a_corrupt_one_refused() {
    let d = Dir::new("torn");
    let f = FileStore::new(&d.0);
    let m = MemStore::new();
    let id = apply("t1");
    f.append(&udid(), &id, &intent()).unwrap();
    let path = d.0.join("0000000a-000000000000000b/journal/t1.log");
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

#[test]
fn a_corrupt_or_foreign_pin_book_is_refused() {
    let d = Dir::new("pins");
    let f = FileStore::new(&d.0);
    let m = MemStore::new();
    let text = PinBook::new(udid()).encode();
    let path = d.0.join("0000000a-000000000000000b/pins.ledger");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let corrupt = text.replace("tidy-pins-1", "tidy-pins-2");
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
    let f = FileStore::new(&d.0);
    f.save(&PinBook::new(udid())).unwrap();
    f.save(&PinBook::new(udid())).unwrap();
    let names: Vec<String> = std::fs::read_dir(d.0.join("0000000a-000000000000000b"))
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
    let f = FileStore::new(&d.0);
    let _lock = f.try_lock(&udid()).unwrap().unwrap();
    f.append(&udid(), &apply("m1"), &intent()).unwrap();
    f.save(&PinBook::new(udid())).unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let phone = d.0.join("0000000a-000000000000000b");
    assert_eq!(mode(&phone), 0o700);
    assert_eq!(mode(&phone.join("journal")), 0o700);
    for file in ["write.lock", "pins.ledger", "journal/m1.log"] {
        assert_eq!(mode(&phone.join(file)), 0o600, "{file}");
    }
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
