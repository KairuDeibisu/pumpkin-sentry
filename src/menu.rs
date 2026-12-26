//! The list of shops and the alerts of each: chests full of items on Java, forms on Bedrock.

use std::{collections::HashMap, sync::Arc};

use pumpkin_plugin_api::{
    Inventory, ItemStack, Player, Screen, Server,
    command::{CommandError, CommandSender, ConsumedArgs},
    commands::CommandHandler,
    common::NamedColor,
    forms::{FormResponse, SimpleFormBuilder},
    gui::Gui,
    scheduler,
    text::TextComponent,
};

use crate::{
    ALL_PERMISSION, PlayerId, Skin,
    alert::{self, Stack, Tone},
    group::{Group, ShopEntry, ShopKey, Sort},
    id_of,
    item::{Key, Tag},
    place_old_alerts,
    shop::Sign,
    State, state, stolen,
};

/// Shops or heads on a page. The last row of the chest has the buttons.
const HEADS: usize = 45;
const BACK: usize = 45;
const PAGE: usize = 49;
const FORWARD: usize = 53;
/// Alerts on a page of a Bedrock form.
const FORM_ALERTS: usize = 8;
/// Shops on a page of a Bedrock form.
const FORM_SHOPS: usize = 20;

/// An open list of shops. Later alerts, those after `newest`, stay out of it and of the lists it
/// leads to, so pages don't shift while reading.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shops {
    page: usize,
    newest: u64,
    /// Every shop instead of only the player's own.
    all: bool,
}

/// An open list of the alerts of a shop.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    page: usize,
    shop: ShopKey,
    /// The list of shops it was opened from.
    shops: Shops,
}

#[derive(Clone)]
enum Chest {
    Shops(Arc<Inventory>, Shops, Vec<ShopKey>),
    /// The numbers are the newest alerts of the heads in it.
    List(Arc<Inventory>, Place, Vec<u64>),
    /// The items of the head with this newest alert. The place is where Back leads.
    Items(Arc<Inventory>, Place, u64, Vec<Tag>),
}

/// What a button of a Bedrock form does.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    Shops(Shops),
    List(Place),
    Items(u64, Place),
    Mark(u64, Tag, Place),
    Close,
}

#[derive(Default)]
pub struct Menus {
    chests: HashMap<PlayerId, Chest>,
    forms: HashMap<PlayerId, (u32, Vec<Action>)>,
}

impl Menus {
    pub fn has_chest(&self, player: PlayerId) -> bool {
        self.chests.contains_key(&player)
    }
    pub fn close_chest(&mut self, player: PlayerId) {
        self.chests.remove(&player);
    }
    pub fn forget(&mut self, player: PlayerId) {
        self.chests.remove(&player);
        self.forms.remove(&player);
    }
}

/// Shows the player's own shops, or with `true` everyone's.
pub struct ShowAlerts(pub bool);
impl CommandHandler for ShowAlerts {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let Some(player) = sender.as_player() else {
            return Err(CommandError::CommandFailed(TextComponent::text(
                "Only a player can open the list of alerts",
            )));
        };
        let all = self.0;
        if all && !sender.has_permission(ALL_PERMISSION.to_owned()).await {
            return Err(CommandError::CommandFailed(TextComponent::text(
                "Only operators can see the alerts of everyone's chests",
            )));
        }
        place_old_alerts(&server).await;
        let newest = state().log.alerts.last_key_value().map_or(0, |(id, _)| *id);
        let place = Shops { page: 0, newest, all };
        if player.as_bedrock().is_some() {
            open_shops_form(&player, place).await;
        } else {
            open_shops(&player, place).await;
        }
        Ok(1)
    }
}

async fn new_chest(title: &str) -> (Gui, Arc<Inventory>) {
    let gui = Gui::new(Screen::Generic9x6, TextComponent::text(title));
    gui.set_allow_grab_items(false).await;
    gui.set_allow_put_items(false).await;
    let inventory = Arc::new(gui.get_inventory().await);
    (gui, inventory)
}

async fn open_shops(player: &Player, place: Shops) {
    let (gui, inventory) = new_chest("Sentry").await;
    let (place, shops) = fill_shops(player, &inventory, place).await;
    player.open_gui(gui).await;
    state().menus.chests.insert(id_of(player), Chest::Shops(inventory, place, shops));
}

async fn open_list(player: &Player, place: Place) {
    let (gui, inventory) = new_chest(place.shop.title()).await;
    let (place, heads) = fill(&inventory, place).await;
    player.open_gui(gui).await;
    state().menus.chests.insert(id_of(player), Chest::List(inventory, place, heads));
}

/// Handles a click in a list or in the items of a head. The caller cancels the click, which
/// shows the player the chest again with whatever is in it now.
pub async fn click(player: Player, slot: i16) {
    let id = id_of(&player);
    let Some(chest) = state().menus.chests.get(&id).cloned() else { return };
    let Ok(slot) = usize::try_from(slot) else { return };
    let chest = match chest {
        Chest::Shops(inventory, mut place, shops) => {
            match slot {
                BACK if place.page > 0 => place.page -= 1,
                FORWARD => place.page += 1,
                _ => {
                    if let Some(shop) = shops.into_iter().nth(slot) {
                        later(player, Action::List(Place { page: 0, shop, shops: place }));
                    }
                    return;
                }
            }
            let (place, shops) = fill_shops(&player, &inventory, place).await;
            Chest::Shops(inventory, place, shops)
        }
        Chest::List(inventory, mut place, heads) => {
            match slot {
                BACK if place.page > 0 => place.page -= 1,
                BACK => return later(player, Action::Shops(place.shops)),
                FORWARD => place.page += 1,
                _ => {
                    if let Some(alert) = heads.get(slot) {
                        later(player, Action::Items(*alert, place));
                    }
                    return;
                }
            }
            let (place, heads) = fill(&inventory, place).await;
            Chest::List(inventory, place, heads)
        }
        Chest::Items(inventory, place, alert, items) => {
            if let Some(item) = items.get(slot) {
                if mark(&player, alert, &place, item) {
                    fill_items(&player, &inventory, alert, &place).await;
                }
            } else if slot == BACK {
                later(player, Action::List(place));
            }
            return;
        }
    };
    if let Some(menu) = state().menus.chests.get_mut(&id) {
        *menu = chest;
    }
}

/// Opens another screen. That can't happen while the server is still handling the click.
fn later(player: Player, action: Action) {
    scheduler::schedule_delayed_task(1, move |_| async move {
        match action {
            Action::Shops(place) => open_shops(&player, place).await,
            Action::List(place) => open_list(&player, place).await,
            Action::Items(alert, place) => open_items(&player, alert, place).await,
            Action::Mark(..) | Action::Close => {}
        }
    });
}

async fn fill_shops(player: &Player, inventory: &Inventory, place: Shops) -> (Shops, Vec<ShopKey>) {
    let owner = (!place.all).then(|| player.get_name());
    let found = state().log.shops(place.newest, place.page, HEADS, owner.as_deref());
    let now = alert::now();
    let mut items = Vec::new();
    for shop in &found.shops {
        items.push(shop_item(shop, now, place.all).await);
    }
    let summary = format!("Page {} of {} ({} chests)", found.page + 1, found.pages, found.count);
    let back = (found.page > 0).then_some("Back");
    fill_page(inventory, items, back, found.page + 1 < found.pages, &summary).await;
    (Shops { page: found.page, ..place }, found.shops.into_iter().map(|shop| shop.key).collect())
}

/// The chest itself, named after what its sign says.
async fn shop_item(shop: &ShopEntry, now: u64, all: bool) -> ItemStack {
    let block = if shop.block.is_empty() { "minecraft:oak_sign" } else { &shop.block };
    let item = ItemStack::new(block, 1);
    let color = if shop.stands_out() { NamedColor::Red } else { NamedColor::White };
    item.set_custom_name(Some(line(shop.name(), color))).await;
    let mut lore = lore(shop.describe(now, all));
    lore.extend(action("Click to view"));
    item.set_lore(lore).await;
    item
}

async fn fill(inventory: &Inventory, place: Place) -> (Place, Vec<u64>) {
    let (heads, page, pages, count) = {
        let state = state();
        let found = state.log.page(place.shops.newest, place.page, HEADS, &place.shop);
        let skin = |group: &Group| state.skins.get(&group.uuid).cloned();
        let heads: Vec<_> = found.groups.into_iter().map(|g| (skin(&g), g)).collect();
        (heads, found.page, found.pages, found.count)
    };
    let now = alert::now();
    let mut items = Vec::new();
    for (skin, group) in &heads {
        items.push(head(group, skin.as_ref(), now, false).await);
    }
    let summary = format!("Page {} of {pages} ({count} alerts)", page + 1);
    let back = if page > 0 { "Back" } else { "Back to the chests" };
    fill_page(inventory, items, Some(back), page + 1 < pages, &summary).await;
    (Place { page, ..place }, heads.iter().map(|(_, group)| group.id).collect())
}

/// Puts a page of items in the chest, with the buttons in the last row.
async fn fill_page(
    inventory: &Inventory,
    items: Vec<ItemStack>,
    back: Option<&str>,
    forward: bool,
    summary: &str,
) {
    let mut slots: Vec<Option<ItemStack>> = items.into_iter().map(Some).collect();
    slots.resize_with(HEADS + 9, || None);
    if let Some(name) = back {
        slots[BACK] = Some(button("minecraft:arrow", name).await);
    }
    if forward {
        slots[FORWARD] = Some(button("minecraft:arrow", "Forward").await);
    }
    slots[PAGE] = Some(button("minecraft:paper", summary).await);
    for (slot, item) in (0..).zip(slots) {
        inventory.set_item(slot, item).await;
    }
}

fn lore(lines: Vec<(Tone, String)>) -> Vec<TextComponent> {
    lines.into_iter().map(|(tone, text)| styled(tone, &text)).collect()
}

fn styled(tone: Tone, text: &str) -> TextComponent {
    match (tone, text.split_once(": ")) {
        (Tone::Field, Some((name, value))) => {
            let whole = line(&format!("{name}: "), NamedColor::Gray);
            whole.add_child(line(value, NamedColor::White))
        }
        (Tone::Plain | Tone::Field, _) => line(text, NamedColor::Gray),
        (Tone::Alarm | Tone::Gone, _) => line(text, NamedColor::Red),
        (Tone::Added, _) => line(text, NamedColor::Green),
    }
}

/// What a click does, set apart from the lines above it.
fn action(text: &str) -> [TextComponent; 2] {
    [line("", NamedColor::Gray), line(text, NamedColor::Yellow)]
}

pub fn line(text: &str, color: NamedColor) -> TextComponent {
    TextComponent::text(text).color_named(color).italic(false)
}

async fn button(item: &str, name: &str) -> ItemStack {
    let button = ItemStack::new(item, 1);
    button.set_custom_name(Some(line(name, NamedColor::White))).await;
    button
}

/// The head of the player, named after them, with what they did as its description.
async fn head(group: &Group, skin: Option<&Skin>, now: u64, full: bool) -> ItemStack {
    let head = head_nbt(group, skin)
        .to_stack()
        .unwrap_or_else(|| ItemStack::new("minecraft:player_head", 1));
    let color = if group.stands_out() { NamedColor::Red } else { NamedColor::White };
    head.set_custom_name(Some(line(&group.player, color))).await;
    let mut lore = lore(group.describe(now, full));
    if !full && !group.stacks.is_empty() {
        lore.extend(action("Click to view items"));
    }
    head.set_lore(lore).await;
    head
}

fn head_nbt(group: &Group, skin: Option<&Skin>) -> Tag {
    let properties = skin.map(|(value, signature)| {
        Tag::List(vec![Tag::compound([
            ("name", Some(Tag::text("textures"))),
            ("value", Some(Tag::text(value))),
            ("signature", signature.as_deref().map(Tag::text)),
        ])])
    });
    let uuid = u128::from_str_radix(&group.uuid.replace('-', ""), 16).ok();
    let uuid = uuid.map(|id| Tag::Ints([96, 64, 32, 0].map(|n| (id >> n) as u32 as i32).to_vec()));
    // The game never draws the enchantment glint on player heads, so a head that stands out also
    // gets a durability bar, which it does draw.
    let marked = |tag| group.stands_out().then_some(tag);
    let components = Tag::compound([
        ("minecraft:profile", Some(Tag::compound([("id", uuid), ("properties", properties)]))),
        ("minecraft:enchantment_glint_override", marked(Tag::Byte(1))),
        ("minecraft:max_stack_size", marked(Tag::Int(1))),
        ("minecraft:max_damage", marked(Tag::Int(100))),
        ("minecraft:damage", marked(Tag::Int(50))),
    ]);
    Tag::compound([
        ("id", Some(Tag::text("minecraft:player_head"))),
        ("components", Some(components)),
    ])
}

/// Opens a screen with the exact items of a head, if it has any.
async fn open_items(player: &Player, alert: u64, place: Place) {
    let title = {
        let group = state().log.group(alert, place.shops.newest, &place.shop);
        let Some(group) = group.filter(|group| !group.stacks.is_empty()) else { return };
        items_title(&group)
    };
    let (gui, inventory) = new_chest(&title).await;
    let items = fill_items(player, &inventory, alert, &place).await;
    player.open_gui(gui).await;
    state().menus.chests.insert(id_of(player), Chest::Items(inventory, place, alert, items));
}

/// Returns the items in the order they are shown.
async fn fill_items(player: &Player, inventory: &Inventory, alert: u64, place: &Place) -> Vec<Tag> {
    let (group, skin) = {
        let state = state();
        let group = state.log.group(alert, place.shops.newest, &place.shop);
        let Some(group) = group else { return Vec::new() };
        let skin = state.skins.get(&group.uuid).cloned();
        (group, skin)
    };
    let stacks = &group.stacks;
    for (slot, stack) in (0..HEADS as u32).zip(stacks) {
        let item = shown(stack).await;
        if let Some(hint) = mark_hint(player, &group, stack, place) {
            for line in action(hint) {
                item.add_lore(line).await;
            }
        }
        inventory.set_item(slot, Some(item)).await;
    }
    inventory.set_item(BACK as u32, Some(button("minecraft:arrow", "Back").await)).await;
    let about = head(&group, skin.as_ref(), alert::now(), true).await;
    inventory.set_item(PAGE as u32, Some(about)).await;
    if stacks.len() > HEADS {
        let more = format!("{} more kinds of items", stacks.len() - HEADS);
        inventory.set_item(FORWARD as u32, Some(button("minecraft:paper", &more).await)).await;
    }
    stacks.iter().take(HEADS).map(|stack| stack.item.clone()).collect()
}

/// What clicking the item does, if this player can mark it as stolen.
fn mark_hint(player: &Player, group: &Group, stack: &Stack, place: &Place) -> Option<&'static str> {
    // Not from a watched chest, but an earlier mark can still come off.
    let can = group.sign == Some(Sign::Shop) || stack.stolen;
    let theirs = !place.shops.all && !player.get_name().eq_ignore_ascii_case(&group.player);
    let hint = if stack.stolen { "Click to remove the stolen mark" } else { "Click to mark as stolen" };
    (can && theirs && group.exact && stack.left() > 0).then_some(hint)
}

/// Marks an item in the player's own shop as stolen or takes the mark off again.
fn mark(player: &Player, alert: u64, place: &Place, item: &Tag) -> bool {
    // Only the owner decides that, not an operator looking at every shop.
    if place.shops.all {
        return false;
    }
    let result = {
        let mut state = state();
        let ids = state.log.same(alert, place.shops.newest, &place.shop);
        let State { log, marked, .. } = &mut *state;
        let mut alerts: Vec<_> =
            log.alerts.iter_mut().filter(|(id, _)| ids.contains(id)).map(|(_, a)| a).collect();
        let result = stolen::toggle(&mut alerts, item);
        if result.is_ok() {
            for id in ids {
                if log.alerts.get(&id).is_some_and(|a| a.stacks.iter().any(|s| s.item == *item)) {
                    marked.insert(id);
                    if let Err(e) = log.store(id) {
                        tracing::error!("An alert could not be saved: {e}");
                    }
                }
            }
        }
        result
    };
    let (text, color) = match result {
        Ok(true) => ("Marked as stolen. It stops working as soon as they have it on them.", NamedColor::Green),
        Ok(false) => ("No longer marked as stolen. It works again.", NamedColor::Green),
        Err(why) => (why, NamedColor::Red),
    };
    player.send_system_message(line(text, color), false);
    stolen::search();
    result.is_ok()
}

fn items_title(group: &Group) -> String {
    let what = if group.sort == Sort::Broke { "broke" } else { "took" };
    format!("What {} {what}", group.player)
}

/// The item itself, with what happened to it under its own description.
async fn shown(stack: &Stack) -> ItemStack {
    let item = match stack.item.to_stack() {
        Some(item) => item,
        None => ItemStack::new("minecraft:barrier", 1),
    };
    let max = u64::from(item.get_max_count().await.max(1));
    let count = stack.taken.max(stack.put).clamp(1, max);
    item.set_count(u8::try_from(count).unwrap_or(1)).await;
    item.add_lore(line("", NamedColor::Gray)).await;
    for text in status(stack, &item).await {
        item.add_lore(styled(Tone::Field, &text)).await;
    }
    item
}

async fn status(stack: &Stack, item: &ItemStack) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, amount) in [("Taken", stack.taken), ("Returned", stack.put.min(stack.taken)), ("Added", stack.put.saturating_sub(stack.taken))] {
        if amount > 0 {
            lines.push(format!("{name}: {amount}"));
        }
    }
    let max = item.get_max_damage().await;
    if max > 0 {
        lines.push(format!("Durability: {} of {max}", max - item.get_damage().await));
    }
    lines.extend(stolen::status(stack));
    lines
}

/// Bedrock clients report no clicks in a plugin's chest, so they get the same lists as forms.
async fn open_shops_form(player: &Player, place: Shops) {
    let owner = (!place.all).then(|| player.get_name());
    let found = state().log.shops(place.newest, place.page, FORM_SHOPS, owner.as_deref());
    let text = format!("Page {} of {} ({} chests)", found.page + 1, found.pages, found.count);
    show_form(player, "Sentry", &text, shop_buttons(place, found.page, found.pages, &found.shops)).await;
}

/// The shops on a page of a form and the buttons under them.
fn shop_buttons(place: Shops, page: usize, pages: usize, shops: &[ShopEntry]) -> Vec<(String, Action)> {
    let place = Shops { page, ..place };
    let open = |shop: &ShopEntry| {
        let color = if shop.stands_out() { "§4" } else { "" };
        let name = format!("{color}{}§r\n{}", shop.name(), shop.place());
        (name, Action::List(Place { page: 0, shop: shop.key.clone(), shops: place }))
    };
    let mut buttons: Vec<_> = shops.iter().map(open).collect();
    if page > 0 {
        buttons.push(("Back".to_owned(), Action::Shops(Shops { page: page - 1, ..place })));
    }
    if page + 1 < pages {
        buttons.push(("Forward".to_owned(), Action::Shops(Shops { page: page + 1, ..place })));
    }
    buttons.push(("Close".to_owned(), Action::Close));
    buttons
}

async fn show_form(player: &Player, title: &str, text: &str, buttons: Vec<(String, Action)>) {
    let Some(bedrock) = player.as_bedrock() else { return };
    let mut form = SimpleFormBuilder::new(TextComponent::text(title), TextComponent::text(text));
    let mut actions = Vec::new();
    for (name, action) in buttons {
        form = form.button(TextComponent::text(&name), None);
        actions.push(action);
    }
    let id = bedrock.open_form(form.build()).await;
    state().menus.forms.insert(id_of(player), (id, actions));
}

async fn open_form(player: &Player, place: Place) {
    let (text, buttons) = {
        let state = state();
        let found = state.log.page(place.shops.newest, place.page, FORM_ALERTS, &place.shop);
        let now = alert::now();
        let mut text = format!("Page {} of {} ({} alerts)\n", found.page + 1, found.pages, found.count);
        for group in &found.groups {
            text += &form_text(group, now);
        }
        (text, form_buttons(&place, found.page, found.pages, &found.groups))
    };
    show_form(player, place.shop.title(), &text, buttons).await;
}

/// The exact items of a head, for Bedrock.
async fn open_items_form(player: &Player, alert: u64, place: Place) {
    let group = state().log.group(alert, place.shops.newest, &place.shop);
    let Some(group) = group else { return };
    let mut text = String::new();
    let mut buttons = vec![("Back".to_owned(), Action::List(place.clone()))];
    for stack in &group.stacks {
        let Some(item) = stack.item.to_stack() else { continue };
        let key = Key::of(&item).await;
        text += &format!("\n§6{}§r\n", alert::title(&key.label));
        if let Some(name) = item.get_custom_name().await {
            text += &format!("§fName: {}§r\n", name.get_text());
        }
        for line in status(stack, &item).await {
            text += &format!("§7{line}§r\n");
        }
        if mark_hint(player, &group, stack, &place).is_some() {
            let what = if stack.stolen { "Remove the stolen mark" } else { "Mark as stolen" };
            let name = format!("{what}: {}", alert::title(&key.label));
            buttons.push((name, Action::Mark(alert, stack.item.clone(), place.clone())));
        }
    }
    show_form(player, &items_title(&group), &text, buttons).await;
}

fn form_text(group: &Group, now: u64) -> String {
    let color = if group.stands_out() { "§c" } else { "§f" };
    let mut text = format!("\n{color}§l{}§r\n", group.player);
    // A form shows several of them below each other, so blank lines are only between them.
    for (tone, line) in group.describe(now, false).into_iter().filter(|(_, line)| !line.is_empty()) {
        let color = match tone {
            Tone::Plain | Tone::Field => "§7",
            Tone::Alarm | Tone::Gone => "§c",
            Tone::Added => "§a",
        };
        text += &format!("{color}{line}§r\n");
    }
    text
}

/// The buttons under a page of alerts and what they do.
fn form_buttons(place: &Place, page: usize, pages: usize, groups: &[Group]) -> Vec<(String, Action)> {
    let to = |page| Place { page, ..place.clone() };
    let mut buttons = vec![if page > 0 {
        ("Back".to_owned(), Action::List(to(page - 1)))
    } else {
        ("Back to the chests".to_owned(), Action::Shops(place.shops))
    }];
    if page + 1 < pages {
        buttons.push(("Forward".to_owned(), Action::List(to(page + 1))));
    }
    buttons.push(("Close".to_owned(), Action::Close));
    for group in groups.iter().filter(|group| !group.stacks.is_empty()) {
        buttons.push((items_title(group), Action::Items(group.id, to(page))));
    }
    buttons
}

pub async fn form_response(player: &Player, form: u32, response: Option<String>) {
    let id = id_of(player);
    let mut actions = {
        let mut state = state();
        // Other plugins' forms arrive here too.
        if state.menus.forms.get(&id).is_none_or(|(open, _)| *open != form) {
            return;
        }
        let Some((_, actions)) = state.menus.forms.remove(&id) else { return };
        actions
    };
    let FormResponse::Simple(button) = FormResponse::parse(response) else { return };
    if button as usize >= actions.len() {
        return;
    }
    match actions.swap_remove(button as usize) {
        Action::Shops(place) => open_shops_form(player, place).await,
        Action::List(place) => open_form(player, place).await,
        Action::Items(alert, place) => open_items_form(player, alert, place).await,
        Action::Mark(alert, item, place) => {
            mark(player, alert, &place, &item);
            open_items_form(player, alert, place).await;
        }
        Action::Close => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alert::{Alert, Log};

    #[test]
    fn form_buttons_lead_to_their_page() {
        let shops = Shops { page: 2, newest: 9, all: false };
        let place = Place { page: 0, shop: ShopKey::of(&Alert::default()), shops };
        let to = |page| Place { page, ..place.clone() };
        let actions = |page, pages, groups: &[Group]| {
            form_buttons(&place, page, pages, groups).into_iter().map(|b| b.1).collect::<Vec<_>>()
        };
        let took = Alert { id: 7, taken: [("dirt".into(), 1)].into(), ..Default::default() };
        let looked = Alert { id: 8, ..Default::default() };
        assert_eq!(actions(0, 1, &[]), [Action::Shops(shops), Action::Close]);
        let groups = [&looked, &took].map(|alert| Group::new(&[alert]).unwrap());
        assert_eq!(
            actions(1, 3, &groups),
            [Action::List(to(0)), Action::List(to(2)), Action::Close, Action::Items(7, to(1))]
        );
        let mut log = Log::default();
        log.alerts.insert(7, took);
        let entries = log.shops(9, 0, 5, None).shops;
        let buttons: Vec<_> = shop_buttons(shops, 1, 2, &entries).into_iter().map(|b| b.1).collect();
        let (here, back) = (Shops { page: 1, ..shops }, Shops { page: 0, ..shops });
        let list = Action::List(Place { shops: here, ..place });
        assert_eq!(buttons, [list, Action::Shops(back), Action::Close]);
    }
}
