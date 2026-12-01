//! Judging a readback as the app does: through a `Session` on the target, with the reply as the
//! phone's last answer. The comparator is crate-private, so this is the only way in.
#![allow(dead_code)]
// The helpers take the policy as `Session::compare_readback` does.
#![allow(clippy::trivially_copy_pass_by_ref)]

use std::sync::Arc;

use tidy_core::{
    DecodeError, Grid, Looks, Mismatch, RawReply, ReadbackPolicy, Session, Tolerance, Unproven,
    Unverifiable, Verdict, WriteFacts,
};

/// A session whose draft is a target, and the record of its phone's answers.
pub struct Judge {
    pub session: Session,
    pub looks: Looks,
    grid: Arc<Grid>,
}

impl Judge {
    /// A session on `expect` with the default grid.
    pub fn new(expect: &RawReply) -> Self {
        Self::with_grid(expect, Arc::new(Grid::default()))
    }

    pub fn with_grid(expect: &RawReply, grid: Arc<Grid>) -> Self {
        let looks = Looks::new();
        let (session, _) = Session::read(expect, grid.clone(), &looks).expect("target decodes");
        Self {
            session,
            looks,
            grid,
        }
    }

    /// The phone answered with `read`: judge it against the draft.
    pub fn judge(
        &mut self,
        read: &RawReply,
        before: &RawReply,
        f: &WriteFacts,
        p: &ReadbackPolicy,
    ) -> Verdict {
        self.try_judge(read, before, f, p).expect("a judgement")
    }

    /// [`Judge::judge`], with the error of an error envelope.
    pub fn try_judge(
        &mut self,
        read: &RawReply,
        before: &RawReply,
        f: &WriteFacts,
        p: &ReadbackPolicy,
    ) -> Result<Verdict, DecodeError> {
        self.looks.saw(read);
        self.session
            .compare_readback(read, self.grid.clone(), before, f, p)
    }
}

/// `read` judged against the target `expect` decodes to, `before` read before the write.
pub fn judge(
    read: &RawReply,
    expect: &RawReply,
    before: &RawReply,
    f: &WriteFacts,
    p: &ReadbackPolicy,
) -> Verdict {
    Judge::new(expect).judge(read, before, f, p)
}

/// A verdict without its proof: two judgements of other replies compare equal on this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plain {
    Match(Vec<Tolerance>, Vec<Unverifiable>),
    Unchanged,
    Inconclusive(Vec<Tolerance>, Unproven),
    Mismatch(Vec<Mismatch>),
}

pub fn plain(v: Verdict) -> Plain {
    match v {
        Verdict::Match {
            tolerated,
            unverified,
            ..
        } => Plain::Match(tolerated, unverified),
        Verdict::Unchanged => Plain::Unchanged,
        Verdict::Inconclusive { tolerated, reason } => Plain::Inconclusive(tolerated, reason),
        Verdict::Mismatch(m) => Plain::Mismatch(m),
    }
}
