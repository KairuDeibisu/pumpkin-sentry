//! Finds `[shop]` and `[watch]` signs and the chests they are on.

use pumpkin_plugin_api::{
    ItemStack, World,
    common::BlockPos,
    host::block_entity::{BlockEntityType, SignText},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the first line of a sign says the chest is. Both are recorded in the same way, but only
/// items from a shop can be marked as stolen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sign {
    /// `[shop]`
    #[default]
    Shop,
    /// `[watch]`, a player's own chest that isn't a shop.
    Watch,
}

impl Sign {
    /// What to call the sign.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Shop => "shop sign",
            Self::Watch => "watch sign",
        }
    }

    /// What to call the chest when its sign says nothing about it.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Shop => "Shop",
            Self::Watch => "Watched chest",
        }
    }

    /// What was stolen from.
    pub const fn place(self) -> &'static str {
        match self {
            Self::Shop => "shop",
            Self::Watch => "chest",
        }
    }

    #[expect(clippy::trivially_copy_pass_by_ref, reason = "serde calls it")]
    pub fn is_shop(&self) -> bool {
        *self == Self::Shop
    }
}

/// The horizontal directions in clockwise order.
const SIDES: [(&str, i32, i32); 4] =
    [("north", 0, -1), ("east", 1, 0), ("south", 0, 1), ("west", -1, 0)];

pub fn sign_of(lines: &[String]) -> Option<Sign> {
    let line = lines.first()?.trim_start().to_lowercase();
    [("[shop]", Sign::Shop), ("[watch]", Sign::Watch)]
        .into_iter()
        .find_map(|(tag, sign)| line.starts_with(tag).then_some(sign))
}

/// Who a sign belongs to, which is its last line.
pub fn owner_line(lines: &[String]) -> Option<String> {
    let owner = lines.get(3)?.trim();
    (sign_of(lines).is_some() && !owner.is_empty()).then(|| owner.to_owned())
}

/// The front and back of the sign at `pos`, with plain text lines.
pub fn sign_text(world: &World, pos: BlockPos) -> Option<[SignText; 2]> {
    let mut sides = match world.get_block_entity(pos)? {
        BlockEntityType::SignBlockEntity(s) => [s.get_front_text(), s.get_back_text()],
        BlockEntityType::HangingSignBlockEntity(s) => [s.get_front_text(), s.get_back_text()],
        _ => return None,
    };
    for line in sides.iter_mut().flat_map(|side| &mut side.messages) {
        *line = plain(line);
    }
    Some(sides)
}

/// The server hands out sign lines as JSON text components, but takes them as plain text.
fn plain(line: &str) -> String {
    fn flatten(value: &Value, text: &mut String) {
        match value {
            Value::String(part) => *text += part,
            Value::Array(parts) => parts.iter().for_each(|part| flatten(part, text)),
            Value::Object(component) => {
                for key in ["text", "extra"] {
                    component.get(key).into_iter().for_each(|part| flatten(part, text));
                }
            }
            _ => {}
        }
    }
    match serde_json::from_str(line) {
        Ok(value @ (Value::String(_) | Value::Array(_) | Value::Object(_))) => {
            let mut text = String::new();
            flatten(&value, &mut text);
            text
        }
        _ => line.to_owned(),
    }
}

/// Writes the owner on the last line and shows it to everyone nearby.
pub fn write_owner(world: &World, pos: BlockPos, front: bool, owner: &str) {
    let Some(text) = sign_text(world, pos) else { return };
    let mut text = text.into_iter().nth(usize::from(!front)).expect("a sign has two sides");
    if sign_of(&text.messages).is_none() || text.messages.get(3).is_some_and(|line| line == owner) {
        return;
    }
    text.messages.resize(4, String::new());
    owner.clone_into(&mut text.messages[3]);
    match world.get_block_entity(pos) {
        Some(BlockEntityType::SignBlockEntity(s)) if front => s.set_front_text(&text),
        Some(BlockEntityType::SignBlockEntity(s)) => s.set_back_text(&text),
        Some(BlockEntityType::HangingSignBlockEntity(s)) if front => s.set_front_text(&text),
        Some(BlockEntityType::HangingSignBlockEntity(s)) => s.set_back_text(&text),
        _ => return,
    }
    // Setting the text doesn't tell clients about it, setting the block entity does.
    if let Some(nbt) = world.get_block_entity_nbt(pos) {
        _ = world.set_block_entity_nbt(pos, &nbt);
    }
}

fn side(pos: BlockPos, index: usize) -> BlockPos {
    let (_, x, z) = SIDES[index % 4];
    BlockPos { x: pos.x + x, z: pos.z + z, ..pos }
}

struct Seen {
    name: String,
    properties: Vec<(String, String)>,
}

impl Seen {
    fn at(world: &World, pos: BlockPos) -> Self {
        let state = world.get_block_state(pos);
        Self { properties: state.get_properties(), name: state.block_name }
    }
    fn property(&self, name: &str) -> &str {
        self.properties.iter().find(|(key, _)| key == name).map_or("", |(_, value)| value)
    }
}

pub fn is_sign(block: &str) -> bool {
    block.ends_with("_sign")
}

/// Whether a block can be recorded. Ender chests hold the items of whoever opens them.
pub fn is_container(block: &str) -> bool {
    (block.ends_with("chest") && !block.ends_with("ender_chest")) || block.ends_with("barrel")
}

/// The blocks of a chest or barrel, two for a double chest. Empty for any other block.
pub fn container(world: &World, pos: BlockPos) -> Vec<BlockPos> {
    let this = Seen::at(world, pos);
    if !is_container(&this.name) {
        return Vec::new();
    }
    let mut halves = vec![pos];
    let turn = match this.property("type") {
        "left" => 1,
        "right" => 3,
        _ => return halves,
    };
    let facing = this.property("facing");
    if let Some(index) = SIDES.iter().position(|(name, ..)| *name == facing) {
        let other = side(pos, index + turn);
        let seen = Seen::at(world, other);
        let opposite = if turn == 1 { "right" } else { "left" };
        if seen.name == this.name
            && seen.property("facing") == facing
            && seen.property("type") == opposite
        {
            halves.push(other);
        }
    }
    halves
}

/// The side of the sign at `pos` that makes it a shop or watch sign, and which of them it is.
pub fn marked_side(world: &World, pos: BlockPos) -> Option<(Sign, SignText)> {
    let sides = sign_text(world, pos)?;
    sides.into_iter().find_map(|side| Some((sign_of(&side.messages)?, side)))
}

/// What the sign on a chest says.
pub struct Marked {
    pub sign: Sign,
    pub owner: String,
    pub text: String,
}

/// What a sign says besides `[shop]` or `[watch]` and the owner.
pub fn description(lines: &[String]) -> String {
    let first = lines.first().and_then(|line| line.split_once(']')).map_or("", |(_, rest)| rest);
    let rest = lines.iter().skip(1).take(2).map(String::as_str);
    let words: Vec<_> = [first].into_iter().chain(rest).flat_map(str::split_whitespace).collect();
    words.join(" ")
}

/// Where the signs of a chest are: any sign right above it, a wall sign or hanging sign on its
/// side, or a hanging sign under it.
fn attached(world: &World, halves: &[BlockPos]) -> Vec<BlockPos> {
    let mut signs = Vec::new();
    for half in halves {
        let above = BlockPos { y: half.y + 1, ..*half };
        let sign = Seen::at(world, above);
        if is_sign(&sign.name) {
            // A wall sign up there may be on a container of its own.
            let behind = SIDES.iter().position(|(name, ..)| *name == sign.property("facing"));
            let elsewhere = sign.name.ends_with("_wall_sign")
                && behind.is_some_and(|facing| {
                    is_container(&Seen::at(world, side(above, facing + 2)).name)
                });
            if !elsewhere {
                signs.push(above);
            }
        }
        for index in 0..4 {
            let pos = side(*half, index);
            let sign = Seen::at(world, pos);
            let facing = SIDES.iter().position(|(name, ..)| *name == sign.property("facing"));
            if facing.is_some_and(|facing| {
                (sign.name.ends_with("_wall_sign") && facing == index)
                    || (sign.name.ends_with("_wall_hanging_sign") && facing % 2 != index % 2)
            }) {
                signs.push(pos);
            }
        }
        let below = BlockPos { y: half.y - 1, ..*half };
        let name = Seen::at(world, below).name;
        if name.ends_with("_hanging_sign") && !name.ends_with("_wall_hanging_sign") {
            signs.push(below);
        }
    }
    signs
}

/// The shop or watch sign that belongs to the chest.
pub fn marked(world: &World, halves: &[BlockPos]) -> Option<Marked> {
    attached(world, halves).into_iter().find_map(|pos| {
        let (sign, side) = marked_side(world, pos)?;
        let owner = owner_line(&side.messages).unwrap_or_else(|| "unknown".to_owned());
        Some(Marked { sign, owner, text: description(&side.messages) })
    })
}

/// The blocks around this one.
pub fn neighbours(pos: BlockPos) -> [BlockPos; 6] {
    let [north, east, south, west] = [0, 1, 2, 3].map(|index| side(pos, index));
    let (below, above) = (BlockPos { y: pos.y - 1, ..pos }, BlockPos { y: pos.y + 1, ..pos });
    [below, above, north, east, south, west]
}

/// The blocks of the chest that the sign at `pos` belongs to, if there is one.
pub fn chest_of(world: &World, pos: BlockPos) -> Vec<BlockPos> {
    let same = |other: &BlockPos| (other.x, other.y, other.z) == (pos.x, pos.y, pos.z);
    neighbours(pos)
        .into_iter()
        .map(|next| container(world, next))
        .find(|halves| attached(world, halves).iter().any(same))
        .unwrap_or_default()
}

pub fn block_at(world: &World, pos: BlockPos) -> String {
    Seen::at(world, pos).name
}

/// Whether a hopper touches the chest and could put items in while a player has it open. One under
/// it can't, and nothing gets out through a hopper.
pub fn has_hopper(world: &World, halves: &[BlockPos]) -> bool {
    halves.iter().any(|half| {
        let above = BlockPos { y: half.y + 1, ..*half };
        (0..4)
            .map(|index| side(*half, index))
            .chain([above])
            .any(|pos| Seen::at(world, pos).name.ends_with("hopper"))
    })
}

/// Everything in the chest, or `None` when a half is gone, for example because it was broken.
pub fn contents(world: &World, halves: &[BlockPos]) -> Option<Vec<ItemStack>> {
    let mut stacks = Vec::new();
    for half in halves {
        let container = match world.get_block_entity(*half)? {
            BlockEntityType::ChestBlockEntity(chest) => chest.get_container(),
            BlockEntityType::TrappedChestBlockEntity(chest) => chest.get_container(),
            BlockEntityType::BarrelBlockEntity(barrel) => barrel.get_container(),
            BlockEntityType::ContainerBlockEntity(container) => container,
            _ => return None,
        };
        stacks.extend((0..27).filter_map(|slot| container.get_stack(slot)));
    }
    Some(stacks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_lines_become_plain_text() {
        assert_eq!(plain(r#"{"text":"[shop]"}"#), "[shop]");
        assert_eq!(plain(r#"{"text":"Mr ","extra":["Ceyx",{"text":"!"}]}"#), "Mr Ceyx!");
        assert_eq!(plain(r#""Kyle""#), "Kyle");
        assert_eq!((plain("[shop]"), plain("123"), plain("")), ("[shop]".into(), "123".into(), String::new()));
    }

    #[test]
    fn containers() {
        for block in ["minecraft:chest", "trapped_chest", "waxed_copper_chest", "minecraft:barrel"] {
            assert!(is_container(block), "{block}");
        }
        assert!(!is_container("minecraft:ender_chest") && !is_container("minecraft:hopper"));
    }

    #[test]
    fn shop_signs() {
        let sign = |first: &str, last: &str| [first, "", "", last].map(str::to_owned);
        assert_eq!(owner_line(&sign("[shop]", "Kyle")).as_deref(), Some("Kyle"));
        assert_eq!(owner_line(&sign(" [Shop] Diamonds", "Mr Ceyx")).as_deref(), Some("Mr Ceyx"));
        assert_eq!(owner_line(&sign("[SHOP]", " ")), None);
        assert_eq!(owner_line(&sign("my [shop]", "Kyle")), None);
        assert_eq!(owner_line(&sign("[Watch]", "Kyle")).as_deref(), Some("Kyle"));
        assert_eq!(sign_of(&sign("[watch] keep out", "")), Some(Sign::Watch));
        assert_eq!(sign_of(&sign("[SHOP]", "")), Some(Sign::Shop));
        assert_eq!(sign_of(&sign("watch", "")), None);
    }
    #[test]
    fn what_a_sign_says() {
        let text = |lines: [&str; 4]| description(&lines.map(str::to_owned));
        assert_eq!(text(["[shop] Wood", " 5  each", "", "Kyle"]), "Wood 5 each");
        assert_eq!(text(["[watch]", "", "", "Kyle"]), "");
        assert_eq!(description(&[]), "");
    }
}
