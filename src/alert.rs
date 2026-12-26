//! What gets recorded, how it is stored, and how it is worded.

use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{item::{self, Tag}, shop::Sign};

/// The oldest alerts are dropped beyond this many.
pub const MAX_ALERTS: usize = 10_000;
/// Lines of items a head lists before it says "and N more".
const MAX_ITEM_LINES: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Opened,
    /// Broke the chest or barrel. `taken` is what was inside.
    Broke,
    BrokeSign,
    ChangedSign,
}

/// One kind of item and how many went out of and into the chest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stack {
    pub item: Tag,
    #[serde(default)]
    pub taken: u64,
    #[serde(default)]
    pub put: u64,
    /// The owner marked it as stolen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stolen: bool,
    /// How many of them are disabled right now.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub disabled: u64,
    /// How many were given back, by the thief's copy reaching the owner or by `/snitch recover`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub recovered: u64,
    /// How many copies are left to destroy, because `/snitch recover` replaced them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub destroy: u64,
}

impl Default for Stack {
    fn default() -> Self {
        let item = Tag::Compound(BTreeMap::new());
        Self { item, taken: 0, put: 0, stolen: false, disabled: 0, recovered: 0, destroy: 0 }
    }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde calls it")]
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Which shop or watched chest an alert is about.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shop {
    /// Always the same block, whichever half of a double chest was used, and for its sign too.
    pub pos: [i32; 3],
    /// What it is made of. Empty for a sign without a chest.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub block: String,
    /// What its sign said.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

/// One thing a player did to a shop or watched chest.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub id: u64,
    #[serde(default)]
    pub kind: Kind,
    /// Whether it was a shop or a watched chest.
    #[serde(default, skip_serializing_if = "Sign::is_shop")]
    pub sign: Sign,
    pub player: String,
    pub uuid: String,
    pub owner: String,
    pub world: String,
    pub pos: [i32; 3],
    /// Alerts from before 0.7.0 get this when someone opens the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shop: Option<Shop>,
    /// When it happened, in Unix seconds.
    pub opened: u64,
    /// The block that was broken.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub block: String,
    /// The lines of the sign, before and after the change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// Item to amount. An item is its id and, in brackets, what is special about it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub taken: BTreeMap<String, u64>,
    /// What of `taken` they put back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub returned: BTreeMap<String, u64>,
    /// What they put in that they hadn't taken out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub added: BTreeMap<String, u64>,
    /// The exact items behind `taken`, `returned` and `added`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stacks: Vec<Stack>,
    /// When something was last taken, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<u64>,
    /// Left the chest while this player had it open, but someone else or a hopper may have it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unsure: BTreeMap<String, u64>,
}

#[derive(Default)]
pub struct Log {
    file: String,
    pub alerts: BTreeMap<u64, Alert>,
}

impl Log {
    /// Every line is an alert. A later line replaces an earlier one with the same id, so an
    /// alert is stored when the chest opens and again when it closes.
    pub fn load(file: String) -> std::io::Result<(Self, usize)> {
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let (mut alerts, mut lines, mut damaged) = (BTreeMap::new(), 0, 0);
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            lines += 1;
            match serde_json::from_str::<Alert>(line) {
                Ok(alert) => _ = alerts.insert(alert.id, alert),
                Err(_) => damaged += 1,
            }
        }
        let mut log = Self { file, alerts };
        log.trim();
        // Damaged lines stay in the file for someone to look at.
        if damaged == 0 && lines > log.alerts.len() {
            log.rewrite()?;
        } else if !text.is_empty() && !text.ends_with('\n') {
            // A crash cut the last line short. Keep the next alert off that line.
            OpenOptions::new().append(true).open(&log.file)?.write_all(b"\n")?;
        }
        Ok((log, damaged))
    }

    fn rewrite(&self) -> std::io::Result<()> {
        let mut text = String::new();
        for alert in self.alerts.values() {
            text += &serde_json::to_string(alert)?;
            text.push('\n');
        }
        let new = format!("{}.new", self.file);
        std::fs::write(&new, text)?;
        std::fs::rename(new, &self.file)
    }

    fn trim(&mut self) {
        while self.alerts.len() > MAX_ALERTS {
            self.alerts.pop_first();
        }
    }

    pub fn add(&mut self, mut alert: Alert) -> std::io::Result<u64> {
        let id = self.alerts.last_key_value().map_or(1, |(id, _)| id + 1);
        alert.id = id;
        self.alerts.insert(id, alert);
        self.trim();
        self.store(id).map(|()| id)
    }

    pub fn store(&self, id: u64) -> std::io::Result<()> {
        let Some(alert) = self.alerts.get(&id) else {
            return Ok(());
        };
        let line = serde_json::to_string(alert)? + "\n";
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)?
            .write_all(line.as_bytes())
    }
}

/// The colour a line of an alert is shown in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// A name and a value with `: ` between them, each in its own colour.
    Field,
    Alarm,
    /// Something that left the chest.
    Gone,
    /// Something that was put in.
    Added,
}

impl Alert {
    /// The exact items. Alerts from before they were stored only know the kind of item.
    pub fn stacks(&self) -> Vec<Stack> {
        if !self.stacks.is_empty() {
            return self.stacks.clone();
        }
        let taken = self.taken.iter();
        taken.map(|(id, n)| Stack { item: item::plain(id), taken: *n, ..Stack::default() }).collect()
    }
}

/// Lists the items there are most of, such as `- 5 Diamond`.
pub fn list_items(items: &BTreeMap<String, u64>, tone: Tone, lines: &mut Vec<(Tone, String)>) {
    let sign = if tone == Tone::Added { '+' } else { '-' };
    let mut items: Vec<_> = items.iter().collect();
    items.sort_by(|a, b| b.1.cmp(a.1));
    for (id, amount) in items.iter().take(MAX_ITEM_LINES) {
        lines.push((tone, format!("{sign} {amount} {}", title(id))));
    }
    if items.len() > MAX_ITEM_LINES {
        lines.push((Tone::Plain, format!("and {} more", items.len() - MAX_ITEM_LINES)));
    }
}

/// `minecraft:diamond_sword (used)` becomes `Diamond Sword (used)`.
pub fn title(label: &str) -> String {
    let (id, details) = label.find(" (").map_or((label, ""), |at| label.split_at(at));
    let name = id
        .rsplit(':')
        .next()
        .unwrap_or(id)
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
        })
        .collect::<Vec<String>>()
        .join(" ");
    name + details
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn ago(at: u64, now: u64) -> String {
    match now.saturating_sub(at) {
        0..60 => "just now".to_owned(),
        s @ 60..3600 => format!("{}m ago", s / 60),
        s @ 3600..86400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86400),
    }
}

pub fn date(at: u64) -> String {
    let (year, month, day) = civil(at / 86400);
    let (hour, minute, second) = (at / 3600 % 24, at / 60 % 60, at % 60);
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Days since 1970-01-01 to a date (Howard Hinnant's `civil_from_days`).
fn civil(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + u64::from(month <= 2), month, doy - (153 * mp + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> String {
        let file = std::env::temp_dir().join(format!("sentry-{}-{name}", std::process::id()));
        _ = std::fs::remove_file(&file);
        file.to_string_lossy().into_owned()
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(date(1_709_210_096), "2024-02-29 12:34:56 UTC");
        assert_eq!(date(1_798_761_599), "2026-12-31 23:59:59 UTC");
        let ages = [59, 60, 7200, 90_000].map(|now| ago(0, now));
        assert_eq!(ages, ["just now", "1m ago", "2h ago", "1d ago"]);
        assert_eq!(ago(9, 0), "just now");
    }

    #[test]
    fn closing_replaces_the_line_from_opening() {
        let file = temp("log");
        let mut log = Log::load(file.clone()).unwrap().0;
        let id = log.add(Alert { player: "A".into(), ..Default::default() }).unwrap();
        log.alerts.get_mut(&id).unwrap().taken.insert("minecraft:diamond".into(), 5);
        log.store(id).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 2);
        let (again, damaged) = Log::load(file.clone()).unwrap();
        assert_eq!((again.alerts, damaged), (log.alerts, 0));
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 1);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_cut_off_line_loses_only_that_alert() {
        let file = temp("cut");
        let mut log = Log::load(file.clone()).unwrap().0;
        log.add(Alert::default()).unwrap();
        OpenOptions::new().append(true).open(&file).unwrap().write_all(b"{\"id\":2,").unwrap();
        let (mut log, damaged) = Log::load(file.clone()).unwrap();
        assert_eq!((log.alerts.len(), damaged), (1, 1));
        log.add(Alert::default()).unwrap();
        assert_eq!(Log::load(file.clone()).unwrap().0.alerts.len(), 2);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn alerts_from_the_first_version_still_load() {
        let old = r#"{"id":1,"player":"A","uuid":"","owner":"B","world":"w","pos":[1,2,3],"opened":5}"#;
        let alert: Alert = serde_json::from_str(old).unwrap();
        assert_eq!((alert.kind, alert.pos), (Kind::Opened, [1, 2, 3]));
    }
}
