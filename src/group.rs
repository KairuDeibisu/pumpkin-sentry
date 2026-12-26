//! Puts the alerts of one player that are of the same sort together into one head.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::{
    alert::{Alert, Kind, Log, Stack, Tone, ago, date, list_items, title},
    shop::Sign,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sort {
    Looked,
    /// Took something and put all of it back.
    Returned,
    Took,
    Broke,
    BrokeSign,
    ChangedSign,
}

impl Sort {
    pub fn of(alert: &Alert) -> Self {
        match alert.kind {
            Kind::Opened if alert.taken.is_empty() => Self::Looked,
            Kind::Opened if alert.taken == alert.returned => Self::Returned,
            Kind::Opened => Self::Took,
            Kind::Broke => Self::Broke,
            Kind::BrokeSign => Self::BrokeSign,
            Kind::ChangedSign => Self::ChangedSign,
        }
    }

    /// Whether something was taken and kept, broken or changed.
    pub fn stands_out(self) -> bool {
        !matches!(self, Self::Looked | Self::Returned)
    }
}

/// Everything of one sort that one player did, added up.
#[derive(Clone, Debug)]
pub struct Group {
    /// The id of the newest alert in it.
    pub id: u64,
    pub sort: Sort,
    /// Nothing if some were shops and others watched chests.
    pub sign: Option<Sign>,
    pub player: String,
    pub uuid: String,
    pub stacks: Vec<Stack>,
    /// Whether the exact items are known, which old alerts don't have.
    pub exact: bool,
    times: usize,
    block: String,
    taken: BTreeMap<String, u64>,
    returned: BTreeMap<String, u64>,
    added: BTreeMap<String, u64>,
    unsure: BTreeMap<String, u64>,
    /// The lines of the signs before and after each change.
    signs: Vec<[Vec<String>; 2]>,
    first: u64,
    last: u64,
    taken_at: Option<u64>,
}

impl Group {
    /// `alerts` are of one player and one sort, newest first.
    pub fn new(alerts: &[&Alert]) -> Option<Self> {
        let newest = alerts.first()?;
        let mut group = Self {
            id: newest.id,
            sort: Sort::of(newest),
            sign: Some(newest.sign).filter(|sign| alerts.iter().all(|a| a.sign == *sign)),
            player: newest.player.clone(),
            uuid: newest.uuid.clone(),
            stacks: Vec::new(),
            exact: alerts.iter().any(|alert| !alert.stacks.is_empty()),
            times: alerts.len(),
            block: newest.block.clone(),
            taken: BTreeMap::new(),
            returned: BTreeMap::new(),
            added: BTreeMap::new(),
            unsure: BTreeMap::new(),
            signs: Vec::new(),
            first: newest.opened,
            last: newest.opened,
            taken_at: None,
        };
        for alert in alerts {
            add(&mut group.taken, &alert.taken);
            add(&mut group.returned, &alert.returned);
            add(&mut group.added, &alert.added);
            add(&mut group.unsure, &alert.unsure);
            for stack in alert.stacks() {
                match group.stacks.iter_mut().find(|s| s.item == stack.item) {
                    Some(same) => {
                        // Marked only if everything that is still missing is.
                        same.stolen = (same.stolen || same.left() == 0)
                            && (stack.stolen || stack.left() == 0);
                        same.taken += stack.taken;
                        same.put += stack.put;
                        same.disabled += stack.disabled;
                        same.recovered += stack.recovered;
                    }
                    None => group.stacks.push(stack),
                }
            }
            if !alert.before.is_empty() || !alert.after.is_empty() {
                group.signs.push([alert.before.clone(), alert.after.clone()]);
            }
            group.first = group.first.min(alert.opened);
            group.last = group.last.max(alert.opened);
            group.taken_at = group.taken_at.max(alert.taken_at);
        }
        Some(group)
    }

    /// Whether it stands out in the list: something was taken and kept, broken or changed.
    pub fn stands_out(&self) -> bool {
        self.sort.stands_out()
    }

    /// What happened, in a few lines. With `full` also exactly when.
    pub fn describe(&self, now: u64, full: bool) -> Vec<(Tone, String)> {
        let mut lines = vec![(Tone::Plain, self.heading())];
        let mut items = Vec::new();
        if self.stands_out() {
            let mut gone = self.taken.clone();
            gone.retain(|item, amount| {
                *amount = amount.saturating_sub(self.returned.get(item).copied().unwrap_or(0));
                *amount > 0
            });
            list_items(&gone, Tone::Gone, &mut items);
        }
        list_items(&self.added, Tone::Added, &mut items);
        if let Some([before, after]) = self.signs.first() {
            for (name, text) in [("Was", before), ("Now", after)] {
                let text: Vec<_> = text.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
                if !text.is_empty() {
                    items.push((Tone::Field, format!("{name}: {}", text.join(" / "))));
                }
            }
        }
        if !items.is_empty() {
            lines.push((Tone::Plain, String::new()));
            lines.append(&mut items);
        }
        lines.push((Tone::Plain, String::new()));
        let unsure: u64 = self.unsure.values().sum();
        if unsure > 0 {
            lines.push((Tone::Field, format!("Maybe someone else: {unsure} items")));
        }
        if full {
            if self.times > 1 {
                lines.push((Tone::Field, format!("First: {}", date(self.first))));
            }
            lines.push((Tone::Field, format!("Last: {}", date(self.last))));
            if let Some(at) = self.taken_at {
                lines.push((Tone::Field, format!("Last taken: {}", date(at))));
            }
        } else {
            lines.push((Tone::Field, format!("Last: {}", ago(self.last, now))));
        }
        lines
    }

    fn heading(&self) -> String {
        let n = self.times;
        let (what, unit) = match self.sort {
            Sort::Looked => ("Took nothing".to_owned(), "visits"),
            Sort::Returned => ("Put everything back".to_owned(), "visits"),
            Sort::Took => ("Took items".to_owned(), "visits"),
            Sort::Broke => (format!("Broke the {}", title(&self.block)), "times"),
            Sort::BrokeSign => ("Broke the sign".to_owned(), "times"),
            Sort::ChangedSign => ("Changed the sign".to_owned(), "times"),
        };
        if n == 1 { what } else { format!("{what}, {n} {unit}") }
    }
}

fn add(total: &mut BTreeMap<String, u64>, more: &BTreeMap<String, u64>) {
    for (item, amount) in more {
        *total.entry(item.clone()).or_default() += amount;
    }
}

pub struct Page {
    pub groups: Vec<Group>,
    pub page: usize,
    pub pages: usize,
    /// How many alerts there are on all pages together.
    pub count: usize,
}

/// What makes two alerts be about the same shop. If its owner or the first line of its sign
/// changes, it counts as another one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShopKey {
    world: String,
    pos: [i32; 3],
    owner: String,
    sign: Sign,
}

impl ShopKey {
    pub fn of(alert: &Alert) -> Self {
        Self {
            world: alert.world.clone(),
            pos: alert.shop.as_ref().map_or(alert.pos, |shop| shop.pos),
            owner: alert.owner.to_lowercase(),
            sign: alert.sign,
        }
    }

    pub const fn title(&self) -> &'static str {
        self.sign.title()
    }

    fn has(&self, alert: &Alert) -> bool {
        alert.shop.as_ref().map_or(alert.pos, |shop| shop.pos) == self.pos
            && alert.sign == self.sign
            && alert.world == self.world
            && alert.owner.to_lowercase() == self.owner
    }
}

/// A shop or watched chest in the list.
#[derive(Clone, Debug)]
pub struct ShopEntry {
    pub key: ShopKey,
    /// Empty if there was no chest at the sign.
    pub block: String,
    text: String,
    owner: String,
    alerts: usize,
    /// How many of them are about something taken, broken or changed.
    serious: usize,
    last: u64,
}

impl ShopEntry {
    pub fn name(&self) -> &str {
        if self.text.is_empty() { self.key.sign.title() } else { &self.text }
    }

    pub fn stands_out(&self) -> bool {
        self.serious > 0
    }

    /// Where it is. The overworld goes without saying.
    pub fn place(&self) -> String {
        let [x, y, z] = self.key.pos;
        let world = title(&self.key.world);
        if world == "Overworld" { format!("{x} {y} {z}") } else { format!("{x} {y} {z}, {world}") }
    }

    /// With `all` it also says whose it is.
    pub fn describe(&self, now: u64, all: bool) -> Vec<(Tone, String)> {
        let mut lines = Vec::new();
        if !self.text.is_empty() {
            lines.push((Tone::Plain, self.key.sign.title().to_owned()));
        }
        lines.push((Tone::Plain, String::new()));
        if all {
            lines.push((Tone::Field, format!("Owner: {}", self.owner)));
        }
        lines.push((Tone::Field, format!("Location: {}", self.place())));
        lines.push((Tone::Field, format!("Last activity: {}", ago(self.last, now))));
        if self.serious > 0 {
            let s = if self.serious == 1 { "" } else { "s" };
            lines.push((Tone::Alarm, format!("{} incident{s}", self.serious)));
        }
        lines
    }
}

pub struct ShopPage {
    pub shops: Vec<ShopEntry>,
    pub page: usize,
    pub pages: usize,
    /// How many shops there are on all pages together.
    pub count: usize,
}

impl Log {
    /// The alerts up to `newest`, newest first.
    fn until(&self, newest: u64) -> impl Iterator<Item = &Alert> {
        self.alerts.range(..=newest).rev().map(|(_, alert)| alert)
    }

    /// One page of shops, only those of `owner` if there is one. Those with the newest alerts come
    /// first. If there are fewer pages it is the last one.
    pub fn shops(&self, newest: u64, page: usize, size: usize, owner: Option<&str>) -> ShopPage {
        let mut shops: Vec<ShopEntry> = Vec::new();
        let mut known = HashMap::new();
        for alert in self.until(newest) {
            if owner.is_some_and(|owner| !alert.owner.eq_ignore_ascii_case(owner)) {
                continue;
            }
            let key = ShopKey::of(alert);
            let index = *known.entry(key.clone()).or_insert(shops.len());
            if index == shops.len() {
                shops.push(ShopEntry {
                    key,
                    block: String::new(),
                    text: String::new(),
                    owner: alert.owner.clone(),
                    alerts: 0,
                    serious: 0,
                    last: alert.opened,
                });
            }
            let entry = &mut shops[index];
            entry.alerts += 1;
            entry.serious += usize::from(Sort::of(alert).stands_out());
            if let Some(shop) = &alert.shop {
                for (text, new) in [(&mut entry.block, &shop.block), (&mut entry.text, &shop.text)] {
                    if text.is_empty() {
                        text.clone_from(new);
                    }
                }
            }
        }
        let count = shops.len();
        let pages = count.div_ceil(size).max(1);
        let page = page.min(pages - 1);
        ShopPage { shops: shops.into_iter().skip(page * size).take(size).collect(), page, pages, count }
    }

    /// The block that stands for the shop at these blocks: the one it had before, so making a
    /// chest a double chest doesn't start a new shop.
    pub fn known_shop(&self, world: &str, owner: &str, blocks: &[[i32; 3]]) -> Option<[i32; 3]> {
        self.until(u64::MAX)
            .filter(|a| a.world == world && a.owner.eq_ignore_ascii_case(owner))
            .filter_map(|alert| alert.shop.as_ref())
            // A sign that had no chest isn't the shop.
            .find(|shop| !shop.block.is_empty() && blocks.contains(&shop.pos))
            .map(|shop| shop.pos)
    }

    /// One page of the groups of a shop, those with the newest alerts first. If there are fewer
    /// pages it is the last one.
    pub fn page(&self, newest: u64, page: usize, size: usize, shop: &ShopKey) -> Page {
        let mut groups: Vec<Vec<&Alert>> = Vec::new();
        let mut known = HashMap::new();
        let mut count = 0;
        for alert in self.until(newest).filter(|alert| shop.has(alert)) {
            count += 1;
            let index = *known.entry((&alert.uuid, Sort::of(alert))).or_insert(groups.len());
            if index == groups.len() {
                groups.push(Vec::new());
            }
            groups[index].push(alert);
        }
        let pages = groups.len().div_ceil(size).max(1);
        let page = page.min(pages - 1);
        let shown = groups.iter().skip(page * size).take(size);
        Page { groups: shown.filter_map(|g| Group::new(g)).collect(), page, pages, count }
    }

    /// The group that an alert is in.
    pub fn group(&self, id: u64, newest: u64, shop: &ShopKey) -> Option<Group> {
        let alerts = self.same(id, newest, shop);
        Group::new(&alerts.iter().rev().filter_map(|id| self.alerts.get(id)).collect::<Vec<_>>())
    }

    /// The ids of the alerts that share a head with this one.
    pub fn same(&self, id: u64, newest: u64, shop: &ShopKey) -> BTreeSet<u64> {
        let Some(one) = self.alerts.get(&id) else { return BTreeSet::new() };
        let same = |a: &&Alert| {
            shop.has(a) && a.uuid == one.uuid && Sort::of(a) == Sort::of(one)
        };
        self.until(newest).filter(same).map(|a| a.id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alert::Shop;

    fn text(alerts: &[&Alert]) -> Vec<String> {
        Group::new(alerts).unwrap().describe(7200, false).into_iter().map(|(_, line)| line).collect()
    }

    fn log(alerts: impl IntoIterator<Item = Alert>) -> Log {
        let mut log = Log::default();
        log.alerts = (1..).zip(alerts).map(|(id, a)| (id, Alert { id, ..a })).collect();
        log
    }

    fn by(player: usize) -> Alert {
        Alert { uuid: player.to_string(), ..Default::default() }
    }

    fn took(amount: u64) -> Alert {
        Alert { taken: [("minecraft:diamond".into(), amount)].into(), ..by(1) }
    }

    /// The shop that alerts without a place are in.
    fn shop() -> ShopKey {
        ShopKey::of(&Alert::default())
    }

    #[test]
    fn pages_are_newest_first_and_do_not_shift() {
        let mut log = log((1..=100).map(by));
        let ids = |page: Page| page.groups.iter().map(|g| g.id).collect::<Vec<_>>();
        assert_eq!(ids(log.page(100, 0, 45, &shop())), (56..=100).rev().collect::<Vec<_>>());
        assert_eq!(ids(log.page(100, 2, 45, &shop())), (1..=10).rev().collect::<Vec<_>>());
        log.alerts.insert(101, Alert { id: 101, ..by(101) });
        assert_eq!(ids(log.page(100, 0, 45, &shop()))[0], 100);
        let last = log.page(100, 9, 45, &shop());
        assert_eq!((last.page, last.pages, last.count), (2, 3, 100));
        assert_eq!(Log::default().page(0, 0, 45, &shop()).pages, 1);
    }

    #[test]
    fn an_owner_only_gets_their_own_shops() {
        let owners = ["Bob", "Alice"].into_iter().cycle().take(100);
        let log = log((1..).zip(owners).map(|(n, o)| Alert { owner: o.into(), pos: [n, 0, 0], ..by(1) }));
        let page = log.shops(100, 1, 45, Some("alice"));
        assert_eq!(page.shops.iter().map(|s| s.key.pos[0]).collect::<Vec<_>>(), [10, 8, 6, 4, 2]);
        assert_eq!((page.page, page.pages, page.count), (1, 2, 50));
        let none = log.shops(100, 0, 45, Some("Al"));
        assert_eq!((none.shops.len(), none.pages, none.count), (0, 1, 0));
        assert_eq!(log.shops(100, 0, 45, None).count, 100);
    }

    #[test]
    fn a_shop_is_one_entry_with_its_latest_text() {
        let at = |x, text: &str, alert: Alert| {
            let shop = Shop { pos: [1, 2, 3], block: "minecraft:chest".into(), text: text.into() };
            Alert { pos: [x, 2, 3], shop: Some(shop), owner: "Kyle".into(), world: "w".into(), ..alert }
        };
        let watch = Alert { sign: Sign::Watch, ..at(1, "", by(1)) };
        let log = log([at(1, "old", took(1)), at(2, "Wood", by(2)), at(1, "", by(1)), watch]);
        let page = log.shops(9, 0, 45, Some("kyle"));
        let shops: Vec<_> = page.shops.iter().map(|s| (s.name(), s.alerts, s.serious)).collect();
        assert_eq!(shops, [("Watched chest", 1, 0), ("Wood", 3, 1)]);
        assert_eq!(log.page(9, 0, 45, &page.shops[1].key).count, 3);
        // The other half of a double chest and the sign next to it lead to the same shop.
        assert_eq!(log.known_shop("w", "kyle", &[[0, 2, 3], [1, 2, 3]]), Some([1, 2, 3]));
        assert_eq!(log.known_shop("w", "Bob", &[[1, 2, 3]]), None);
        assert_eq!(log.known_shop("w", "Kyle", &[[2, 2, 3]]), None);
    }

    #[test]
    fn only_the_same_player_and_sort_share_a_head() {
        let returned = Alert { returned: took(3).taken, ..took(3) };
        let sign = Alert { kind: Kind::BrokeSign, ..by(1) };
        let other = Alert { uuid: "2".into(), ..took(9) };
        let log = log([took(1), by(1), returned, took(5), other, sign, by(1)]);
        let page = log.page(9, 0, 45, &shop());
        let heads: Vec<_> = page.groups.iter().map(|g| (g.id, g.sort, g.times)).collect();
        assert_eq!(
            heads,
            [
                (7, Sort::Looked, 2),
                (6, Sort::BrokeSign, 1),
                (5, Sort::Took, 1),
                (4, Sort::Took, 2),
                (3, Sort::Returned, 1),
            ]
        );
        assert_eq!(page.count, 7);
        let group = log.group(1, 9, &shop()).unwrap();
        assert_eq!((group.id, group.stacks.len(), group.stacks[0].taken), (4, 1, 6));
    }

    #[test]
    fn a_group_never_includes_shops_of_someone_else() {
        let of = |owner: &str, n| Alert { owner: owner.into(), ..took(n) };
        let log = log([of("Alice", 1), of("Bob", 10), of("Alice", 100)]);
        let alice = ShopKey { owner: "alice".into(), ..shop() };
        let page = log.page(3, 0, 45, &alice);
        assert_eq!((page.groups.len(), page.groups[0].stacks[0].taken), (1, 101));
        assert_eq!(log.group(3, 3, &alice).unwrap().stacks[0].taken, 101);
    }

    #[test]
    fn a_group_adds_up_items() {
        let at = |n: u64| Alert { opened: n, taken_at: Some(n), ..took(n) };
        let alerts = [&at(20), &at(10), &at(5)];
        assert_eq!(text(&alerts), ["Took items, 3 visits", "", "- 35 Diamond", "", "Last: 1h ago"]);
        let full = Group::new(&alerts).unwrap().describe(0, true);
        assert_eq!(
            full.iter().skip(4).map(|(_, line)| line.as_str()).collect::<Vec<_>>(),
            [
                "First: 1970-01-01 00:00:05 UTC",
                "Last: 1970-01-01 00:00:20 UTC",
                "Last taken: 1970-01-01 00:00:20 UTC",
            ]
        );
    }

    #[test]
    fn breaking_and_changing_are_described() {
        let broke = Alert { kind: Kind::Broke, block: "minecraft:barrel".into(), ..Default::default() };
        assert_eq!(text(&[&broke]), ["Broke the Barrel", "", "Last: 2h ago"]);
        assert_eq!(text(&[&broke, &broke])[0], "Broke the Barrel, 2 times");
        let changed = Alert {
            kind: Kind::ChangedSign,
            before: ["[shop]", "", "", "Kyle"].map(String::from).into(),
            after: ["hi", "", "", ""].map(String::from).into(),
            ..Default::default()
        };
        let sign = ["", "Was: [shop] / Kyle", "Now: hi", "", "Last: 2h ago"];
        assert_eq!(text(&[&changed]), [&["Changed the sign"][..], &sign].concat());
        assert_eq!(text(&[&changed, &changed]), [&["Changed the sign, 2 times"][..], &sign].concat());
    }

    #[test]
    fn only_what_is_gone_is_listed() {
        let mut alert = Alert { returned: took(10).taken, ..took(10) };
        assert!(!Group::new(&[&alert]).unwrap().stands_out());
        assert_eq!(text(&[&alert]), ["Put everything back", "", "Last: 2h ago"]);
        alert.returned.insert("minecraft:diamond".into(), 4);
        alert.added.insert("minecraft:dirt".into(), 3);
        alert.unsure.insert("minecraft:dirt".into(), 2);
        assert!(Group::new(&[&alert]).unwrap().stands_out());
        let lines =
            ["Took items", "", "- 6 Diamond", "+ 3 Dirt", "", "Maybe someone else: 2 items", "Last: 2h ago"];
        assert_eq!(text(&[&alert]), lines);
    }

    #[test]
    fn long_lists_are_cut_short() {
        let taken = (1..=7).map(|n| (format!("minecraft:thing_{n}"), n)).collect();
        let lines = text(&[&Alert { taken, ..Default::default() }]);
        assert_eq!(lines[2..8].join("|"), "- 7 Thing 7|- 6 Thing 6|- 5 Thing 5|- 4 Thing 4|- 3 Thing 3|and 2 more");
    }

    #[test]
    fn a_shop_says_where_it_is() {
        let alert = |world: &str, amount| Alert {
            world: world.into(),
            owner: "Kyle".into(),
            shop: Some(Shop { pos: [1, 2, 3], text: "Wood".into(), ..Shop::default() }),
            ..took(amount)
        };
        let lines = |alert, all| {
            let page = log([alert]).shops(9, 0, 9, None);
            page.shops[0].describe(7200, all).into_iter().map(|l| l.1).collect::<Vec<_>>().join("|")
        };
        assert_eq!(
            lines(alert("minecraft:overworld", 1), false),
            "Shop||Location: 1 2 3|Last activity: 2h ago|1 incident"
        );
        assert_eq!(
            lines(alert("minecraft:the_nether", 1), true),
            "Shop||Owner: Kyle|Location: 1 2 3, The Nether|Last activity: 2h ago|1 incident"
        );
    }
}
