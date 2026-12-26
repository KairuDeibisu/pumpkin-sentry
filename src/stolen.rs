//! Items an owner marked as stolen stop working until the owner has them back.
//!
//! The server has no way to switch an item off, so it is swapped for an item that does nothing,
//! looks the same and has the original inside.
//!
//! `/snitch recover` doesn't wait for the thief: it gives out the items as they were recorded, and
//! their copies are destroyed once they turn up.

use std::collections::BTreeMap;

use pumpkin_plugin_api::{
    Inventory, ItemStack, Player, Server,
    command::{CommandError, CommandSender, ConsumedArgs},
    commands::CommandHandler,
    common::NamedColor,
    scheduler,
    text::TextComponent,
};

use crate::shop::Sign;
use crate::{
    alert::{Alert, Kind, Stack, title},
    RECOVER_PERMISSION, is_owner,
    item::{Key, Tag, tag_of},
    menu::line,
    state,
};

/// Can't be used on or for anything but in a loom, which doesn't use it up.
const STAND_IN: &str = "minecraft:guster_banner_pattern";
const DATA: &str = "sentry_stolen";
/// How often inventories are searched while there are marked items, in ticks.
const SEARCH_TICKS: u64 = 20;

/// What a stand-in stands for.
#[derive(Debug, PartialEq)]
struct Held {
    alert: u64,
    owner: String,
    /// The item with its count.
    item: Tag,
}

impl Held {
    fn of(item: &Tag) -> Option<Self> {
        if item.get("id") != Some(&Tag::text(STAND_IN)) {
            return None;
        }
        let data = item.get("components")?.get("minecraft:custom_data")?.get(DATA)?;
        let (Tag::Long(alert), Tag::Text(owner)) = (data.get("alert")?, data.get("owner")?) else {
            return None;
        };
        Some(Self {
            alert: u64::try_from(*alert).ok()?,
            owner: owner.clone(),
            item: data.get("item")?.clone(),
        })
    }

    fn to_tag(&self) -> Tag {
        let id = match self.item.get("id") {
            Some(Tag::Text(id)) => id.as_str(),
            _ => STAND_IN,
        };
        let look = |key| self.item.get("components").and_then(|c| c.get(key)).cloned();
        let model = look("minecraft:item_model").unwrap_or_else(|| Tag::text(id));
        let held = Tag::compound([
            ("alert", i64::try_from(self.alert).ok().map(Tag::Long)),
            ("owner", Some(Tag::text(&self.owner))),
            ("item", Some(self.item.clone())),
        ]);
        let components = Tag::compound([
            ("minecraft:item_model", Some(model)),
            ("minecraft:custom_data", Some(Tag::compound([(DATA, Some(held))]))),
        ]);
        Tag::compound([
            ("id", Some(Tag::text(STAND_IN))),
            ("count", Some(Tag::Int(1))),
            ("components", Some(components)),
        ])
    }

    async fn to_stack(&self) -> Option<ItemStack> {
        // Without the original inside it, it would be lost.
        let original = self.item.to_stack()?;
        let stack = self.to_tag().to_stack()?;
        if Self::of(&tag_of(&stack).await).as_ref() != Some(self) {
            return None;
        }
        let name = match original.get_custom_name().await {
            Some(name) => name.get_text(),
            None => title(&original.get_registry_key().await),
        };
        let name = match original.get_count().await {
            0 | 1 => name,
            count => format!("{count}x {name}"),
        };
        stack.set_custom_name(Some(line(&name, NamedColor::Red))).await;
        let sign = state().log.alerts.get(&self.alert).map(|alert| alert.sign).unwrap_or_default();
        let lore = vec![
            line(&format!("Stolen from {}'s {}", self.owner, sign.place()), NamedColor::Red),
            line("Disabled until it is returned", NamedColor::Gray),
        ];
        stack.set_lore(lore).await;
        Some(stack)
    }
}

/// The item without what using or renaming it changes.
fn essence(item: &Tag) -> Tag {
    let mut item = item.clone();
    if let Tag::Compound(entries) = &mut item {
        entries.remove("count");
        let mut empty = false;
        if let Some(Tag::Compound(components)) = entries.get_mut("components") {
            for key in ["minecraft:damage", "minecraft:repair_cost", "minecraft:custom_name"] {
                components.remove(key);
            }
            empty = components.is_empty();
        }
        if empty {
            entries.remove("components");
        }
    }
    item
}

fn with_count(item: &Tag, count: u64) -> Tag {
    let mut item = item.clone();
    if let Tag::Compound(entries) = &mut item {
        entries.insert("count".to_owned(), Tag::Int(i32::try_from(count).unwrap_or(1)));
    }
    item
}

fn count_of(item: &Tag) -> u64 {
    match item.get("count") {
        Some(Tag::Int(count)) => u64::try_from(*count).unwrap_or(1),
        Some(Tag::Byte(count)) => u64::try_from(*count).unwrap_or(1),
        _ => 1,
    }
}

impl Stack {
    /// How many are gone from the shop.
    pub fn missing(&self) -> u64 {
        self.taken.saturating_sub(self.put)
    }
    /// How many are gone and weren't given back in another way.
    pub fn left(&self) -> u64 {
        self.missing().saturating_sub(self.recovered)
    }
    /// How many still have to be found and disabled.
    fn wanted(&self) -> u64 {
        if self.stolen { self.left().saturating_sub(self.disabled) } else { 0 }
    }
}

/// Whether there can be something to search for because of this alert.
pub fn active(alert: &Alert) -> bool {
    alert.stacks.iter().any(|stack| stack.wanted() + stack.disabled + stack.destroy > 0)
}

/// Marks an item of these alerts as stolen, or takes the mark off if it has one. Returns whether
/// it is marked now, or why it can't be.
pub fn toggle(alerts: &mut [&mut Alert], item: &Tag) -> Result<bool, &'static str> {
    if alerts.iter().any(|alert| alert.player.eq_ignore_ascii_case(&alert.owner)) {
        return Err("You took this yourself");
    }
    if alerts.iter().any(|alert| !matches!(alert.kind, Kind::Opened | Kind::Broke)) {
        return Err("Nothing was taken");
    }
    let watched = alerts.iter().any(|alert| alert.sign == Sign::Watch);
    let mut stacks: Vec<_> = alerts
        .iter_mut()
        .flat_map(|alert| &mut alert.stacks)
        .filter(|stack| stack.item == *item && stack.left() > 0)
        .collect();
    if stacks.is_empty() {
        return Err("Only items that were taken and not put back can be marked");
    }
    let mark = !stacks.iter().all(|stack| stack.stolen);
    if mark && watched {
        return Err("Only items taken from a shop can be marked as stolen");
    }
    for stack in &mut stacks {
        if mark && !stack.stolen {
            // Starts over, in case the server lost the inventory it was disabled in.
            stack.disabled = 0;
        }
        stack.stolen = mark;
    }
    Ok(mark)
}

/// What to do with an item found on a player.
enum Found {
    /// Swap this many for a stand-in.
    Take { alert: u64, index: usize, owner: String, count: u64 },
    /// Give the original back.
    Restore(Held),
    /// It was replaced already.
    Destroy { alert: u64, index: usize, count: u64, disabled: bool },
}

/// How many to destroy that aren't disabled, so they still look like any other item.
fn loose(stack: &Stack) -> u64 {
    stack.destroy.saturating_sub(stack.disabled)
}

fn check(player: &Player, uuid: &str, item: &Tag) -> Option<Found> {
    let state = state();
    if let Some(held) = Held::of(item) {
        let replaced = state.log.alerts.get(&held.alert).and_then(|alert| {
            let same = |s: &Stack| s.destroy > 0 && essence(&s.item) == essence(&held.item);
            alert.stacks.iter().position(same)
        });
        if let Some(index) = replaced {
            let count = count_of(&held.item);
            return Some(Found::Destroy { alert: held.alert, index, count, disabled: true });
        }
        // Old alerts are dropped at some point, which doesn't make the item any less stolen.
        let marked = state.log.alerts.get(&held.alert).is_none_or(|alert| {
            alert.stacks.iter().any(|s| s.stolen && essence(&s.item) == essence(&held.item))
        });
        return (!marked || is_owner(player, &held.owner)).then_some(Found::Restore(held));
    }
    let essence_of_item = essence(item);
    state.marked.iter().filter_map(|id| state.log.alerts.get(id)).find_map(|alert| {
        if alert.uuid != uuid {
            return None;
        }
        let wanted = |s: &Stack| s.wanted() + loose(s) > 0 && essence(&s.item) == essence_of_item;
        let index = alert.stacks.iter().position(wanted)?;
        let stack = &alert.stacks[index];
        if loose(stack) > 0 {
            let count = loose(stack).min(count_of(item));
            return Some(Found::Destroy { alert: alert.id, index, count, disabled: false });
        }
        let count = stack.wanted().min(count_of(item));
        Some(Found::Take { alert: alert.id, index, owner: alert.owner.clone(), count })
    })
}

/// Swaps an item that was just taken out of an inventory. Returns what belongs in its place and
/// what is left of the stack.
async fn swap(
    found: Found,
    item: &Tag,
    back: bool,
) -> Option<(Option<ItemStack>, Option<ItemStack>)> {
    let (alert, new, rest) = match &found {
        Found::Take { alert, owner, count, .. } => {
            let held =
                Held { alert: *alert, owner: owner.clone(), item: with_count(item, *count) };
            let left = count_of(item).saturating_sub(*count);
            let rest = if left > 0 { Some(with_count(item, left).to_stack()?) } else { None };
            (*alert, Some(held.to_stack().await?), rest)
        }
        Found::Restore(held) => (held.alert, Some(held.item.to_stack()?), None),
        Found::Destroy { alert, count, disabled, .. } => {
            let left = if *disabled { 0 } else { count_of(item).saturating_sub(*count) };
            let rest = if left > 0 { Some(with_count(item, left).to_stack()?) } else { None };
            (*alert, None, rest)
        }
    };
    let mut state = state();
    if let Some(record) = state.log.alerts.get_mut(&alert) {
        match &found {
            Found::Take { index, count, .. } => {
                if let Some(stack) = record.stacks.get_mut(*index) {
                    stack.disabled += count;
                }
            }
            Found::Destroy { index, count, disabled, .. } => {
                if let Some(stack) = record.stacks.get_mut(*index) {
                    stack.destroy = stack.destroy.saturating_sub(*count);
                    if *disabled {
                        stack.disabled = stack.disabled.saturating_sub(*count);
                    }
                }
            }
            Found::Restore(held) => {
                let mut left = count_of(&held.item);
                for stack in &mut record.stacks {
                    if essence(&stack.item) == essence(&held.item) {
                        let count = left.min(stack.disabled);
                        stack.disabled -= count;
                        stack.recovered += if back { count } else { 0 };
                        left -= count;
                    }
                }
            }
        }
        state.store(alert);
    }
    Some((new, rest))
}

async fn search_slot(
    player: &Player,
    uuid: &str,
    inventory: &Inventory,
    slot: u32,
    seen: &ItemStack,
) -> bool {
    let seen = tag_of(seen).await;
    if check(player, uuid, &seen).is_none() {
        return false;
    }
    // The player can move items at any time, so only what really came out of the slot counts.
    let Some(removed) = inventory.remove_item(slot).await else { return false };
    let item = tag_of(&removed).await;
    let mut put = Some(removed);
    let mut rest = None;
    let found = check(player, uuid, &item);
    if let Some(found) = found {
        let back = matches!(&found, Found::Restore(held) if is_owner(player, &held.owner));
        if let Some((new, left)) = swap(found, &item, back).await {
            (put, rest) = (new, left);
        }
    }
    for item in [put, rest].into_iter().flatten() {
        if inventory.get_item(slot).is_none() {
            inventory.set_item(slot, Some(item)).await;
        } else {
            player.get_inventory().give_item(item, true).await;
        }
    }
    true
}

/// What the player wears or holds in the off hand. These have no slot that can be emptied.
async fn search_worn(player: &Player, uuid: &str, ids: &[String]) -> bool {
    let inventory = player.get_inventory();
    let mut changed = false;
    for place in 0..5 {
        let worn = match place {
            0 => inventory.get_helmet(),
            1 => inventory.get_chestplate(),
            2 => inventory.get_leggings(),
            3 => inventory.get_boots(),
            _ => inventory.get_off_hand(),
        };
        let Some(worn) = worn else { continue };
        if !ids.contains(&bare(&worn.get_registry_key().await)) {
            continue;
        }
        let item = tag_of(&worn).await;
        let Some(found) = check(player, uuid, &item) else { continue };
        let back = matches!(&found, Found::Restore(held) if is_owner(player, &held.owner));
        let Some((new, rest)) = swap(found, &item, back).await else { continue };
        // Whatever replaces it goes to the inventory, a stand-in can't be worn.
        match place {
            0 => inventory.set_helmet(None).await,
            1 => inventory.set_chestplate(None).await,
            2 => inventory.set_leggings(None).await,
            3 => inventory.set_boots(None).await,
            _ => inventory.set_off_hand(None).await,
        }
        for item in [new, rest].into_iter().flatten() {
            inventory.give_item(item, true).await;
        }
        changed = true;
    }
    changed
}

/// An item id without its namespace, which the server leaves out in places.
fn bare(id: &str) -> String {
    id.strip_prefix("minecraft:").unwrap_or(id).to_owned()
}

/// The items worth a closer look on this player.
fn ids_to_check(uuid: &str) -> Vec<String> {
    let state = state();
    let alerts = state.marked.iter().filter_map(|id| state.log.alerts.get(id));
    let stacks = alerts.filter(|alert| alert.uuid == uuid).flat_map(|alert| &alert.stacks);
    stacks
        .filter(|stack| stack.wanted() + loose(stack) > 0)
        .filter_map(|stack| match stack.item.get("id") {
            Some(Tag::Text(id)) => Some(bare(id)),
            _ => None,
        })
        .chain([bare(STAND_IN)])
        .collect()
}

async fn search_player(player: Player) {
    let uuid = pumpkin_plugin_api::uuid::to_string(player.get_id());
    let ids = ids_to_check(&uuid);
    let mut changed = search_worn(&player, &uuid, &ids).await;
    let inventory = player.get_inventory();
    for inventory in [inventory.as_inventory(), player.get_ender_chest()] {
        for (slot, item) in (0..).zip(inventory.get_all_items()) {
            let Some(item) = item else { continue };
            if ids.contains(&bare(&item.get_registry_key().await)) {
                changed |= search_slot(&player, &uuid, &inventory, slot, &item).await;
            }
        }
    }
    if changed {
        inventory.sync();
    }
}

/// Searches everyone online as long as there is something marked.
pub fn search() {
    {
        let mut state = state();
        if state.marked.is_empty() || std::mem::replace(&mut state.searching, true) {
            return;
        }
    }
    again();
}

fn again() {
    scheduler::schedule_delayed_task(SEARCH_TICKS, |server: Server| async move {
        for player in server.get_all_players() {
            search_player(player).await;
        }
        let more = {
            let mut state = state();
            let crate::State { marked, log, .. } = &mut *state;
            marked.retain(|id| log.alerts.get(id).is_some_and(active));
            state.searching = !state.marked.is_empty();
            state.searching
        };
        if more {
            again();
        }
    });
}

/// Gives an admin every item marked as stolen and has the copies of the thieves destroyed.
pub struct Recover;
impl CommandHandler for Recover {
    async fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let fail = |text: &str| Err(CommandError::CommandFailed(TextComponent::text(text)));
        if !sender.has_permission(RECOVER_PERMISSION.to_owned()).await {
            return fail("Only admins can recover stolen items");
        }
        let Some(player) = sender.as_player() else {
            return fail("Only a player can recover stolen items");
        };
        let Recovered { items, full } = recover(&player).await;
        let count = items.values().sum::<u64>();
        if count == 0 && !full {
            return fail("There are no items marked as stolen to recover");
        }
        let say = |text: &str, color| player.send_system_message(line(text, color), false);
        for ((owner, thief, item), count) in items {
            say(&format!("{count}x {item}: {owner}'s, taken by {thief}"), NamedColor::Gold);
        }
        if count > 0 {
            say(&format!("Recovered {count} stolen items"), NamedColor::Green);
        }
        if full {
            say("Your inventory is full. Make room and run this again for the rest.", NamedColor::Red);
        }
        search();
        Ok(i32::try_from(count).unwrap_or(i32::MAX))
    }
}

#[derive(Default)]
struct Recovered {
    /// How many by owner, thief and item.
    items: BTreeMap<(String, String, String), u64>,
    /// Some didn't fit.
    full: bool,
}

async fn recover(player: &Player) -> Recovered {
    let mut done = Recovered::default();
    let todo: Vec<(u64, usize, Tag)> = {
        let state = state();
        let alerts = state.log.alerts.values();
        let stacks = alerts.flat_map(|a| (0..).zip(&a.stacks).map(|(index, s)| (a.id, index, s)));
        let left = stacks.filter(|(.., stack)| stack.stolen && stack.left() > 0);
        left.map(|(alert, index, stack)| (alert, index, stack.item.clone())).collect()
    };
    let inventory = player.get_inventory();
    for (alert, index, item) in todo {
        let Some(sample) = item.to_stack() else { continue };
        let max = u64::from(sample.get_max_count().await.max(1));
        let free = inventory.get_storage_contents().iter().filter(|slot| slot.is_none()).count();
        let label = title(&Key::of(&sample).await.label);
        // Booked before it is given, so running this twice at once can't give it twice.
        let count = {
            let mut state = state();
            let Some(record) = state.log.alerts.get_mut(&alert) else { continue };
            let names = (record.owner.clone(), record.player.clone(), label);
            let Some(stack) = record.stacks.get_mut(index) else { continue };
            // Someone may have put more in the chest meanwhile and moved the list.
            if stack.item != item || !stack.stolen {
                continue;
            }
            let count = stack.left();
            if count.div_ceil(max) > free as u64 {
                done.full = true;
                continue;
            }
            book(stack);
            *done.items.entry(names).or_default() += count;
            state.marked.insert(alert);
            state.store(alert);
            count
        };
        let mut left = count;
        while left > 0 {
            let now = left.min(max);
            left -= now;
            if let Some(stack) = with_count(&item, now).to_stack() {
                inventory.give_item(stack, true).await;
            }
        }
    }
    inventory.sync();
    done
}

/// Notes that everything missing was replaced.
fn book(stack: &mut Stack) {
    let count = stack.left();
    stack.recovered += count;
    stack.destroy += count;
}

/// Lines for the owner about a mark.
pub fn status(stack: &Stack) -> Option<String> {
    let missing = stack.missing();
    if !stack.stolen || missing == 0 {
        return None;
    }
    let mut text = format!("Stolen: {} of {missing} disabled", stack.disabled);
    if stack.recovered > 0 {
        text += &format!(", {} recovered", stack.recovered);
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(damage: i32, efficiency: i32) -> Tag {
        let enchantments = Tag::compound([("minecraft:efficiency", Some(Tag::Int(efficiency)))]);
        let components = Tag::compound([
            ("minecraft:enchantments", Some(enchantments)),
            ("minecraft:damage", Some(Tag::Int(damage))),
        ]);
        Tag::compound([
            ("id", Some(Tag::text("minecraft:diamond_pickaxe"))),
            ("components", Some(components)),
        ])
    }

    fn stack(taken: u64, put: u64) -> Stack {
        Stack { item: pick(0, 4), taken, put, ..Stack::default() }
    }

    fn alert(stacks: Vec<Stack>) -> Alert {
        Alert { player: "Bob".into(), owner: "Alice".into(), stacks, ..Alert::default() }
    }

    #[test]
    fn use_does_not_hide_an_item_but_enchantments_tell_it_apart() {
        assert_eq!(essence(&pick(0, 4)), essence(&with_count(&pick(900, 4), 1)));
        assert_ne!(essence(&pick(0, 4)), essence(&pick(0, 3)));
        let plain = Tag::compound([("id", Some(Tag::text("minecraft:dirt")))]);
        let used = Tag::compound([("minecraft:damage", Some(Tag::Int(1)))]);
        let mut dirt = plain.clone();
        if let Tag::Compound(entries) = &mut dirt {
            entries.insert("components".into(), used);
        }
        assert_eq!(essence(&dirt), plain);
    }

    #[test]
    fn a_stand_in_keeps_the_exact_item() {
        let held = Held { alert: 7, owner: "Alice".into(), item: with_count(&pick(900, 4), 3) };
        let tag = held.to_tag();
        assert_eq!(Held::of(&tag), Some(held));
        let model = tag.get("components").unwrap().get("minecraft:item_model");
        assert_eq!(model, Some(&Tag::text("minecraft:diamond_pickaxe")));
        assert_eq!(Held::of(&pick(0, 4)), None);
    }

    #[test]
    fn only_what_is_missing_is_wanted() {
        let mut one = alert(vec![stack(5, 2)]);
        assert!(!active(&one));
        assert_eq!(toggle(&mut [&mut one], &pick(0, 4)), Ok(true));
        assert_eq!((one.stacks[0].wanted(), active(&one)), (3, true));
        one.stacks[0].disabled = 2;
        assert_eq!(one.stacks[0].wanted(), 1);
        one.stacks[0].recovered = 1;
        assert_eq!((one.stacks[0].wanted(), active(&one)), (0, true));
        assert_eq!(toggle(&mut [&mut one], &pick(0, 4)), Ok(false));
        // The disabled ones still have to be given back.
        assert!(active(&one));
    }

    #[test]
    fn recovered_items_cannot_be_recovered_again() {
        let mut one = alert(vec![stack(5, 1)]);
        toggle(&mut [&mut one], &pick(0, 4)).unwrap();
        one.stacks[0].disabled = 3;
        book(&mut one.stacks[0]);
        let now = &one.stacks[0];
        // Three copies are disabled, one still looks like any other.
        assert_eq!((now.recovered, now.destroy, loose(now)), (4, 4, 1));
        assert_eq!((now.left(), now.wanted(), active(&one)), (0, 0, true));
        assert!(toggle(&mut [&mut one], &pick(0, 4)).is_err());
        book(&mut one.stacks[0]);
        assert_eq!((one.stacks[0].recovered, one.stacks[0].destroy), (4, 4));
    }

    #[test]
    fn some_things_cannot_be_marked() {
        let mut returned = alert(vec![stack(1, 1)]);
        assert!(toggle(&mut [&mut returned], &pick(0, 4)).is_err());
        let mut own = Alert { owner: "bob".into(), ..alert(vec![stack(1, 0)]) };
        assert!(toggle(&mut [&mut own], &pick(0, 4)).is_err());
        assert!(!own.stacks[0].stolen);
        let mut other = alert(vec![stack(1, 0)]);
        assert!(toggle(&mut [&mut other], &pick(0, 5)).is_err());
        let mut watched = Alert { sign: Sign::Watch, ..alert(vec![stack(1, 0)]) };
        assert!(toggle(&mut [&mut watched], &pick(0, 4)).is_err());
        // A mark from when that was possible still comes off.
        watched.stacks[0].stolen = true;
        assert_eq!(toggle(&mut [&mut watched], &pick(0, 4)), Ok(false));
    }
}
