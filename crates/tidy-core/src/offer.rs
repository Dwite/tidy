//! The Restore-offer lifecycle (G10), in one place: one state per journal ([`OfferState`]) and
//! one transition function ([`next`]). The engine decides nothing about an offer on its own: it
//! feeds [`next`] an event, writes the line [`next`] returns, and shows an offer only when the
//! journal's durable lines say it is [`OfferState::Open`]. The journal's line order is this same
//! function ([`OfferState::of`]), so a line the lifecycle does not accept is never written, and a
//! journal that holds one is corrupt.
//!
//! An apply that leaves the phone in a third state (`Changed`) offers a Restore of its backup.
//! The offer is the backup's content (`before`) and the phone state the apply saw last (`seen`):
//! [`OfferKey`]. `seen` is a whole observation ([`PhoneRead`]): the Home Screen's content and the
//! grid it was read on, so a phone that changed only its grid holds another state. `seen` is fixed when the offer opens and never refreshed: a Restore sends only
//! over the phone state the human was shown with the offer.
//!
//! | State | Event | Next state | Line written |
//! |---|---|---|---|
//! | none (new journal) | an apply's intent | `Pending` | `intent apply - - -` |
//! | none (new journal) | a Restore's intent, of offer K of apply S | `Restoring { S, K }` | `intent restore S K` (K copied from S's open offer) |
//! | `Pending` | `End(Changed)`, with the last read `seen` | `Open { backup, K = (before, seen) }` | `changed <seen>` |
//! | `Pending` | `End(Changed)`, no read | refused (`OutOfOrder`): the journal stays pending | none |
//! | `Pending` | `End(Verified)` | `Closing(Verified)`, cause `Supersede` | `ending verified` |
//! | `Pending` | `End(other)` | `None` | `end <word>` |
//! | `Restoring { S, K }` | `End(Restored)` | `Closing(Restored)`, cause `Decide { S, K }` | `ending restored` |
//! | `Restoring` | `End(other)` | `None` | `end <word>` |
//! | `Closing(e)` | `End(e)` | `None`, after its cause | `end <e>` |
//! | `Closing(e)` | `End(other)` | refused (`OutOfOrder`) | none |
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
//! An end that causes events on other journals ([`Cause`]) is written in two lines: `ending
//! <word>` fixes the end, then [`Next::cause`] goes to the other journals, then `end <word>`
//! closes the journal. A decision line on another journal is written only once the end that
//! causes it is durable, so it never stands for an end that did not happen (issue 19). A crash
//! after `ending` leaves the journal `Closing`: it still blocks new writes, and recovery
//! finishes it with the same end, without a read of the phone, and sends the cause again (each
//! event is a no-op the second time). A crash before `ending` leaves it pending, with no cause
//! sent: recovery reads the phone and may reach another end.
//!
//! Who sends which event (the engine):
//!
//! - `End`: the end of a live apply or Restore, and of recovery; for a `Closing` journal, again,
//!   with the end its `ending` line names.
//! - `Restore`: the look of a Restore (phone not read yet), and again right before its send,
//!   under the lock, with the content of the look's read.
//! - `Restored`: the cause of a Restore journal's `End(Restored)` (live or in recovery), sent to
//!   the source journal its intent names, with the key the intent copied; and a live Restore that finds the phone already
//!   restored (it has no journal), before it releases the lock.
//! - `Keep`: the human keeps the phone as it is.
//! - `LaterVerified`: the cause of an apply journal's `End(Verified)`, live or in recovery,
//!   sent to every other journal of the phone.
//!
//! An offer is shown only from `Open`, read back from the journal: never from a pending journal,
//! whatever the live run saw.

use crate::journal::{ApplyId, BackupId, Decision, Ended, PhoneRead, Record, WriteKind};
use crate::raw::ContentDigest;

/// Which offer: the content of the backup a Restore sends, and the phone state shown with the
/// offer. A decision line names it, so a decision never closes another offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OfferKey {
    /// The content of the backup: the apply's state before.
    pub before: ContentDigest,
    /// The phone state the apply saw last (the last read of its complete settle window), content
    /// and grid. A Restore sends only over this state.
    pub seen: PhoneRead,
}

/// The offer a Restore restores: the journal that holds it, and its key as that journal holds
/// it. A Restore's intent copies both from the open offer it was approved for, so the decision a
/// landed Restore sends names that very key: the key is never built again from the backup or
/// the Restore's target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferSource {
    pub apply: ApplyId,
    pub key: OfferKey,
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
    /// The journal wrote the end it closes with (`ending <word>`), and not yet its end line.
    /// The end is fixed: [`next`] accepts only that end again, and sends `cause` before the
    /// end line. Blocks new writes, as a pending journal does.
    Closing {
        ended: Ended,
        cause: Cause,
    },
    /// Shown on every recovery until a decision line closes it.
    Open(Offer),
    Decided(Decision),
}

/// What happened to an offer, or what is asked of it. See the module table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferEvent {
    /// The journal ends. `seen`: the last read of a complete settle window, content and grid.
    End {
        ended: Ended,
        seen: Option<PhoneRead>,
    },
    /// May a Restore of `key` go on? `phone`: the phone now, content and grid, `None` before it
    /// is read.
    Restore {
        key: OfferKey,
        phone: Option<PhoneRead>,
    },
    /// A Restore of `key` landed, or found the phone already restored.
    Restored { key: OfferKey },
    /// The human keeps the phone as it is.
    Keep { key: OfferKey },
    /// A later apply on the phone verified.
    LaterVerified,
}

/// The state after an event, the line to write for it, and what it causes elsewhere. The new
/// state holds only once that line is durable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Next {
    pub state: OfferState,
    pub record: Option<Record>,
    /// Events for other journals, to write before `record`. Only an end line of a `Closing`
    /// journal has one: its end is durable before any of them.
    pub cause: Option<Cause>,
}

/// What an end line causes on other journals of the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// An apply verified: send [`OfferEvent::LaterVerified`] to every other journal.
    Supersede,
    /// A Restore landed: send [`OfferEvent::Restored`] with `key` to the journal of `source`.
    Decide { source: ApplyId, key: OfferKey },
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
            cause: None,
        })
    };
    let decide = |decision, key| {
        Ok(Next {
            state: S::Decided(decision),
            record: Some(Record::Decided {
                decision,
                offer: key,
            }),
            cause: None,
        })
    };
    let end = |ended, cause| {
        Ok(Next {
            state: S::None,
            record: Some(Record::End(ended)),
            cause,
        })
    };
    let closing = |ended, cause| {
        Ok(Next {
            state: S::Closing { ended, cause },
            record: Some(Record::Ending(ended)),
            cause: None,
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
            cause: None,
        }),
        (
            S::Pending { .. },
            E::End {
                ended: Ended::Changed,
                seen: None,
            },
        )
        | (S::None | S::Open(_) | S::Decided(_), E::End { .. }) => Err(Refusal::OutOfOrder),
        (S::Closing { ended, cause }, E::End { ended: e, .. }) => {
            if *ended == e {
                end(e, Some(cause.clone()))
            } else {
                Err(Refusal::OutOfOrder)
            }
        }
        (
            S::Pending { .. },
            E::End {
                ended: Ended::Verified,
                ..
            },
        ) => closing(Ended::Verified, Cause::Supersede),
        (
            S::Restoring { source, key },
            E::End {
                ended: Ended::Restored,
                ..
            },
        ) => closing(
            Ended::Restored,
            Cause::Decide {
                source: source.clone(),
                key: *key,
            },
        ),
        (S::Pending { .. } | S::Restoring { .. }, E::End { ended, .. }) => end(ended, None),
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
                source: Some(OfferSource { apply, key }),
                ..
            } => Some(Self::Restoring {
                source: apply.clone(),
                key: *key,
            }),
            _ => None,
        }
    }

    /// The state after the journal line `line`: the line is the one [`next`] writes for its
    /// event. `None` when it is not.
    pub(crate) fn after(self, line: &Record) -> Option<Self> {
        let event = match line {
            Record::Intent { .. } => return None,
            Record::End(ended) | Record::Ending(ended) => OfferEvent::End {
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
