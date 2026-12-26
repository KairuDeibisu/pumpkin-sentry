//! Items as they were taken, with their enchantments, damage and everything else.

use std::collections::BTreeMap;

use pumpkin_plugin_api::{
    ItemStack,
    common::{NbtEntry, NbtTag, NbtTree},
};
use serde::{Deserialize, Serialize};

/// Larger items, such as shulker boxes full of long books, are stored without their contents.
const MAX_STORED: usize = 32_000;

/// NBT that keeps its number types in JSON. Compounds are sorted, so equal items look equal.
#[derive(Clone, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum Tag {
    #[serde(rename = "b")]
    Byte(i8),
    #[serde(rename = "s")]
    Short(i16),
    #[serde(rename = "i")]
    Int(i32),
    #[serde(rename = "l")]
    Long(i64),
    #[serde(rename = "f")]
    Float(f32),
    #[serde(rename = "d")]
    Double(f64),
    #[serde(rename = "B")]
    Bytes(Vec<i8>),
    #[serde(rename = "t")]
    Text(String),
    #[serde(rename = "a")]
    List(Vec<Tag>),
    #[serde(rename = "c")]
    Compound(BTreeMap<String, Tag>),
    #[serde(rename = "I")]
    Ints(Vec<i32>),
    #[serde(rename = "L")]
    Longs(Vec<i64>),
}

impl Tag {
    pub fn text(text: &str) -> Self {
        Self::Text(text.to_owned())
    }

    pub fn compound<const N: usize>(entries: [(&str, Option<Self>); N]) -> Self {
        let entries = entries.into_iter().filter_map(|(key, tag)| Some((key.to_owned(), tag?)));
        Self::Compound(entries.collect())
    }

    pub fn get(&self, key: &str) -> Option<&Self> {
        if let Self::Compound(entries) = self { entries.get(key) } else { None }
    }

    fn from_tree(tree: &NbtTree, index: u32) -> Option<Self> {
        Some(match tree.tags.get(index as usize)? {
            NbtTag::Byte(v) => Self::Byte(*v),
            NbtTag::Short(v) => Self::Short(*v),
            NbtTag::Int(v) => Self::Int(*v),
            NbtTag::Long(v) => Self::Long(*v),
            NbtTag::Float(v) => Self::Float(*v),
            NbtTag::Double(v) => Self::Double(*v),
            NbtTag::ByteArray(v) => Self::Bytes(v.clone()),
            NbtTag::StringTag(v) => Self::Text(v.clone()),
            NbtTag::ListTag(v) => {
                Self::List(v.iter().map(|i| Self::from_tree(tree, *i)).collect::<Option<_>>()?)
            }
            NbtTag::Compound(v) => Self::Compound(
                v.iter()
                    .map(|e| Some((e.key.clone(), Self::from_tree(tree, e.value)?)))
                    .collect::<Option<_>>()?,
            ),
            NbtTag::IntArray(v) => Self::Ints(v.clone()),
            NbtTag::LongArray(v) => Self::Longs(v.clone()),
        })
    }

    fn add_to(&self, tags: &mut Vec<NbtTag>) -> u32 {
        let tag = match self {
            Self::Byte(v) => NbtTag::Byte(*v),
            Self::Short(v) => NbtTag::Short(*v),
            Self::Int(v) => NbtTag::Int(*v),
            Self::Long(v) => NbtTag::Long(*v),
            Self::Float(v) => NbtTag::Float(*v),
            Self::Double(v) => NbtTag::Double(*v),
            Self::Bytes(v) => NbtTag::ByteArray(v.clone()),
            Self::Text(v) => NbtTag::StringTag(v.clone()),
            Self::List(v) => NbtTag::ListTag(v.iter().map(|tag| tag.add_to(tags)).collect()),
            Self::Compound(v) => NbtTag::Compound(
                v.iter()
                    .map(|(key, tag)| NbtEntry { key: key.clone(), value: tag.add_to(tags) })
                    .collect(),
            ),
            Self::Ints(v) => NbtTag::IntArray(v.clone()),
            Self::Longs(v) => NbtTag::LongArray(v.clone()),
        };
        tags.push(tag);
        u32::try_from(tags.len() - 1).expect("an item has fewer tags than that")
    }

    /// The item this describes.
    pub fn to_stack(&self) -> Option<ItemStack> {
        let mut tags = Vec::new();
        let root = self.add_to(&mut tags);
        ItemStack::from_nbt(&NbtTree { root, tags })
    }
}

/// The item with its count and all its components.
pub async fn tag_of(stack: &ItemStack) -> Tag {
    let tree = stack.to_nbt().await.ok().flatten();
    match tree.and_then(|tree| Tag::from_tree(&tree, tree.root)) {
        Some(tag) => tag,
        None => plain(&stack.get_registry_key().await),
    }
}

/// A kind of item: its id and all its components, without how many there are.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    pub label: String,
    /// The item's `Tag` as JSON.
    pub item: String,
}

impl Key {
    pub async fn of(stack: &ItemStack) -> Self {
        let id = stack.get_registry_key().await;
        let mut item = tag_of(stack).await;
        if let Tag::Compound(entries) = &mut item {
            entries.remove("count");
        }
        Self::new(&id, &item)
    }

    fn new(id: &str, item: &Tag) -> Self {
        let id = id.strip_prefix("minecraft:").unwrap_or(id);
        let details = details(item);
        let label =
            if details.is_empty() { id.to_owned() } else { format!("{id} ({})", details.join(", ")) };
        Self { label, item: serde_json::to_string(item).unwrap_or_default() }
    }

    /// What to store in an alert.
    pub fn stored(&self) -> Tag {
        serde_json::from_str(&self.item)
            .ok()
            .filter(|_| self.item.len() <= MAX_STORED)
            .unwrap_or_else(|| plain(&self.label))
    }
}

/// An item with nothing special about it. Takes a label too.
pub fn plain(label: &str) -> Tag {
    let id = label.split(" (").next().unwrap_or(label);
    let id = if id.contains(':') { id.to_owned() } else { format!("minecraft:{id}") };
    Tag::compound([("id", Some(Tag::Text(id)))])
}

/// What sets the item apart from a plain one, in words.
fn details(item: &Tag) -> Vec<String> {
    let mut details = Vec::new();
    let Some(components) = item.get("components") else { return details };
    for key in ["minecraft:enchantments", "minecraft:stored_enchantments"] {
        if let Some(Tag::Compound(enchantments)) = components.get(key) {
            for (id, level) in enchantments {
                let name = crate::alert::title(id);
                details.push(if let Tag::Int(level) = level { format!("{name} {level}") } else { name });
            }
        }
    }
    if let Some(Tag::Int(1..)) = components.get("minecraft:damage") {
        details.push("used".to_owned());
    }
    if components.get("minecraft:custom_name").is_some() {
        details.push("renamed".to_owned());
    }
    details
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sword(level: i32) -> Tag {
        let enchantments = Tag::compound([("minecraft:sharpness", Some(Tag::Int(level)))]);
        let components = Tag::compound([
            ("minecraft:enchantments", Some(enchantments)),
            ("minecraft:damage", Some(Tag::Int(3))),
        ]);
        Tag::compound([("id", Some(Tag::text("minecraft:diamond_sword"))), ("components", Some(components))])
    }

    #[test]
    fn enchantments_make_a_different_item() {
        let (good, bad) = (Key::new("diamond_sword", &sword(5)), Key::new("diamond_sword", &sword(1)));
        assert_ne!(good, bad);
        assert_eq!(good.label, "diamond_sword (Sharpness 5, used)");
        assert_eq!(crate::alert::title(&good.label), "Diamond Sword (Sharpness 5, used)");
        assert_eq!(good.stored(), sword(5));
    }

    #[test]
    fn tags_survive_json_and_the_plugin_api() {
        let all = Tag::List(vec![
            Tag::Byte(-1), Tag::Short(2), Tag::Int(3), Tag::Long(i64::MIN), Tag::Float(0.1),
            Tag::Double(0.1), Tag::Bytes(vec![1]), Tag::text("x"), sword(5), Tag::Ints(vec![4]),
            Tag::Longs(vec![5]),
        ]);
        let json = serde_json::to_string(&all).unwrap();
        assert_eq!(serde_json::from_str::<Tag>(&json).unwrap(), all);
        let mut tags = Vec::new();
        let root = all.add_to(&mut tags);
        assert_eq!(Tag::from_tree(&NbtTree { root, tags }, root).unwrap(), all);
    }

    #[test]
    fn huge_items_are_stored_plain() {
        let key = Key { label: "shulker_box (renamed)".into(), item: "x".repeat(MAX_STORED + 1) };
        assert_eq!(key.stored(), plain("minecraft:shulker_box"));
    }
}
