//! Story starters: what a new story begins with, as data ([docs/reference/starters.md]).
//!
//! A starter names a base, who you play, where and with what a new game starts, the story's
//! states (named flags, in a block for each chapter) and its first pages (walk-in scenes written
//! in the script DSL). It holds ids and the text its authors wrote, never bytes from the disc, so
//! it can be shared: every member's Living Tool builds the same project from their own disc
//! (the app's `starter_apply`, through the same commands the screens call).
//!
//! The built-in starters live in `data/starters/<id>.json`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::edit::script::{self, Node};
use crate::edit::EditError;
use crate::tier2::ast::{Stmt, Val};
use crate::tier2::dsl::{self, Severity};

/// Flags below this are scratch flags each pack reuses; a story's states are game-wide.
const SCRATCH_END: u16 = 0x40;
/// The engine's own band (`0xF0`–`0xFF`): the Knight hidden, scene music, the Baby…
const ENGINE: std::ops::RangeInclusive<u16> = 0xF0..=0xFF;
/// Tier-2 SET, CLEAR and IF flag.
const OP_SET: u8 = 0x04;
const OP_CLEAR: u8 = 0x05;
const OP_IF_FLAG: u8 = 0x0B;

/// A flag, written `"0x200"` in a starter (or as a number).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Flag(pub u16);

impl Serialize for Flag {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("0x{:03X}", self.0))
    }
}

impl<'de> Deserialize<'de> for Flag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Num(u16),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Num(n) => Ok(Flag(n)),
            Raw::Text(t) => t
                .strip_prefix("0x")
                .and_then(|h| u16::from_str_radix(h, 16).ok())
                .map(Flag)
                .ok_or_else(|| serde::de::Error::custom(format!("“{t}” isn't a flag: write it 0x200"))),
        }
    }
}

/// The base a starter is written for: `id`, at `version` or a later one with the same major.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseRef {
    pub id: String,
    pub version: String,
}

/// Where a new game starts, when not where the base starts it (`boot_set`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Boot {
    pub chunk: u32,
    pub x: i16,
    pub z: i16,
    /// In eighths (0 = +z, 2 = +x).
    pub facing: u8,
    /// The NPC pack a new area loads (a retail chunk's comes from the game's table).
    #[serde(default)]
    pub pack: Option<u32>,
}

/// What a new game starts with (`start_set`). The partner is whoever stands in the Baby's
/// slot: Ibkee, with Darkbeat & Ibkee as Play as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    pub level: u16,
    pub partner: bool,
    pub partner_level: u16,
    /// `None` keeps the base's 100.
    #[serde(default)]
    pub rubies: Option<u32>,
    /// GIVE operands, as the New game card takes them (items, key items 500+, toys 1000+).
    #[serde(default)]
    pub items: Vec<u16>,
    /// States set at a new game, by name.
    #[serde(default)]
    pub states: Vec<String>,
}

/// A block of flags set aside for part of the story, so writers allocate from their own block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Band {
    pub name: String,
    pub from: Flag,
    pub to: Flag,
}

/// A named flag: what the Story screen draws as a state, and the project's flag list names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub name: String,
    pub flag: Flag,
    pub summary: String,
    #[serde(default)]
    pub detail: String,
}

/// Where a page starts on the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spot {
    pub chunk: u32,
    pub x: i16,
    pub z: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageKind {
    /// A walk-in scene (`scene_create`): plays when the hero steps on its spot while its cue is set.
    Scene,
}

/// One of the story's first pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub kind: PageKind,
    pub title: String,
    /// Its spot; `None` is where a new game starts, so the scene plays as the hero appears.
    #[serde(default)]
    pub at: Option<Spot>,
    /// The state it waits for, by name; its script clears it. `None` plays it every visit.
    #[serde(default)]
    pub cue: Option<String>,
    /// The page's program in the script DSL, a line each (screen 11; `get_reference script_dsl`).
    pub script: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Starter {
    pub id: String,
    pub version: u32,
    pub title: String,
    pub summary: String,
    pub base: BaseRef,
    /// A content pack with `playAs` ([`crate::pack`]), e.g. `darkbeat-ibkee`.
    #[serde(default)]
    pub play_as: Option<String>,
    #[serde(default)]
    pub boot: Option<Boot>,
    pub start: Start,
    #[serde(default)]
    pub bands: Vec<Band>,
    #[serde(default)]
    pub states: Vec<State>,
    #[serde(default)]
    pub pages: Vec<Page>,
}

fn bad(m: impl Into<String>) -> EditError {
    EditError::new("STARTER_INVALID", m)
}

/// `"1.10.2"` → (1, 10, 2).
fn semver(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.split('-').next()?.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

impl BaseRef {
    /// The base `id`@`version` can carry this starter: the same base, at this version or a later
    /// one with the same major (a new major may move what the starter names).
    pub fn accepts(&self, id: &str, version: &str) -> bool {
        match (semver(&self.version), semver(version)) {
            (Some(want), Some(have)) => id == self.id && have.0 == want.0 && have >= want,
            _ => false,
        }
    }

    pub fn tag(&self) -> String {
        format!("{}@{}", self.id, self.version)
    }
}

impl Starter {
    pub fn parse(json: &str) -> Result<Self, EditError> {
        serde_json::from_str(json).map_err(|e| bad(format!("The starter doesn't read: {e}.")))
    }

    pub fn state(&self, name: &str) -> Option<&State> {
        self.states.iter().find(|s| s.name == name)
    }

    /// The flag of a state, by name.
    pub fn flag(&self, name: &str) -> Result<u16, EditError> {
        self.state(name).map(|s| s.flag.0).ok_or_else(|| bad(format!("“{name}” isn't one of the starter's states.")))
    }

    /// The statements of page `i`'s script.
    fn stmts(&self, i: usize) -> Result<Vec<Stmt>, EditError> {
        let p = &self.pages[i];
        let (stmts, diags) = dsl::parse(&p.script.join("\n"));
        match diags.iter().find(|d| d.severity == Severity::Error) {
            Some(d) => Err(bad(format!("{}, line {}: {}", p.title, d.line, d.message))),
            None => Ok(stmts),
        }
    }

    /// Page `i`'s program as the Structured view's tree, for `scene_create`.
    pub fn tree(&self, i: usize) -> Result<Vec<Node>, EditError> {
        Ok(script::tree_of_stmts(&self.stmts(i)?))
    }

    /// Checks what doesn't need a disc: names, flags in their bands, states the pages and the
    /// start name, and scripts that parse. `flag_count` is the base's (`0x2A0` on HackerGC v1);
    /// the app checks the rest as it applies the starter.
    pub fn check(&self, flag_count: u16) -> Result<(), EditError> {
        if self.id.is_empty() || !self.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(bad(format!("A starter's id is lowercase letters, digits and - (“{}”).", self.id)));
        }
        if semver(&self.base.version).is_none() {
            return Err(bad(format!("The base version “{}” isn't x.y.z.", self.base.version)));
        }
        let mut bands: Vec<&Band> = self.bands.iter().collect();
        bands.sort_by_key(|b| b.from);
        for b in &bands {
            if b.from > b.to || b.to.0 >= flag_count || b.from.0 < SCRATCH_END {
                return Err(bad(format!("The band “{}” (0x{:03X}–0x{:03X}) isn't a run of story flags below 0x{flag_count:03X}.", b.name, b.from.0, b.to.0)));
            }
        }
        if let Some(w) = bands.windows(2).find(|w| w[1].from <= w[0].to) {
            return Err(bad(format!("The bands “{}” and “{}” overlap.", w[0].name, w[1].name)));
        }
        let mut seen = std::collections::BTreeMap::new();
        for s in &self.states {
            let f = s.flag.0;
            if f < SCRATCH_END || ENGINE.contains(&f) || f >= flag_count {
                return Err(bad(format!("{} is 0x{f:03X}: a state is a story flag (0x040–0x{:03X}, not 0x0F0–0x0FF).", s.name, flag_count - 1)));
            }
            if !bands.is_empty() && !bands.iter().any(|b| (b.from.0..=b.to.0).contains(&f)) {
                return Err(bad(format!("{} (0x{f:03X}) is in none of the starter's bands.", s.name)));
            }
            if let Some(other) = seen.insert(f, &s.name) {
                return Err(bad(format!("{other} and {} are both 0x{f:03X}.", s.name)));
            }
            if self.states.iter().filter(|o| o.name == s.name).count() > 1 {
                return Err(bad(format!("Two states are called {}.", s.name)));
            }
        }
        for name in &self.start.states {
            self.flag(name)?;
        }
        if self.start.level == 0 || self.start.partner_level == 0 || self.start.level > 99 || self.start.partner_level > 99 {
            return Err(bad("Levels run 1–99."));
        }
        for (i, p) in self.pages.iter().enumerate() {
            if let Some(c) = &p.cue {
                self.flag(c)?;
            }
            let stmts = self.stmts(i)?;
            // A story flag the page touches is one of the starter's states, so the map names it.
            for f in flags_of(&stmts) {
                if f >= SCRATCH_END && !ENGINE.contains(&f) && !self.states.iter().any(|s| s.flag.0 == f) {
                    return Err(bad(format!("{} uses 0x{f:03X}, which none of the starter's states names.", p.title)));
                }
            }
            if let Some(c) = &p.cue {
                let cue = self.flag(c)?;
                if !clears(&stmts, cue) {
                    return Err(bad(format!("{} waits for {c} but never clears it, so it would play every time.", p.title)));
                }
            }
        }
        Ok(())
    }
}

/// Every flag a program sets, clears or tests.
fn flags_of(stmts: &[Stmt]) -> Vec<u16> {
    let mut out = Vec::new();
    for s in stmts {
        match s {
            Stmt::Op { op: OP_SET | OP_CLEAR, args, .. } => {
                if let Some(Val::Num(n)) = args.first() {
                    out.push(*n as u16);
                }
            }
            Stmt::If { op, arg, then, els, .. } => {
                if let (OP_IF_FLAG, Some(Val::Num(n))) = (*op, arg) {
                    out.push(*n as u16);
                }
                out.extend(flags_of(then));
                out.extend(flags_of(els));
            }
            _ => {}
        }
    }
    out
}

/// The program clears `flag` on its way through (outside any branch).
fn clears(stmts: &[Stmt], flag: u16) -> bool {
    stmts.iter().any(|s| matches!(s, Stmt::Op { op: OP_CLEAR, args, .. } if matches!(args.first(), Some(Val::Num(n)) if *n as u16 == flag)))
}

static BUILTIN: std::sync::OnceLock<Vec<Starter>> = std::sync::OnceLock::new();

/// The starters Living Tool ships.
pub fn builtin() -> &'static [Starter] {
    BUILTIN.get_or_init(|| [include_str!("../data/starters/darkbeats-crusade.json")].iter().map(|j| Starter::parse(j).expect("a built-in starter reads")).collect())
}

pub fn find(id: &str) -> Option<&'static Starter> {
    builtin().iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HackerGC v1's flag count.
    const HGC: u16 = 0x2A0;

    #[test]
    fn the_builtin_starters_check() {
        for s in builtin() {
            s.check(HGC).unwrap_or_else(|e| panic!("{}: {}", s.id, e.message));
            for i in 0..s.pages.len() {
                assert!(!s.tree(i).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn darkbeats_crusade() {
        let s = find("darkbeats-crusade").unwrap();
        assert!(s.base.accepts("hackergc-blank", "1.1.0"));
        assert_eq!(s.play_as.as_deref(), Some("darkbeat-ibkee"));
        // A new game starts in Orgo's village square, whose pack (npc/6) the game's table decides.
        let b = s.boot.as_ref().expect("a start spot");
        assert_eq!((b.chunk, b.x, b.z, b.pack), (78, 0, 0, None));
        assert_eq!(s.start.states, ["prologue_pending"]);
        // The bands share out the whole of HackerGC's extra flags, 0x200–0x29F.
        let total: u32 = s.bands.iter().map(|b| (b.to.0 - b.from.0 + 1) as u32).sum();
        assert_eq!(total, 0xA0);
        // The prologue waits for the start's state, clears it and opens chapter 1.
        let p = &s.pages[0];
        assert_eq!(p.cue.as_deref(), Some("prologue_pending"));
        let tree = s.tree(0).unwrap();
        let ops: Vec<(u8, Option<i64>)> = tree
            .iter()
            .filter_map(|n| match n {
                Node::Op { op, args, .. } => Some((*op, args.first().and_then(|a| if let script::Arg::Num { value } = a { Some(*value) } else { None }))),
                _ => None,
            })
            .collect();
        assert!(ops.contains(&(OP_CLEAR, Some(0x200))));
        assert!(ops.contains(&(OP_SET, Some(0x201))));
        assert!(tree.iter().all(|n| !matches!(n, Node::Op { at: Some(_), .. })), "a starter's nodes have no address yet");
    }

    #[test]
    fn base_versions() {
        let b = BaseRef { id: "hackergc-blank".into(), version: "1.1.0".into() };
        assert!(b.accepts("hackergc-blank", "1.1.0"));
        assert!(b.accepts("hackergc-blank", "1.2.0"));
        assert!(b.accepts("hackergc-blank", "1.2.0-dev"));
        assert!(!b.accepts("hackergc-blank", "1.0.1"));
        assert!(!b.accepts("hackergc-blank", "2.0.0"));
        assert!(!b.accepts("other", "1.1.0"));
    }

    fn sample() -> Starter {
        Starter::parse(
            r#"{
              "id": "test", "version": 1, "title": "Test", "summary": "",
              "base": { "id": "hackergc-blank", "version": "1.1.0" },
              "start": { "level": 5, "partner": true, "partnerLevel": 3, "states": ["intro"] },
              "bands": [ { "name": "All", "from": "0x200", "to": "0x20F" } ],
              "states": [ { "name": "intro", "flag": "0x200", "summary": "" }, { "name": "met", "flag": 513, "summary": "" } ],
              "pages": [ { "kind": "scene", "title": "Intro", "cue": "intro", "script": ["say \"{box:3}Hello.\"", "clear 0x200", "set 0x201"] } ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn checks_catch_mistakes() {
        let ok = sample();
        ok.check(HGC).unwrap();
        assert_eq!(ok.states[1].flag, Flag(0x201));
        assert_eq!(serde_json::to_value(Flag(0x201)).unwrap(), "0x201");

        let mut s = sample();
        s.start.states = vec!["nope".into()];
        assert!(s.check(HGC).unwrap_err().message.contains("nope"));

        let mut s = sample();
        s.pages[0].script.retain(|l| !l.starts_with("clear"));
        assert!(s.check(HGC).unwrap_err().message.contains("never clears"));

        let mut s = sample();
        s.pages[0].script.push("set 0x205".into());
        assert!(s.check(HGC).unwrap_err().message.contains("0x205"));

        let mut s = sample();
        s.states[1].flag = Flag(0x210);
        assert!(s.check(HGC).unwrap_err().message.contains("none of the starter's bands"));

        let mut s = sample();
        s.states[1].flag = Flag(0x200);
        assert!(s.check(HGC).unwrap_err().message.contains("both 0x200"));

        let mut s = sample();
        s.states[0].flag = Flag(0xFF);
        s.bands.clear();
        assert!(s.check(HGC).is_err(), "an engine flag isn't a state");

        let mut s = sample();
        s.pages[0].script.push("bogus 1 2".into());
        assert!(s.check(HGC).unwrap_err().message.contains("Intro, line"));

        assert!(sample().check(0x200).is_err(), "retail has no 0x200");
    }
}
