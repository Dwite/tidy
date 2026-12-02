//! The Restore-offer lifecycle (G10), in one place: one state per journal ([`OfferState`]) and
//! one transition function ([`next`]). The engine decides nothing about an offer on its own: it
//! feeds [`next`] an event, writes the line [`next`] returns, and shows an offer only when the
//! journal's durable lines say it is [`OfferState::Open`]. The journal's line order is this same
//! function ([`OfferState::of`]), so a line the lifecycle does not accept is never written, and a
//! journal that holds one is corrupt.
//!
//! An apply that leaves the phone in a third state (`Changed`) offers a Restore of its backup.
//! The offer is the backup's content (`before`) and the phone state the apply saw last (`seen`):
//! [`OfferKey`]. `seen` is fixed when the offer opens and never refreshed: a Restore sends only
//! over the phone state the human was shown with the offer.
//!
//! | State | Event | Next state | Line written |
//! |---|---|---|---|
//! | none (new journal) | an apply's intent | `Pending` | `intent apply -` |
//! | none (new journal) | a Restore's intent, of offer K of apply S | `Restoring { S, K }` | `intent restore S` (K: its `target` and `before`) |
//! | `Pending` | `End(Changed)`, with the last read `seen` | `Open { backup, K = (before, seen) }` | `changed <seen>` |
//! | `Pending` | `End(Changed)`, no read | refused (`OutOfOrder`): the journal stays pending | none |
//! | `Pending` | `End(other)` | `None` | `end <word>` |
//! | `Restoring` | `End(any)` | `None` | `end <word>` |
//! | `Open K` | `Restore { K, phone }`, phone = `seen` or not read yet | `Open K`: the Restore may go on | none |
//! | `Open K` | `Restore { K, phone }`, phone ≠ `seen` | refused (`Drift`) | none |
//! | any other | `Restore` | refused (`Closed`) | none |
//! | `Open K` | `Restored { K }` | `Decided(Restored)` | `decided restored K` |
//! | `Open K` | `Keep { K }` | `Decided(Kept)` | `decided kept K` |
//! | any other | `Keep` | refused (`Closed`) | none |
//! | `Open K` | `LaterVerified` | `Decided(Superseded)` | `decided superseded K` |
//! | any other | `Restored`, `LaterVerified` | unchanged | none |
//! | `None`, `Decided` | `End` | refused (`OutOfOrder`) | none |
//! | any | a crash | the state of the durable lines | none |
//!
//! Who sends which event (the engine):
//!
//! - `End`: the end line of a live apply or Restore, and of recovery.
//! - `Restore`: the look of a Restore (phone not read yet), and again right before its send,
//!   under the lock, with the content of the look's read.
//! - `Restored`: a live Restore that ends `Restored` or finds the phone already restored, before
//!   it releases the lock; and recovery of a Restore journal that closes `Restored`, before that
//!   journal's end line. The event goes to the source journal the Restore's intent names.
//! - `Keep`: the human keeps the phone as it is.
//! - `LaterVerified`: an apply that verified, live or in recovery, sends it to every other
//!   journal of the phone before its own end line.
//!
//! An offer is shown only from `Open`, read back from the journal: never from a pending journal,
//! whatever the live run saw.

use crate::journal::{ApplyId, BackupId, Decision, Ended, Record, WriteKind};
use crate::raw::ContentDigest;

/// Which offer: the content of the backup a Restore sends, and the phone state shown with the
/// offer. A decision line names it, so a decision never closes another offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OfferKey {
    /// The content of the backup: the apply's state before.
    pub before: ContentDigest,
    /// The content of the phone state the apply saw last (the last read of its complete settle
    /// window). A Restore sends only over this state.
    pub seen: ContentDigest,
}

/// An open offer: send `backup` (content `key.before`) over `key.seen`, after a human approves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub backup: BackupId,
    pub key: OfferKey,
}

/// The offer of one journal, as its durable lines say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfferState {
    /// No offer: a Restore that ended, an apply that did not end `Changed`, or no journal.
    None,
    /// An apply whose journal has no end. Whatever the live run saw, nothing is durable: no
    /// offer is shown.
    Pending {
        backup: BackupId,
        before: ContentDigest,
    },
    /// A Restore of the offer `key` of apply `source` whose journal has no end.
    Restoring {
        source: ApplyId,
        key: OfferKey,
    },
    /// Shown on every recovery until a decision line closes it.
    Open(Offer),
    Decided(Decision),
}

/// What happened to an offer, or what is asked of it. See the module table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferEvent {
    /// The journal ends. `seen`: the content of the last read of a complete settle window.
    End {
        ended: Ended,
        seen: Option<ContentDigest>,
    },
    /// May a Restore of `key` go on? `phone`: the content of the phone now, `None` before it is
    /// read.
    Restore {
        key: OfferKey,
        phone: Option<ContentDigest>,
    },
    /// A Restore of `key` landed, or found the phone already restored.
    Restored { key: OfferKey },
    /// The human keeps the phone as it is.
    Keep { key: OfferKey },
    /// A later apply on the phone verified.
    LaterVerified,
}

/// The state after an event, and the line to write for it. The new state holds only once that
/// line is durable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Next {
    pub state: OfferState,
    pub record: Option<Record>,
}

/// Why [`next`] refused an event. Fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The journal holds no open offer with this key: it was decided, superseded, never made,
    /// or the journal is another one now.
    #[error("the Restore offer is not open")]
    Closed,
    /// The phone holds another state than the one the offer showed.
    #[error("the phone changed since the offer was shown")]
    Drift,
    /// The event cannot follow the journal.
    #[error("the event does not follow the journal")]
    OutOfOrder,
}

/// One transition. See the module table.
pub fn next(state: &OfferState, event: OfferEvent) -> Result<Next, Refusal> {
    use OfferEvent as E;
    use OfferState as S;
    let stay = || {
        Ok(Next {
            state: state.clone(),
            record: None,
        })
    };
    let decide = |decision, key| {
        Ok(Next {
            state: S::Decided(decision),
            record: Some(Record::Decided {
                decision,
                offer: key,
            }),
        })
    };
    match (state, event) {
        (
            S::Pending { backup, before },
            E::End {
                ended: Ended::Changed,
                seen: Some(seen),
            },
        ) => Ok(Next {
            state: S::Open(Offer {
                backup: backup.clone(),
                key: OfferKey {
                    before: *before,
                    seen,
                },
            }),
            record: Some(Record::Changed { seen }),
        }),
        (
            S::Pending { .. },
            E::End {
                ended: Ended::Changed,
                seen: None,
            },
        )
        | (S::None | S::Open(_) | S::Decided(_), E::End { .. }) => Err(Refusal::OutOfOrder),
        (S::Pending { .. } | S::Restoring { .. }, E::End { ended, .. }) => Ok(Next {
            state: S::None,
            record: Some(Record::End(ended)),
        }),
        (S::Open(o), E::Restore { key, phone }) if o.key == key => {
            if phone.is_some_and(|p| p != key.seen) {
                Err(Refusal::Drift)
            } else {
                stay()
            }
        }
        (S::Open(o), E::Restored { key }) if o.key == key => decide(Decision::Restored, key),
        (S::Open(o), E::Keep { key }) if o.key == key => decide(Decision::Kept, key),
        (S::Open(o), E::LaterVerified) => decide(Decision::Superseded, o.key),
        (_, E::Restore { .. } | E::Keep { .. }) => Err(Refusal::Closed),
        (_, E::Restored { .. } | E::LaterVerified) => stay(),
    }
}

impl OfferState {
    /// The state of a journal's whole lines, oldest first. Lines the lifecycle does not accept
    /// (a decoded journal has none) give `None`: no offer.
    pub fn of(records: &[Record]) -> Self {
        records
            .split_first()
            .and_then(|(first, rest)| rest.iter().try_fold(Self::begun(first)?, Self::after))
            .unwrap_or(Self::None)
    }

    /// The open offer, if any.
    pub fn open(&self) -> Option<&Offer> {
        match self {
            Self::Open(o) => Some(o),
            _ => None,
        }
    }

    /// The state a journal starts in with `first`, which must be an intent: an apply's names
    /// no source, a Restore's names one.
    pub(crate) fn begun(first: &Record) -> Option<Self> {
        match first {
            Record::Intent {
                kind: WriteKind::Apply,
                source: None,
                backup,
                before,
                ..
            } => Some(Self::Pending {
                backup: backup.clone(),
                before: *before,
            }),
            Record::Intent {
                kind: WriteKind::Restore,
                source: Some(source),
                before,
                target,
                ..
            } => Some(Self::Restoring {
                source: source.clone(),
                key: OfferKey {
                    before: *target,
                    seen: *before,
                },
            }),
            _ => None,
        }
    }

    /// The state after the journal line `line`: the line is the one [`next`] writes for its
    /// event. `None` when it is not.
    pub(crate) fn after(self, line: &Record) -> Option<Self> {
        let event = match line {
            Record::Intent { .. } => return None,
            Record::End(ended) => OfferEvent::End {
                ended: *ended,
                seen: None,
            },
            Record::Changed { seen } => OfferEvent::End {
                ended: Ended::Changed,
                seen: Some(*seen),
            },
            Record::Decided {
                decision: Decision::Restored,
                offer,
            } => OfferEvent::Restored { key: *offer },
            Record::Decided {
                decision: Decision::Kept,
                offer,
            } => OfferEvent::Keep { key: *offer },
            Record::Decided {
                decision: Decision::Superseded,
                ..
            } => OfferEvent::LaterVerified,
        };
        let n = next(&self, event).ok()?;
        (n.record.as_ref() == Some(line)).then_some(n.state)
    }
}
