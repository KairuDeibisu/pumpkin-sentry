//! Sentry records who opens the chests and barrels with `[shop]` or `[watch]` signs and what
//! they take, and who breaks them or their sign or changes the sign.
//!
//! It never stops players, only hoppers from taking items out. A sign whose first line starts with one of those gets the name of the
//! player who wrote it on its last line, and that name is the owner of the chest it is on.
//! `/snitch` shows players the alerts of their own chests, newest first, and `/snitch all` shows
//! operators those of everyone. `/snitch recover` gets an admin the items marked as stolen.

mod alert;
mod group;
mod item;
mod menu;
mod shop;
mod stolen;
mod tally;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use alert::{Alert, Kind, Log, Shop};
use pumpkin_plugin_api::{
    Context, ItemStack, Player, Plugin, PluginMetadata, Server, World,
    command::{Command, CommandNode},
    common::BlockPos,
    events_wit::InteractAction,
    events::{
        BedrockFormResponseEvent, BlockBreakEvent, EventHandler, EventPriority, EventRef, InventoryClickEvent, InventoryDragEvent,
        InventoryCloseEvent, InventoryMoveItemEvent, InventoryOpenEvent, PlayerInteractEvent, PlayerLeaveEvent,
        SignChangeEvent,
    },
    permission::{Permission, PermissionDefault, PermissionLevel},
    scheduler,
    text::TextComponent,
};
use shop::Sign;
use tally::{Counts, Tally};
use tracing::{error, warn};

/// See the alerts of your own chests.
const VIEW_PERMISSION: &str = "sentry:view";
/// See the alerts of everyone's chests.
const ALL_PERMISSION: &str = "sentry:all";
/// Get every stolen item back.
const RECOVER_PERMISSION: &str = "sentry:recover";
/// How often an open chest is compared with how it was, in ticks.
const POLL_TICKS: u64 = 5;
/// How long to remember whether hoppers may empty a container. They ask many times a second.
const LOCK_TIME: Duration = Duration::from_secs(1);

pub type PlayerId = (u64, u64);

pub fn id_of(player: &Player) -> PlayerId {
    let id = player.get_id();
    (id.high, id.low)
}

struct Viewer {
    id: PlayerId,
    player: Arc<Player>,
    /// Nothing for the owner. What they take still counts, so that nobody else gets the blame.
    alert: Option<u64>,
    tally: Tally,
}

/// A shop chest that at least one player has open.
struct Watch {
    world: Arc<World>,
    halves: Vec<BlockPos>,
    hopper: bool,
    contents: Counts,
    /// The number of the look at the chest that `contents` came from.
    look: u64,
    viewers: Vec<Viewer>,
}

/// Whether hoppers are kept from emptying the containers they tried lately.
#[derive(Default)]
struct Locks {
    since: Option<Instant>,
    known: HashMap<(String, [i32; 3]), bool>,
}

/// The textures of a player's skin and their signature.
type Skin = (String, Option<String>);

#[derive(Default)]
struct State {
    log: Log,
    skins_file: String,
    skins: BTreeMap<String, Skin>,
    watches: HashMap<u64, Watch>,
    next_watch: u64,
    looks: u64,
    polling: bool,
    menus: menu::Menus,
    /// Alerts with items marked as stolen that still have to be found or given back.
    marked: BTreeSet<u64>,
    searching: bool,
    locks: Locks,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    fn next_look(&mut self) -> u64 {
        self.looks += 1;
        self.looks
    }

    fn store(&self, alert: u64) {
        if let Err(e) = self.log.store(alert) {
            error!("An alert could not be saved: {e}");
        }
    }

    fn remember_skin(&mut self, uuid: &str, skin: Skin) {
        if self.skins.get(uuid) == Some(&skin) {
            return;
        }
        self.skins.insert(uuid.to_owned(), skin);
        let saved = serde_json::to_string(&self.skins)
            .map_err(std::io::Error::other)
            .and_then(|json| std::fs::write(&self.skins_file, json));
        if let Err(e) = saved {
            error!("The skins could not be saved: {e}");
        }
    }
}

async fn count(stacks: Vec<ItemStack>) -> Counts {
    let mut counts = Counts::new();
    for stack in stacks {
        *counts.entry(item::Key::of(&stack).await).or_default() += i64::from(stack.get_count().await);
    }
    counts
}

fn holds_item(player: &Player) -> bool {
    player.get_inventory().get_cursor_item().is_some()
}

/// Everything the player could have put an item from a chest into.
fn carried(player: &Player) -> Vec<ItemStack> {
    let inventory = player.get_inventory();
    let main = inventory.as_inventory();
    (0..36)
        .filter_map(|slot| main.get_item(slot))
        .chain(inventory.get_off_hand())
        .chain(inventory.get_cursor_item())
        .collect()
}

/// Compares a watched chest with how it was and credits the difference to its viewers.
///
/// An item on someone's cursor may only be moving to another slot. Unless `now` is set, this waits
/// until nobody holds one, so tidying up the chest isn't seen as taking and putting back.
async fn look(watch: u64, now: bool) {
    let (number, stacks, carrying) = {
        let mut state = state();
        let number = state.next_look();
        let Some(watch) = state.watches.get(&watch) else { return };
        if !now && watch.viewers.iter().any(|v| holds_item(&v.player)) {
            return;
        }
        // A broken chest spilled its items. Nobody took those out of it.
        let Some(stacks) = shop::contents(&watch.world, &watch.halves) else { return };
        let carrying: Vec<_> =
            watch.viewers.iter().map(|v| (v.id, carried(&v.player))).collect();
        (number, stacks, carrying)
    };
    let contents = count(stacks).await;
    let mut inventories = HashMap::new();
    for (id, stacks) in carrying {
        inventories.insert(id, count(stacks).await);
    }

    let mut state = state();
    let State { watches, log, .. } = &mut *state;
    let Some(watch) = watches.get_mut(&watch) else { return };
    // Another look can finish first. A newer one already covers what this one saw. If someone
    // opened the chest meanwhile, that took a look too.
    if number < watch.look || watch.viewers.iter().any(|v| !inventories.contains_key(&v.id)) {
        return;
    }
    let order = watch.viewers.iter().filter_map(|v| inventories.remove(&v.id)).collect();
    let mut tallies: Vec<_> = watch.viewers.iter_mut().map(|v| &mut v.tally).collect();
    tally::split(&watch.contents, &contents, &mut tallies, order, watch.hopper);
    watch.contents = contents;
    watch.look = number;
    for viewer in &watch.viewers {
        let Some(alert) = viewer.alert.and_then(|id| log.alerts.get_mut(&id)) else { continue };
        let taken = viewer.tally.taken();
        let more = taken.iter().any(|(id, n)| *n > alert.taken.get(id).copied().unwrap_or(0));
        if more {
            alert.taken_at = Some(alert::now());
        }
        alert.taken = taken;
        alert.returned = viewer.tally.returned();
        alert.added = viewer.tally.added();
        let marked = std::mem::replace(&mut alert.stacks, viewer.tally.stacks());
        for old in marked.into_iter().filter(|old| old.stolen || old.disabled > 0 || old.destroy > 0) {
            if let Some(new) = alert.stacks.iter_mut().find(|new| new.item == old.item) {
                *new = alert::Stack { taken: new.taken, put: new.put, ..old };
            }
        }
        alert.unsure = viewer.tally.unsure();
    }
}

/// Looks at every open shop chest until none is open.
fn poll() {
    scheduler::schedule_delayed_task(POLL_TICKS, |_| async {
        let open: Vec<u64> = state().watches.keys().copied().collect();
        for watch in open {
            look(watch, false).await;
        }
        let again = {
            let mut state = state();
            state.polling = !state.watches.is_empty();
            state.polling
        };
        if again {
            poll();
        }
    });
}

/// The watched chest the player has open.
fn watch_of(player: PlayerId) -> Option<u64> {
    let state = state();
    let found = state.watches.iter().find(|(_, w)| w.viewers.iter().any(|v| v.id == player));
    found.map(|(id, _)| *id)
}

/// The player no longer has the chest open: finishes and stores their alert.
async fn finish(player: PlayerId) {
    let Some(watch) = watch_of(player) else { return };
    look(watch, true).await;
    let mut state = state();
    let Some(open) = state.watches.get_mut(&watch) else { return };
    let Some(index) = open.viewers.iter().position(|v| v.id == player) else { return };
    let viewer = open.viewers.remove(index);
    if open.viewers.is_empty() {
        state.watches.remove(&watch);
    }
    if let Some(alert) = viewer.alert {
        state.store(alert);
    }
}

/// Adds an alert about something `player` just did and returns its id.
fn record(player: &Player, world: &World, pos: BlockPos, alert: Alert) -> u64 {
    let uuid = pumpkin_plugin_api::uuid::to_string(player.get_id());
    let alert = Alert {
        player: player.get_name(),
        uuid: uuid.clone(),
        world: world.get_dimension(),
        pos: [pos.x, pos.y, pos.z],
        opened: alert::now(),
        ..alert
    };
    let skin = player.get_skin();
    let mut state = state();
    if let Some(skin) = skin {
        state.remember_skin(&uuid, (skin.value, skin.signature));
    }
    state.log.add(alert).unwrap_or_else(|e| {
        error!("An alert could not be saved: {e}");
        state.log.alerts.last_key_value().map_or(0, |(id, _)| *id)
    })
}

fn coordinates(pos: BlockPos) -> [i32; 3] {
    [pos.x, pos.y, pos.z]
}

/// Which shop these blocks are. They are the chest, or what is around a sign without one.
fn shop_of(log: &Log, world: &World, owner: &str, halves: &[BlockPos], pos: BlockPos, text: String) -> Shop {
    let around = if halves.is_empty() { &shop::neighbours(pos)[..] } else { halves };
    let blocks: Vec<_> = around.iter().copied().map(coordinates).collect();
    let known = log.known_shop(&world.get_dimension(), owner, &blocks);
    let first = halves.iter().copied().map(coordinates).min();
    let block = halves.first().map(|half| shop::block_at(world, *half)).unwrap_or_default();
    Shop { pos: known.or(first).unwrap_or_else(|| coordinates(pos)), block, text }
}

/// Finds out which shops the alerts from before 0.7.0 are about.
async fn place_old_alerts(server: &Server) {
    let old: BTreeSet<_> = {
        let state = state();
        let alerts = state.log.alerts.values().filter(|alert| alert.shop.is_none());
        alerts.map(|a| (matches!(a.kind, Kind::BrokeSign | Kind::ChangedSign), a.world.clone(), a.pos)).collect()
    };
    if old.is_empty() {
        return;
    }
    let worlds = server.get_all_worlds();
    // Chests come first, so that signs which are gone can be matched with them.
    for (is_sign, name, [x, y, z]) in old {
        let pos = BlockPos { x, y, z };
        let world = worlds.iter().find(|world| world.get_dimension() == name);
        let mut halves = Vec::new();
        if let Some(world) = world {
            _ = world.load_chunk(x >> 4, z >> 4, false).await;
            halves = if is_sign { shop::chest_of(world, pos) } else { shop::container(world, pos) };
        }
        let now = world.and_then(|world| shop::marked(world, &halves));
        let mut state = state();
        let ids: Vec<u64> = state
            .log
            .alerts
            .values()
            .filter(|a| a.shop.is_none() && a.pos == [x, y, z] && a.world == name)
            .map(|a| a.id)
            .collect();
        for id in ids {
            let Some(alert) = state.log.alerts.get(&id) else { continue };
            let text = match &now {
                Some(now) if now.owner.eq_ignore_ascii_case(&alert.owner) => now.text.clone(),
                _ => shop::description(&alert.before),
            };
            let mut shop = match world {
                Some(world) => shop_of(&state.log, world, &alert.owner, &halves, pos, text),
                None => Shop { pos: alert.pos, block: String::new(), text },
            };
            if shop.block.is_empty() {
                shop.block.clone_from(&alert.block);
            }
            if let Some(alert) = state.log.alerts.get_mut(&id) {
                alert.shop = Some(shop);
            }
            state.store(id);
        }
    }
}

fn sign_owner(world: &World, pos: BlockPos) -> Option<(Sign, String)> {
    let (sign, side) = shop::marked_side(world, pos)?;
    Some((sign, shop::owner_line(&side.messages)?))
}

fn is_owner(player: &Player, owner: &str) -> bool {
    player.get_name().eq_ignore_ascii_case(owner)
}

struct Sentry;

/// Only the owner can change a shop or watch sign, which includes dyeing and waxing it. Anyone can break it.
impl EventHandler<PlayerInteractEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerInteractEvent>) {
        let Ok(data) = event.get() else { return };
        if data.action != InteractAction::RightClickBlock || !shop::is_sign(&data.block) {
            return;
        }
        let Some(pos) = data.clicked_pos else { return };
        let Some((sign, owner)) = sign_owner(&data.player.get_world(), pos) else { return };
        if is_owner(&data.player, &owner) {
            return;
        }
        let message = TextComponent::text(&format!("Only {owner} can change this {}", sign.name()));
        data.player.send_system_message(message, true);
        _ = event.update(|e| e.cancelled = true);
    }
}

impl EventHandler<InventoryOpenEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryOpenEvent>) {
        let Ok(data) = event.get() else { return };
        let Some(pos) = data.block_pos.filter(|_| !data.cancelled) else { return };
        let world = data.target_world;
        let halves = shop::container(&world, pos);
        if halves.is_empty() {
            return;
        }
        let Some(shop::Marked { sign, owner, text }) = shop::marked(&world, &halves) else { return };
        let player = Arc::new(data.player);
        let id = id_of(&player);
        finish(id).await;

        let dimension = world.get_dimension();
        let same = |w: &Watch| {
            w.world.get_dimension() == dimension
                && w.halves.iter().any(|h| (h.x, h.y, h.z) == (pos.x, pos.y, pos.z))
        };
        let shared =
            { state().watches.iter().find(|(_, watch)| same(watch)).map(|(id, _)| *id) };
        // Whatever is missing so far was taken by the players already there.
        if let Some(watch) = shared {
            look(watch, true).await;
        }

        let number = state().next_look();
        let Some(stacks) = shop::contents(&world, &halves) else { return };
        let carrying = carried(&player);
        let contents = count(stacks).await;
        let tally = Tally::new(count(carrying).await);
        let hopper = shop::has_hopper(&world, &halves);
        let alert = if is_owner(&player, &owner) {
            None
        } else {
            let shop = shop_of(&state().log, &world, &owner, &halves, pos, text);
            let alert = Alert { sign, owner, shop: Some(shop), ..Default::default() };
            Some(record(&player, &world, pos, alert))
        };

        let mut state = state();
        let viewer = Viewer { id, player, alert, tally };
        if let Some(watch) = shared.and_then(|watch| state.watches.get_mut(&watch)) {
            watch.viewers.push(viewer);
        } else {
            state.next_watch += 1;
            let watch = Watch {
                world: Arc::new(world),
                halves,
                hopper,
                contents,
                look: number,
                viewers: vec![viewer],
            };
            let id = state.next_watch;
            state.watches.insert(id, watch);
        }
        if !std::mem::replace(&mut state.polling, true) {
            poll();
        }
    }
}

impl EventHandler<InventoryCloseEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryCloseEvent>) {
        let Ok(data) = event.get() else { return };
        let id = id_of(&data.player);
        state().menus.close_chest(id);
        finish(id).await;
    }
}

impl EventHandler<PlayerLeaveEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(data) = event.get() else { return };
        let id = id_of(&data.player);
        state().menus.forget(id);
        finish(id).await;
    }
}

impl EventHandler<SignChangeEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, SignChangeEvent>) {
        let Ok(mut data) = event.get() else { return };
        if data.cancelled {
            return;
        }
        let (pos, front) = (data.block_pos, data.is_front_text);
        let before = shop::sign_text(&data.target_world, pos)
            .and_then(|text| text.into_iter().nth(usize::from(!front)))
            .map(|text| text.messages)
            .and_then(|lines| Some((shop::sign_of(&lines)?, lines)));
        let was_owner = sign_owner(&data.target_world, pos).map(|(_, owner)| owner);
        // The click that opens the editor is already stopped. This is for editors that were open.
        if was_owner.as_deref().is_some_and(|owner| !is_owner(&data.player, owner)) {
            data.cancelled = true;
            _ = event.set(data);
            return;
        }
        let marked = shop::sign_of(&data.lines).is_some();
        let owner = was_owner.clone().unwrap_or_else(|| data.player.get_name());
        data.lines.resize(4, String::new());
        if marked {
            owner.clone_into(&mut data.lines[3]);
        }
        // Owners aren't recorded. This is for signs that never got a name.
        let changed = before.filter(|(_, before)| was_owner.is_none() && *before != data.lines);
        if let Some((sign, before)) = changed {
            let owner = "unknown".to_owned();
            let text = shop::description(if marked { &data.lines } else { &before });
            let halves = shop::chest_of(&data.target_world, pos);
            let shop = shop_of(&state().log, &data.target_world, &owner, &halves, pos, text);
            let alert = Alert {
                kind: Kind::ChangedSign,
                sign,
                owner,
                shop: Some(shop),
                before,
                after: data.lines.clone(),
                ..Default::default()
            };
            record(&data.player, &data.target_world, pos, alert);
        }
        if !marked {
            return;
        }
        let world = data.player.get_world();
        _ = event.set(data);
        // The server ignores changed lines from Bedrock players, so check once it has written them.
        scheduler::schedule_delayed_task(1, move |_| async move {
            shop::write_owner(&world, pos, front, &owner);
            state().locks.known.clear();
        });
    }
}

impl EventHandler<BlockBreakEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, BlockBreakEvent>) {
        let Ok(data) = event.get() else { return };
        let (world, pos) = (data.target_world, data.block_pos);
        let Some(player) = data.player.filter(|_| !data.cancelled) else { return };
        if shop::is_sign(&data.block) {
            if let Some((sign, side)) = shop::marked_side(&world, pos) {
                let owner = shop::owner_line(&side.messages);
                let owner = owner.unwrap_or_else(|| "unknown".to_owned());
                if is_owner(&player, &owner) {
                    return;
                }
                let text = shop::description(&side.messages);
                let halves = shop::chest_of(&world, pos);
                let shop = shop_of(&state().log, &world, &owner, &halves, pos, text);
                let alert = Alert {
                    kind: Kind::BrokeSign,
                    sign,
                    owner,
                    shop: Some(shop),
                    before: side.messages,
                    ..Default::default()
                };
                record(&player, &world, pos, alert);
            }
        } else if shop::is_container(&data.block) {
            let halves = shop::container(&world, pos);
            let Some(shop::Marked { sign, owner, text }) = shop::marked(&world, &halves) else { return };
            // Credit players who have it open with what they took before it is gone.
            let open: Vec<u64> = state().watches.keys().copied().collect();
            for watch in open {
                look(watch, true).await;
            }
            if is_owner(&player, &owner) {
                return;
            }
            // Breaking half of a double chest only spills that half.
            let inside = count(shop::contents(&world, &[pos]).unwrap_or_default()).await;
            let inside = Tally::all_taken(inside);
            let shop = shop_of(&state().log, &world, &owner, &halves, pos, text);
            let alert = Alert {
                kind: Kind::Broke,
                sign,
                block: data.block,
                owner,
                shop: Some(shop),
                taken: inside.taken(),
                stacks: inside.stacks(),
                ..Default::default()
            };
            record(&player, &world, pos, alert);
        }
    }
}

/// Hoppers can fill a shop or watched chest but not empty it.
impl EventHandler<InventoryMoveItemEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryMoveItemEvent>) {
        let Ok(data) = event.get() else { return };
        if data.cancelled {
            return;
        }
        let world = data.target_world;
        let key = (world.get_dimension(), coordinates(data.source_pos));
        let known = {
            let locks = &mut state().locks;
            if locks.since.is_none_or(|since| since.elapsed() > LOCK_TIME) {
                locks.known.clear();
                locks.since = Some(Instant::now());
            }
            locks.known.get(&key).copied()
        };
        let locked = known.unwrap_or_else(|| {
            let halves = shop::container(&world, data.source_pos);
            let locked = !halves.is_empty() && shop::marked(&world, &halves).is_some();
            state().locks.known.insert(key, locked);
            locked
        });
        if locked {
            _ = event.update(|e| e.cancelled = true);
        }
    }
}

impl EventHandler<InventoryClickEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryClickEvent>) {
        let Ok(data) = event.get() else { return };
        let id = id_of(&data.player);
        if !state().menus.has_chest(id) {
            // The click hasn't moved anything yet, so this sees what the one before it did.
            if let Some(watch) = watch_of(id) {
                look(watch, false).await;
            }
            return;
        }
        let slot = data.raw_slot;
        _ = event.update(|e| e.cancelled = true);
        menu::click(data.player, slot).await;
    }
}

/// A drag over several slots, which isn't a click.
impl EventHandler<InventoryDragEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryDragEvent>) {
        let Ok(data) = event.get() else { return };
        let id = id_of(&data.player);
        if state().menus.has_chest(id) {
            _ = event.update(|e| e.cancelled = true);
        } else if let Some(watch) = watch_of(id) {
            look(watch, false).await;
        }
    }
}

impl EventHandler<BedrockFormResponseEvent> for Sentry {
    async fn handle(&self, _server: Server, event: EventRef<'_, BedrockFormResponseEvent>) {
        let Ok(data) = event.get() else { return };
        menu::form_response(&data.player, data.form_id, data.response_data).await;
    }
}

impl Plugin for Sentry {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "sentry".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Toolbelts".into()],
            description: "Records who opens, breaks or changes [shop] and [watch] chests and barrels".into(),
            dependencies: vec![],
            permissions: vec!["fs.read.data".into(), "fs.write.data".into()],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let folder = context.get_data_folder();
        let file = format!("{folder}/alerts.jsonl");
        let (log, damaged) =
            Log::load(file.clone()).map_err(|e| format!("Could not read {file}: {e}"))?;
        if damaged > 0 {
            warn!("Skipped {damaged} damaged lines in {file}");
        }
        let skins_file = format!("{folder}/skins.json");
        // Skins are only for looks and are sent again whenever a player opens a shop.
        let skins = std::fs::read_to_string(&skins_file)
            .ok()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        let marked = log.alerts.values().filter(|a| stolen::active(a)).map(|a| a.id).collect();
        *state() = State { log, skins_file, skins, marked, ..Default::default() };
        stolen::search();

        context.register_permission(&Permission {
            node: VIEW_PERMISSION.into(),
            description: "See who used your own shop and watched chests and barrels".into(),
            default: PermissionDefault::Allow,
            children: vec![],
        })?;
        context.register_permission(&Permission {
            node: ALL_PERMISSION.into(),
            description: "See who used anyone's shop and watched chests and barrels".into(),
            default: PermissionDefault::Op(PermissionLevel::Two),
            children: vec![],
        })?;
        context.register_permission(&Permission {
            node: RECOVER_PERMISSION.into(),
            description: "Get every item back that was marked as stolen".into(),
            default: PermissionDefault::Op(PermissionLevel::Four),
            children: vec![],
        })?;
        context.register_event_handler::<InventoryOpenEvent, _>(Self, EventPriority::Lowest, true);
        context.register_event_handler::<InventoryCloseEvent, _>(Self, EventPriority::Normal, true);
        context.register_event_handler::<InventoryClickEvent, _>(Self, EventPriority::Normal, true);
        context.register_event_handler::<InventoryDragEvent, _>(Self, EventPriority::Normal, true);
        context.register_event_handler::<InventoryMoveItemEvent, _>(Self, EventPriority::Normal, true);
        context.register_event_handler::<SignChangeEvent, _>(Self, EventPriority::Lowest, true);
        context.register_event_handler::<PlayerInteractEvent, _>(Self, EventPriority::Normal, true);
        context.register_event_handler::<BlockBreakEvent, _>(Self, EventPriority::Lowest, true);
        context.register_event_handler::<PlayerLeaveEvent, _>(Self, EventPriority::Normal, true);
        context.register_event_handler::<BedrockFormResponseEvent, _>(
            Self,
            EventPriority::Normal,
            false,
        );
        let command = Command::new(&["snitch".into()], "See who used your shop and watched chests and barrels")
            .execute(menu::ShowAlerts(false))
            .then(
                CommandNode::literal("all")
                    .require_permission(ALL_PERMISSION)
                    .execute(menu::ShowAlerts(true)),
            )
            .then(
                CommandNode::literal("recover")
                    .require_permission(RECOVER_PERMISSION)
                    .execute(stolen::Recover),
            );
        context.register_command(command, VIEW_PERMISSION.to_owned()).await;
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        let state = state();
        for viewer in state.watches.values().flat_map(|watch| &watch.viewers) {
            viewer.alert.into_iter().for_each(|alert| state.store(alert));
        }
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(Sentry);
