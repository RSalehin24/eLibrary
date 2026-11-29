//! The conservation ledger (block-ir README, INV-ING-014): every input block is placed in the
//! output exactly once or dropped with a reason from a closed list; `verify` proves it, and a
//! failure is a review item, never a silent pass.

use std::collections::{BTreeMap, BTreeSet};

use contracts_ids::SectionId;

use crate::BlockId;

/// Where a placed block ended up: a section and its position in that section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    pub section: SectionId,
    pub index: u32,
}

/// Why a block was dropped. A new reason needs a reviewed plan change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasonCode {
    SourceChrome,
    /// The same text is kept in the named block, which must itself be placed.
    DuplicateOf(BlockId),
    InlineTocSuperseded,
    TitleAuthorEcho,
    EmptyAfterNormalization,
    SeparatorOnly,
    PromotedCopy,
}

/// Why a ledger entry was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    /// The id appears twice in the input.
    #[error("block {0} appears twice in the input")]
    DuplicateInput(BlockId),
    /// The id is not an input block.
    #[error("block {0} is not an input block")]
    UnknownBlock(BlockId),
    /// The block was already placed or dropped.
    #[error("block {0} is already accounted for")]
    AlreadyAccounted(BlockId),
}

/// What `verify` found wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConservationFailure {
    /// Input blocks that were neither placed nor dropped.
    pub missing: Vec<BlockId>,
    /// Drops that point at a block that is not placed.
    pub dangling_duplicates: Vec<BlockId>,
}

/// The accounting of one stage's input blocks.
#[derive(Debug, Clone)]
pub struct Ledger {
    input: BTreeSet<BlockId>,
    placed: BTreeMap<BlockId, Location>,
    dropped: BTreeMap<BlockId, ReasonCode>,
}

/// The ids of `ids` that are not seen for the first time.
fn first_repeat(ids: impl IntoIterator<Item = BlockId>) -> (BTreeSet<BlockId>, Option<BlockId>) {
    let mut seen = BTreeSet::new();
    let repeat = ids.into_iter().find(|id| !seen.insert(*id));
    (seen, repeat)
}

impl Ledger {
    /// A ledger for these input blocks.
    ///
    /// # Errors
    /// [`LedgerError::DuplicateInput`] when an id appears twice.
    pub fn from_input(ids: impl IntoIterator<Item = BlockId>) -> Result<Self, LedgerError> {
        let (input, repeat) = first_repeat(ids);
        match repeat {
            Some(id) => Err(LedgerError::DuplicateInput(id)),
            None => Ok(Self::empty(input)),
        }
    }

    fn empty(input: BTreeSet<BlockId>) -> Self {
        Self {
            input,
            placed: BTreeMap::new(),
            dropped: BTreeMap::new(),
        }
    }

    fn open(&self, id: BlockId) -> Result<(), LedgerError> {
        let known = self.input.contains(&id);
        let done = self.placed.contains_key(&id) || self.dropped.contains_key(&id);
        match (known, done) {
            (false, _) => Err(LedgerError::UnknownBlock(id)),
            (true, true) => Err(LedgerError::AlreadyAccounted(id)),
            (true, false) => Ok(()),
        }
    }

    /// Records that `id` was placed at `location`.
    ///
    /// # Errors
    /// The block is unknown or already accounted for.
    pub fn place(&mut self, id: BlockId, location: Location) -> Result<(), LedgerError> {
        self.open(id)?;
        self.placed.insert(id, location);
        Ok(())
    }

    /// Records that `id` was dropped for `reason`.
    ///
    /// # Errors
    /// The block is unknown or already accounted for.
    pub fn drop_block(&mut self, id: BlockId, reason: ReasonCode) -> Result<(), LedgerError> {
        self.open(id)?;
        self.dropped.insert(id, reason);
        Ok(())
    }

    #[must_use]
    pub fn placed_count(&self) -> usize {
        self.placed.len()
    }

    #[must_use]
    pub fn dropped_count(&self) -> usize {
        self.dropped.len()
    }

    /// The reason a block was dropped, if it was.
    #[must_use]
    pub fn reason_of(&self, id: BlockId) -> Option<ReasonCode> {
        self.dropped.get(&id).copied()
    }

    /// The ids placed so far, in id order: the input of the next stage.
    pub fn placed_ids(&self) -> impl Iterator<Item = BlockId> + '_ {
        self.placed.keys().copied()
    }

    /// Checks that every input block is accounted for and every duplicate drop points at a
    /// placed block.
    ///
    /// # Errors
    /// [`ConservationFailure`] naming the blocks at fault.
    pub fn verify(&self) -> Result<(), ConservationFailure> {
        let missing: Vec<BlockId> = self
            .input
            .iter()
            .filter(|id| !self.placed.contains_key(id) && !self.dropped.contains_key(id))
            .copied()
            .collect();
        let dangling_duplicates: Vec<BlockId> = self
            .dropped
            .iter()
            .filter(|(_, reason)| self.dangles(**reason))
            .map(|(id, _)| *id)
            .collect();
        let clean = missing.is_empty() && dangling_duplicates.is_empty();
        clean.then_some(()).ok_or(ConservationFailure {
            missing,
            dangling_duplicates,
        })
    }

    fn dangles(&self, reason: ReasonCode) -> bool {
        matches!(reason, ReasonCode::DuplicateOf(target) if !self.placed.contains_key(&target))
    }
}

#[cfg(test)]
mod tests {
    use contracts_ids::SectionId;
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;

    fn id(n: u32) -> BlockId {
        BlockId::derive("page", "p", n)
    }

    fn here(index: u32) -> Location {
        Location {
            section: SectionId::from_uuid(Uuid::from_u128(1)),
            index,
        }
    }

    fn ledger(count: u32) -> Result<Ledger, LedgerError> {
        Ledger::from_input((0..count).map(id))
    }

    #[test]
    fn a_complete_accounting_verifies() -> Result<(), LedgerError> {
        let mut ledger = ledger(3)?;
        ledger.place(id(0), here(0))?;
        ledger.place(id(1), here(1))?;
        ledger.drop_block(id(2), ReasonCode::SourceChrome)?;
        assert_eq!(ledger.verify(), Ok(()));
        assert_eq!((ledger.placed_count(), ledger.dropped_count()), (2, 1));
        Ok(())
    }

    #[test]
    fn a_block_left_out_is_reported_missing() -> Result<(), LedgerError> {
        let mut ledger = ledger(2)?;
        ledger.place(id(0), here(0))?;
        let failure = ledger.verify().err();
        assert_eq!(failure.map(|f| f.missing), Some(vec![id(1)]));
        Ok(())
    }

    #[test]
    fn unknown_and_doubled_entries_are_refused() -> Result<(), LedgerError> {
        let mut ledger = ledger(2)?;
        assert_eq!(
            ledger.place(id(9), here(0)),
            Err(LedgerError::UnknownBlock(id(9)))
        );
        ledger.place(id(0), here(0))?;
        assert_eq!(
            ledger.place(id(0), here(1)),
            Err(LedgerError::AlreadyAccounted(id(0)))
        );
        assert_eq!(
            ledger.drop_block(id(0), ReasonCode::SeparatorOnly),
            Err(LedgerError::AlreadyAccounted(id(0)))
        );
        assert!(matches!(
            Ledger::from_input([id(1), id(1)]),
            Err(LedgerError::DuplicateInput(_))
        ));
        Ok(())
    }

    #[test]
    fn a_duplicate_drop_must_point_at_a_placed_block() -> Result<(), LedgerError> {
        let mut ledger = ledger(3)?;
        ledger.place(id(0), here(0))?;
        ledger.drop_block(id(1), ReasonCode::DuplicateOf(id(0)))?;
        ledger.drop_block(id(2), ReasonCode::DuplicateOf(id(1)))?;
        let failure = ledger.verify().err();
        assert_eq!(failure.map(|f| f.dangling_duplicates), Some(vec![id(2)]));
        Ok(())
    }

    proptest! {
        #[test]
        fn any_split_into_placed_and_dropped_conserves(plan in proptest::collection::vec(any::<bool>(), 0..60)) {
            let count = u32::try_from(plan.len()).unwrap_or(0);
            let mut ledger = ledger(count).map_err(|e| TestCaseError::fail(format!("{e:?}")))?;
            for (n, place) in (0..count).zip(&plan) {
                let done = if *place {
                    ledger.place(id(n), here(n))
                } else {
                    ledger.drop_block(id(n), ReasonCode::SourceChrome)
                };
                prop_assert!(done.is_ok());
            }
            prop_assert_eq!(ledger.verify(), Ok(()));
            prop_assert_eq!(ledger.placed_count() + ledger.dropped_count(), plan.len());
        }

        #[test]
        fn leaving_out_any_one_block_is_always_caught(count in 1_u32..40, skip in 0_u32..40) {
            let skip = skip % count;
            let mut ledger = ledger(count).map_err(|e| TestCaseError::fail(format!("{e:?}")))?;
            for n in (0..count).filter(|n| *n != skip) {
                prop_assert!(ledger.place(id(n), here(n)).is_ok());
            }
            let failure = ledger.verify().err();
            prop_assert_eq!(failure.map(|f| f.missing), Some(vec![id(skip)]));
        }
    }
}
