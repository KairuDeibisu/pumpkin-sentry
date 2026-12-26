//! Works out who took what from how the chest and the players' inventories change.

use std::collections::{BTreeMap, HashMap};

use crate::{
    alert::Stack,
    item::Key,
};

pub type Counts = HashMap<Key, i64>;

#[derive(Default)]
pub struct Tally {
    /// Everything that went out of and into the chest, without cancelling out.
    out: Counts,
    into: Counts,
    unsure: Counts,
    inventory: Counts,
}

impl Tally {
    pub fn new(inventory: Counts) -> Self {
        Self { inventory, ..Default::default() }
    }

    pub fn all_taken(items: Counts) -> Self {
        Self { out: items, ..Default::default() }
    }

    pub fn taken(&self) -> BTreeMap<String, u64> {
        by_id(&self.out)
    }

    /// What of `taken` went back in, the same item with the same components.
    pub fn returned(&self) -> BTreeMap<String, u64> {
        let back = |(key, n): (&Key, &i64)| (key.clone(), (*n).min(get(&self.out, key)));
        by_id(&self.into.iter().map(back).collect())
    }

    /// What was put in beyond that.
    pub fn added(&self) -> BTreeMap<String, u64> {
        let extra = |(key, n): (&Key, &i64)| (key.clone(), n - get(&self.out, key));
        by_id(&self.into.iter().map(extra).collect())
    }

    /// Every kind of item that moved, with the ones that were taken and kept first.
    pub fn stacks(&self) -> Vec<Stack> {
        let amount = |counts, key| get(counts, key).unsigned_abs();
        let mut keys: Vec<&Key> = self.out.keys().chain(self.into.keys()).collect();
        keys.sort();
        keys.dedup();
        keys.sort_by_key(|key| get(&self.out, key) <= get(&self.into, key));
        keys.into_iter()
            .map(|key| Stack {
                item: key.stored(),
                taken: amount(&self.out, key),
                put: amount(&self.into, key),
                ..Stack::default()
            })
            .collect()
    }

    pub fn unsure(&self) -> BTreeMap<String, u64> {
        by_id(&self.unsure)
    }
}

fn by_id(counts: &Counts) -> BTreeMap<String, u64> {
    let mut ids = BTreeMap::new();
    for (Key { label: id, .. }, amount) in counts {
        if let Ok(amount @ 1..) = u64::try_from(*amount) {
            *ids.entry(id.clone()).or_default() += amount;
        }
    }
    ids
}

fn get(counts: &Counts, key: &Key) -> i64 {
    counts.get(key).copied().unwrap_or(0)
}

/// Splits what changed in the chest between the players who have it open. `inventories` has one
/// entry for each viewer, in the same order.
///
/// Alone, a player gets the whole difference, which also covers items thrown straight out of the
/// chest. With other players or a hopper there, each player gets what reached their inventory.
pub fn split(
    before: &Counts,
    after: &Counts,
    viewers: &mut [&mut Tally],
    inventories: Vec<Counts>,
    hopper: bool,
) {
    let alone = viewers.len() == 1 && !hopper;
    let mut keys: Vec<&Key> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        let mut gone = get(before, key) - get(after, key);
        for (viewer, inventory) in viewers.iter_mut().zip(&inventories) {
            let gained = get(inventory, key) - get(&viewer.inventory, key);
            let share = if alone {
                gone
            } else if gone > 0 {
                gained.clamp(0, gone)
            } else {
                gained.clamp(gone, 0)
            };
            if share != 0 {
                let total = if share > 0 { &mut viewer.out } else { &mut viewer.into };
                *total.entry(key.clone()).or_default() += share.abs();
                gone -= share;
            }
        }
        if gone > 0 {
            for viewer in viewers.iter_mut() {
                *viewer.unsure.entry(key.clone()).or_default() += gone;
            }
        }
    }
    for (viewer, inventory) in viewers.iter_mut().zip(inventories) {
        viewer.inventory = inventory;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(items: &[(&str, i64)]) -> Counts {
        items.iter().map(|(id, n)| (Key { label: (*id).to_owned(), item: String::new() }, *n)).collect()
    }
    fn taken(items: &[(&str, u64)]) -> BTreeMap<String, u64> {
        items.iter().map(|(id, n)| ((*id).to_owned(), *n)).collect()
    }

    #[test]
    fn alone_gets_everything_even_when_thrown_out() {
        let mut a = Tally::default();
        let (before, after) = (counts(&[("dia", 10), ("oak", 3)]), counts(&[("dia", 4), ("dirt", 1)]));
        split(&before, &after, &mut [&mut a], vec![counts(&[])], false);
        assert_eq!(a.taken(), taken(&[("dia", 6), ("oak", 3)]));
        assert!(a.unsure().is_empty());
    }

    #[test]
    fn taking_and_putting_back_are_both_kept() {
        let mut a = Tally::default();
        let (full, less) = (counts(&[("dia", 10)]), counts(&[("dia", 4)]));
        split(&full, &less, &mut [&mut a], vec![counts(&[("dia", 6)])], false);
        split(&less, &full, &mut [&mut a], vec![counts(&[])], false);
        assert_eq!((a.taken(), a.returned()), (taken(&[("dia", 6)]), taken(&[("dia", 6)])));
        split(&full, &counts(&[("dia", 15)]), &mut [&mut a], vec![counts(&[])], false);
        assert_eq!((a.returned(), a.added()), (taken(&[("dia", 6)]), taken(&[("dia", 5)])));
    }

    #[test]
    fn two_players_are_told_apart() {
        let (mut a, mut b) = (Tally::new(counts(&[("dia", 1)])), Tally::default());
        split(
            &counts(&[("dia", 10), ("oak", 5)]),
            &counts(&[("dia", 7)]),
            &mut [&mut a, &mut b],
            vec![counts(&[("dia", 4)]), counts(&[("oak", 5)])],
            false,
        );
        assert_eq!(a.taken(), taken(&[("dia", 3)]));
        assert_eq!(b.taken(), taken(&[("oak", 5)]));
        assert!(a.unsure().is_empty() && b.unsure().is_empty());
    }

    #[test]
    fn a_hopper_is_not_blamed_on_the_player() {
        let mut a = Tally::default();
        let inventory = vec![counts(&[("dia", 2)])];
        split(&counts(&[("dia", 10)]), &counts(&[("dia", 7)]), &mut [&mut a], inventory, true);
        assert_eq!(a.taken(), taken(&[("dia", 2)]));
        assert_eq!(a.unsure(), taken(&[("dia", 1)]));
    }

    #[test]
    fn swapping_for_a_worse_copy_is_taking() {
        let key = |item: &str| Key { label: "sword".into(), item: item.into() };
        let (good, bad) = (key("sharp"), key("blunt"));
        let mut a = Tally::default();
        split(&[(good, 1)].into(), &[(bad, 1)].into(), &mut [&mut a], vec![counts(&[])], false);
        assert_eq!((a.taken(), a.added()), (taken(&[("sword", 1)]), taken(&[("sword", 1)])));
        assert!(a.returned().is_empty());
    }
}
