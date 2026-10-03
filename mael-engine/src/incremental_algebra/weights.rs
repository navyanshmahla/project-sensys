use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use std::collections::BTreeMap;

/// A finite integer-weighted collection. This is algebraic data, not a storage
/// recommendation. Consolidation happens before snapshot validity is checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZSet<T: Ord>(BTreeMap<T, BigInt>);

impl<T: Ord> Default for ZSet<T> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<T: Ord + Clone> ZSet<T> {
    pub fn from_changes(changes: impl IntoIterator<Item = (T, BigInt)>) -> Self {
        let mut result = Self::default();
        for (row, weight) in changes {
            let value = result.0.entry(row).or_default();
            *value += weight;
        }
        result.0.retain(|_, weight| !weight.is_zero());
        result
    }

    pub fn iter(&self) -> impl Iterator<Item = (&T, &BigInt)> {
        self.0.iter()
    }

    pub fn weight(&self, row: &T) -> BigInt {
        self.0.get(row).cloned().unwrap_or_default()
    }

    pub fn add(&self, other: &Self) -> Self {
        Self::from_changes(
            self.iter()
                .chain(other.iter())
                .map(|(r, w)| (r.clone(), w.clone())),
        )
    }

    pub fn negate(&self) -> Self {
        Self::from_changes(self.iter().map(|(r, w)| (r.clone(), -w)))
    }

    pub fn difference(&self, old: &Self) -> Self {
        self.add(&old.negate())
    }

    pub fn is_snapshot(&self) -> bool {
        self.0.values().all(|w| w.is_positive())
    }

    /// Atomic application: an invalid retraction leaves the old snapshot intact.
    pub fn applied(&self, delta: &Self) -> Result<Self, &'static str> {
        if !self.is_snapshot() {
            return Err("old collection is not a nonnegative snapshot");
        }
        let next = self.add(delta);
        if !next.is_snapshot() {
            return Err("retraction exceeds existing multiplicity");
        }
        Ok(next)
    }
}
