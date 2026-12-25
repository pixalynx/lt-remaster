//! Research 18 (speedrun route): which events the game needs before its ending, in an order that
//! works, read from the disc alone.
//!
//! `cargo run --release -p lt-core --example speedrun_route -- <disc.bin> [route.json] [--want toys] [--why <fact>…]`
//! (also `--no-order`, `--no-fly`, `--by-doors`, `--land <chunk> <x> <z>`, `--frontier`, `--list`, `--map <chunk>`, `--quiet`; a fact is `0x086`, `goal`, `s:<pack>:<flag>`, `item:<n>`,
//! `area:<n>` or `chunk:<n>`)
//!
//! The game is a set of *facts* that only grow here (a planner's "delete relaxation"): event flags
//! that are set, items held, and the places the Knight can stand (*areas*: the standing regions of
//! `world::walk`, joined across the overworld's chunk edges). A fact comes from walking through a
//! door whose rung holds, or from a story page (`lt_core::story`) the Knight can start where he can
//! stand, down a lane whose `if`s hold. The search adds facts until nothing new comes, keeping how
//! each one first came; walking back from the goal over those records gives the pages the ending
//! needs. Everything else is optional.
//!
//! What it leaves out is listed in `docs/research/18-speedrun-route.md`.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Serialize;

use lt_core::gamedata::{GameData, Source};
use lt_core::npc::NpcPack;
use lt_core::story::{self, Node, PackIn, PageKind, Start, Step};
use lt_core::trigger::{self, Hotspot, Outcome, TriggerRecord};
use lt_core::world::{self, walk::Walk};
use lt_core::worldmap::WorldDisc;
use lt_core::{flags, DiscImage, FileTable, PsxExe};

/// `FileTable_NpcBin` entry 17 aliases entry 0.
const PACK_ALIAS: u16 = 17;
/// The standing lattice of `world::walk`: 256 × 256 points, 16 units apart, from −2048.
const L: usize = 256;
const NONE: u16 = u16::MAX;
/// A new game (`ovr01.c:531`): the Knight's bedroom.
const START: (u16, i16, i16) = (326, 0x1FC, 0x4C);
/// A door or a scene spot fires within this of its middle; talking and examining reach further.
const BOX: i32 = 0x20;
const TALK: i32 = 96;
const SPOT: i32 = 112;
const HOTSPOT: i32 = 0x40;
/// The square of a Warp Gate where the key works (the narrower of its two sides, halved).
const GATE: i32 = 16;
/// The Warp Gate Key.
const KEY: u16 = 185;

fn half_of(kind: &str) -> i32 {
    match kind {
        "hotspot" => HOTSPOT,
        "key" => GATE,
        _ => BOX,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
enum Fact {
    /// A story or engine flag (0x040 and up).
    Flag(u16),
    /// A scratch flag (0x001–0x03F) of one place.
    Scratch(u16, u16),
    /// An item (< 1000) or a Living Toy (1000 + row) in the bag.
    Item(u16),
    /// The Knight can stand in this area.
    Area(u32),
    /// Darwin sends the party to the last battles.
    Goal,
    /// What stood in his way somewhere (a line that turns him back, someone in a doorway) is gone:
    /// learned from playing it, true once any of its conditions holds.
    Gate(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Via {
    Start,
    Door(usize),
    /// A page's effect, started from one of its spots.
    Page { page: usize, effect: usize, spot: usize },
    /// A scratch flag set in another place and not wiped on the way (taken only when the search
    /// has nothing else left).
    Carry,
    /// Riding the water bug between two docks on one sea.
    WaterBug,
    /// On the Baby's back, to anywhere on the overworld.
    Fly,
    /// What was in the way is gone.
    Gate,
}

#[derive(Debug, Clone)]
struct Prov {
    stamp: u32,
    via: Via,
    needs: Vec<Fact>,
}

#[derive(Clone)]
struct Door {
    pack: u16,
    chunk: u16,
    x: i16,
    z: i16,
    to: u16,
    tx: i16,
    tz: i16,
    kind: &'static str,
    from: Vec<u32>,
    arrive: Option<u32>,
    conds: Vec<Fact>,
    /// The flags of the rungs before its own: while one holds, that rung is live and this door isn't.
    dead: Vec<u16>,
}

/// None of the conditions that put another rung or placing branch first holds now. Only story flags and
/// items count: a scratch flag may be wiped again (a step on a `set 0xFD` record), which the search
/// can't plan for.
fn none_hold(st: &Exact, dead: &[u16]) -> bool {
    none_held(&st.flags, st, dead)
}

/// The same for a person on his own map, who stays as the load placed them.
fn none_held_here(st: &Exact, spot: &Spot) -> bool {
    none_held(if spot.half != BOX && spot.chunk == st.chunk { &st.seen } else { &st.flags }, st, &spot.dead)
}

fn none_held(flags: &[bool], st: &Exact, dead: &[u16]) -> bool {
    !dead.iter().any(|&f| match f {
        0x40..=511 => flags[f as usize],
        f if f >= 1000 => st.items.contains(&(f - 1000)),
        _ => false,
    })
}

#[derive(Debug, Clone)]
enum Does {
    Set(Fact),
    Warp { chunk: u16, x: i16, z: i16, area: Option<u32> },
    /// The script walks the Knight (through anything) on the chunk the page started on: the area
    /// he ends in, per chunk a spot of the page is on.
    /// (`areas`: the spot's chunk, the area he ends in, and the chunk and point he ends at.)
    Walk { x: i16, z: i16, dir: u16, rest: Vec<u16>, areas: Vec<(u16, u32, u16, i16, i16)> },
    Battle(u16),
    Goal,
}

#[derive(Debug, Clone)]
struct Effect {
    conds: Vec<Fact>,
    /// The `if`s it is on the `else` side of: it happens only while none of these holds. The search, whose
    /// facts only grow, can't use that; the search by time over the game as it stands can.
    nots: Vec<Fact>,
    does: Does,
}

#[derive(Clone)]
struct Spot {
    /// How near he must be: a walk-in box, or talking and examining range.
    half: i32,
    chunk: u16,
    x: i16,
    z: i16,
    areas: Vec<u32>,
    conds: Vec<Fact>,
    /// As a door's: the rungs or placing branches tried before its own.
    dead: Vec<u16>,
}

#[derive(Clone)]
struct PageInfo {
    spots: Vec<Spot>,
    effects: Vec<Effect>,
}

/// One chunk's standing lattice.
struct Geo {
    region: Vec<u16>,
    height: Vec<i16>,
    regions: u32,
}

impl Geo {
    fn of(id: u32, chunk: &[u8], entries: &[(i16, i16)]) -> Self {
        let w = Walk::of_chunk(id, chunk, entries);
        let mut region = vec![NONE; L * L];
        let mut height = vec![0i16; L * L];
        let mut regions = 0;
        for j in 0..L {
            for i in 0..L {
                height[j * L + i] = w.lattice_height(i, j);
                if let Some(r) = w.lattice_region(i, j) {
                    region[j * L + i] = r as u16;
                    regions = regions.max(r + 1);
                }
            }
        }
        Geo { region, height, regions }
    }

    /// The regions with a standing point within `half` of (x, z) on both axes.
    fn near(&self, x: i32, z: i32, half: i32) -> Vec<u16> {
        let mut out = Vec::new();
        let lo = |v: i32| ((v - half + 0x800 + 15).div_euclid(16)).clamp(0, L as i32 - 1) as usize;
        let hi = |v: i32| ((v + half + 0x800).div_euclid(16)).clamp(0, L as i32 - 1) as usize;
        if x + half < -0x800 || x - half > 0x7FF || z + half < -0x800 || z - half > 0x7FF {
            return out;
        }
        for j in lo(z)..=hi(z) {
            for i in lo(x)..=hi(x) {
                let r = self.region[j * L + i];
                if r != NONE && !out.contains(&r) {
                    out.push(r);
                }
            }
        }
        out
    }

    /// The region he ends up in on arriving at (x, z): the nearest standing point's, within `within`.
    fn arrive(&self, x: i32, z: i32, within: i32) -> Option<u16> {
        let mut best: Option<(i32, u16)> = None;
        for half in (0..=within).step_by(16) {
            for r in self.near(x, z, half) {
                if best.is_none() {
                    best = Some((half, r));
                }
            }
            if best.is_some() {
                break;
            }
        }
        best.map(|b| b.1)
    }
}

struct Uf(Vec<u32>);

impl Uf {
    fn find(&mut self, mut a: u32) -> u32 {
        while self.0[a as usize] != a {
            let p = self.0[a as usize];
            self.0[a as usize] = self.0[p as usize];
            a = p;
        }
        a
    }
    fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b) as usize] = a.min(b);
        }
    }
}

struct Names {
    flags: BTreeMap<(u16, Option<u16>), flags::Meaning>,
    items: BTreeMap<u16, String>,
    places: Vec<String>,
    /// Area → the chunk of its lowest region, to print.
    area_chunk: HashMap<u32, u16>,
}

impl Names {
    fn fact(&self, f: &Fact) -> String {
        match *f {
            Fact::Flag(n) => format!("0x{n:03X} {}", self.flags.get(&(n, None)).map_or("", |m| m.name.as_str())),
            Fact::Scratch(p, n) => format!("0x{n:03X}@{}", self.places[p as usize]),
            Fact::Item(i) => format!("item {i} {}", self.items.get(&i).map_or("", String::as_str)),
            Fact::Area(a) => format!("area {a} (chunk {})", self.area_chunk.get(&a).copied().unwrap_or(0)),
            Fact::Goal => "the last battles".into(),
            Fact::Gate(g) => format!("way {g} clear"),
        }
    }
}

/// The effects of a flow, each with the `if`s (as facts) on the way to it.
fn effects(flow: &[Step], place: u16, conds: &mut Vec<Fact>, nots: &mut Vec<Fact>, pack: u16, here: &mut Option<u16>, out: &mut Vec<Effect>) {
    let fact = |f: u16| if f < 0x40 { Fact::Scratch(place, f) } else { Fact::Flag(f) };
    for s in flow {
        let does = match &s.node {
            Node::Branch { kind, value, then, els, .. } => {
                let need = match *kind {
                    "flag" if *value != 0 => Some(fact(*value as u16)),
                    "item" => Some(Fact::Item(*value as u16)),
                    _ => None,
                };
                conds.extend(need);
                let was = *here;
                effects(then, place, conds, nots, pack, here, out);
                if need.is_some() {
                    conds.pop();
                }
                *here = was;
                nots.extend(need);
                effects(els, place, conds, nots, pack, here, out);
                if need.is_some() {
                    nots.pop();
                }
                *here = was;
                continue;
            }
            Node::Flag { flag, set: true } if !matches!(*flag, 0 | 0xF8 | 0xFD) && *flag < flags::count() => Does::Set(fact(*flag)),
            Node::Chest { flag, item } => {
                if !matches!(*flag, 0 | 0xF8) && *flag < flags::count() {
                    out.push(Effect { conds: conds.clone(), nots: nots.clone(), does: Does::Set(fact(*flag)) });
                }
                Does::Set(Fact::Item(*item))
            }
            Node::Give { item } => Does::Set(Fact::Item(*item)),
            Node::Warp { chunk, x, z, .. } | Node::Inn { chunk, x, z } => {
                *here = Some(*chunk);
                Does::Warp { chunk: *chunk, x: *x, z: *z, area: None }
            }
            Node::Walk { baby: false, x, z, dir, rest } if (*x, *z) != (0, 0) => match *here {
                Some(chunk) => {
                    let (x, z) = walk_end(*x, *z, *dir, rest, &|_| true);
                    Does::Warp { chunk, x, z, area: None }
                }
                None => Does::Walk { x: *x, z: *z, dir: *dir, rest: rest.clone(), areas: Vec::new() },
            },
            Node::Battle { id } => Does::Battle(*id),
            // Darwin's "Are you ready?": the canned task that flies the party to the last battles.
            Node::Stage { ops, .. } if pack == 38 && ops.iter().any(|o| o == "cutscene") => Does::Goal,
            _ => continue,
        };
        out.push(Effect { conds: conds.clone(), nots: nots.clone(), does });
    }
}

// ════════════════════════════════════════════════════════════════════════════════════════════════
// The game as it runs, to check what the search proposes: flags as they are, in each ladder the
// first rung that holds, boxes that fire where he walks, people he can't walk through.
// ════════════════════════════════════════════════════════════════════════════════════════════════

/// A step and a diagonal step of the path-finder, and what a box he doesn't mean to enter costs it.
const WALK: u32 = 16;
const DIAG: u32 = 23;
const BOXCOST: u32 = 1 << 20;
/// A fact nothing gives: what a door or a spot that turned out shut is made to wait for.
const NEVER: Fact = Fact::Flag(0x3FF);

// ── The clock ──
// In frames of the game's sixty a second, measured in the built-in emulator (research 18 §2).
/// The units he walks in a frame, and flies.
const WALK_PER: u32 = 3;
const FLY_PER: u32 = 5;
/// What a flight costs besides the way: the menu, the take-off, a quarter turn and the landing with the map
/// loading again.
const T_FLY: u32 = 990; // the Baby's menu ~100, take-off 326, a quarter turn 64, landing 497 (means over six places in the emulator)
/// A door to another map, one within a map, and what a Warp Gate's menu adds.
const T_DOOR: u32 = 250;
const T_DOOR_IN: u32 = 124;
const T_KEY: u32 = 100;
/// A text box with CROSS pressed every fourth frame; a camera move, wait or animation of a scene; starting a talk.
const T_BOX: u32 = 12;
const T_STAGE: u32 = 30;
const T_TALK: u32 = 36;
/// A battle: what a one-round random battle took from the first frame to walking again. A boss takes longer.
const T_BATTLE: u32 = 1326;
/// Boarding the water bug and getting off (not measured: two doors).
const T_RIDE: u32 = 500;
/// How much longer the way on foot between two doors of the overworld is than the straight line, in tenths
/// (from the walked lines of the first timed route).
const ROUND: u32 = 14;
/// A stop the ending is reached without is dropped unless the way round it costs more than this: a list with
/// fewer things to remember is worth two seconds.
const T_SPARE: u32 = 120;

/// Where the time of a stretch goes.
#[derive(Default, Clone, Copy, PartialEq, Debug, Serialize)]
struct Time {
    /// On foot, in units (the rest are frames).
    walked: u32,
    fly: u32,
    doors: u32,
    scenes: u32,
    battles: u32,
}

impl Time {
    fn all(&self) -> u32 {
        self.walked / WALK_PER + self.fly + self.doors + self.scenes + self.battles
    }

    fn add(&mut self, o: &Time) {
        self.walked += o.walked;
        self.fly += o.fly;
        self.doors += o.doors;
        self.scenes += o.scenes;
        self.battles += o.battles;
    }
}

fn clock(frames: u32) -> String {
    let s = frames / 60;
    if s >= 3600 { format!("{} h {:02} min {:02} s", s / 3600, s / 60 % 60, s % 60) } else { format!("{} min {:02} s", s / 60, s % 60) }
}

#[derive(Clone, PartialEq)]
struct Exact {
    flags: Vec<bool>,
    items: BTreeSet<u16>,
    chunk: u16,
    x: i16,
    z: i16,
    pack: u16,
    goal: bool,
    /// The flags as they stood when his map was last loaded (a door, a warp, a battle): people are
    /// placed then, and stay where they were put until the next load.
    seen: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq)]
enum Rec {
    Door { x: i16, z: i16, half: i32, to: u16, tx: i16, tz: i16 },
    Scene { x: i16, z: i16, page: usize, pack: u16, group: usize, rung: usize },
    Set { x: i16, z: i16, flag: u16, on: bool },
}

impl Rec {
    fn at(&self) -> (i16, i16, i32) {
        match *self {
            Rec::Door { x, z, half, .. } => (x, z, half),
            Rec::Scene { x, z, .. } | Rec::Set { x, z, .. } => (x, z, BOX),
        }
    }
}

struct Placed {
    slot: usize,
    x: i16,
    z: i16,
    solid: bool,
    r2: i32,
    /// What would put them elsewhere: the conditions of the placing branches before theirs, and the
    /// flags their walk waits on.
    free: Vec<u16>,
}

/// One chunk as it is set up now: the records of the live rungs, the people placed, and per lattice
/// point the record whose box holds it and the person he would bump into (index + 1, 0 = none).
struct Live {
    pack: u16,
    recs: Vec<Rec>,
    actors: Vec<Placed>,
    cover: Vec<u16>,
    wall: Vec<u16>,
}

#[derive(Debug, Clone)]
enum Block {
    /// A scene's boxes lie across the way and it walked him back.
    /// (`walls`: the boxes of the other scenes that turned him back; `own`: this one's.)
    Scene { pack: u16, group: usize, rung: usize, page: usize, walls: Boxes, own: Boxes },
    /// People stand in the way (chunk, slot); `free` is what would move them, empty if one never does.
    Actor { pack: u16, slots: Vec<(u16, usize)>, free: Vec<u16> },
    /// The door, box or person isn't there now, or no ground leads to it.
    Gone(String),
    /// A door or a scene took him somewhere else first.
    Moved(String),
}

enum Target {
    Box { chunk: u16, x: i16, z: i16, half: i32 },
    Near { chunk: u16, x: i16, z: i16, reach: i32 },
}

/// What happened on the way: the points walked, the doors taken, the scenes that fired, the battles.
#[derive(Default, Clone)]
struct Trace {
    pts: Vec<(u16, i16, i16)>,
    doors: Vec<(u16, i16, i16)>,
    scenes: Vec<usize>,
    battles: Vec<u16>,
    /// The line to follow, in order: (0, a stretch on foot, turn by turn), (1, a door), (2, the spot of a
    /// page that moves him), (3, a dock to ride from).
    trail: Vec<(u8, Vec<(u16, i16, i16)>)>,
    time: Time,
}

/// The answers he gives where a scene asks (yes/no, a choice, his purse): preset ones first, then a default.
struct Answers {
    preset: Vec<bool>,
    seen: usize,
    yes: bool,
}

struct Game<'a> {
    parsed: &'a [NpcPack],
    pack_at: &'a HashMap<u16, usize>,
    groups: Vec<Vec<trigger::TriggerGroup>>,
    ladders: Vec<Vec<Vec<trigger::PlacementBranch>>>,
    page_of: HashMap<(u16, u32), usize>,
    pages: &'a [story::Page],
    geos: &'a [Geo],
    pack_table: &'a [(u16, u16)],
    hot: Vec<(u16, Rec)>,
    /// The Warp Gates' squares, live while he holds the key.
    keyed: Vec<(u16, Rec)>,
    /// Whether to work out the line to follow as he walks (dear: only for the list that is kept).
    trails: std::cell::Cell<bool>,
    radius2: [i32; 4],
    /// Each pack's D block (walk programs are read from it).
    ds: Vec<&'a [u8]>,
    tables: &'a lt_core::scene::math::Tables,
}

type Boxes = Vec<(u16, i16, i16, i32)>;
type Flood = HashMap<u16, Vec<u64>>;

/// Where someone placed ends up when left alone.
enum Rest {
    At(i16, i16),
    /// Their walk program takes them off the map.
    Gone,
    /// They walk round and round.
    Roams,
}

impl Game<'_> {
    fn has(&self, st: &Exact, cond: u16) -> bool {
        match cond {
            0 => true,
            1..=511 => st.flags[cond as usize],
            512..=999 => false,
            c => st.items.contains(&(c - 1000)),
        }
    }

    /// `Field_LookupChunkNpcBinId`: the pack a chunk loads, or the one he came with.
    fn pack_on(&self, st: &Exact, chunk: u16) -> u16 {
        let Some(&(_, p)) = self.pack_table.iter().find(|(c, _)| *c == chunk) else { return st.pack };
        if chunk == 0xBC && !st.flags[0xBA] {
            return st.pack;
        }
        match p {
            10 if st.flags[0xE6] => 39,
            22 if st.flags[0xBA] => 25,
            22 if st.flags[0xE6] => 21,
            PACK_ALIAS => 0,
            p => p,
        }
    }

    /// The pack after a ride or a flight sets him down: the chunk's own, or, where it has none, the one
    /// whose records lie on it (any way there over the map loads that one first).
    fn pack_land(&self, st: &Exact, chunk: u16) -> u16 {
        if self.pack_table.iter().any(|(c, _)| *c == chunk) {
            return self.pack_on(st, chunk);
        }
        let owner = self.groups.iter().position(|gs| gs.iter().any(|g| g.chunk == chunk as i16 && g.rungs.iter().any(|r| !r.records.is_empty())));
        owner.and_then(|k| self.pack_at.iter().find(|(_, v)| **v == k).map(|(p, _)| *p)).unwrap_or(st.pack)
    }

    fn set(&self, st: &mut Exact, flag: u16, on: bool) {
        match (flag, on) {
            (0 | 0xF8, _) => {}
            (0xFD, true) => st.flags[1..0x40].fill(false),
            (f, on) if (f as usize) < st.flags.len() => st.flags[f as usize] = on,
            _ => {}
        }
    }

    fn live(&self, st: &Exact, chunk: u16) -> Live {
        let pack = self.pack_on(st, chunk);
        let (mut recs, mut actors) = (Vec::new(), Vec::new());
        if let Some(&k) = self.pack_at.get(&pack) {
            for (gi, g) in self.groups[k].iter().enumerate().filter(|(_, g)| g.chunk == chunk as i16) {
                let Some((ri, r)) = g.rungs.iter().enumerate().find(|(_, r)| self.has(st, r.flag)) else { continue };
                for q in &r.records {
                    match *q {
                        TriggerRecord::Door { x, z, to, tx, tz, .. } if world::valid_chunk(to as u32) && (to as u32) < world::CHUNK_COUNT => recs.push(Rec::Door { x, z, half: BOX, to, tx, tz }),
                        TriggerRecord::Set { x, z, flag, .. } => recs.push(Rec::Set { x, z, flag, on: true }),
                        TriggerRecord::Clear { x, z, flag, .. } => recs.push(Rec::Set { x, z, flag, on: false }),
                        TriggerRecord::Talk { x, z, actor, .. } => {
                            if let Some(&page) = lt_core::edit::scene::record_of(&self.parsed[k].actors, actor).and_then(|s| self.page_of.get(&(pack, s as u32))) {
                                recs.push(Rec::Scene { x, z, page, pack, group: gi, rung: ri });
                            }
                        }
                        _ => {}
                    }
                }
            }
            // (Records 0 and 1 are the Knight and the Baby.)
            for (slot, act) in self.parsed[k].actors.iter().enumerate().skip(2).filter(|(_, a)| (a.b & 0xFFFF) as u16 == chunk) {
                let Some((branch, br)) = self.ladders[k][slot].iter().enumerate().find(|(_, br)| self.has(st, br.cond)) else { continue };
                let then = |c: u16| match c {
                    1..=511 => st.seen[c as usize],
                    c => self.has(st, c),
                };
                let stays = self.ladders[k][slot].iter().find(|b| then(b.cond)).filter(|_| chunk == st.chunk && !matches!(br.outcome, Outcome::Place { .. }));
                if let Some(Outcome::Place { x, z, dir, .. }) = stays.map(|b| &b.outcome) {
                    if let (Rest::At(x, z), _) = self.rest(st, k, *x, *z, *dir, stays.unwrap().at as usize + 10) {
                        actors.push(Placed { slot, x, z, solid: false, r2: self.radius2[(act.d & 3) as usize], free: Vec::new() });
                    }
                }
                if let Outcome::Place { x, z, dir, .. } = br.outcome {
                    let (size, kind, model) = ((act.d & 0xFF) as usize, ((act.d >> 8) & 0xF) as u8, (act.b >> 16) as u8);
                    let solid = size != 0 && act.script != 0 && model != 0xFF && !matches!(kind, 1 | 2 | 4 | 5);
                    let (rest, mut free) = self.rest(st, k, x, z, dir, br.at as usize + 10);
                    free.extend(self.ladders[k][slot][..branch].iter().filter(|e| e.cond != 0 && !matches!(e.outcome, Outcome::Place { x: ex, z: ez, .. } if (ex, ez) == (x, z))).map(|e| e.cond));
                    match rest {
                        Rest::At(x, z) => actors.push(Placed { slot, x, z, solid, r2: self.radius2[size & 3], free }),
                        Rest::Roams => actors.push(Placed { slot, x, z, solid: false, r2: self.radius2[size & 3], free }),
                        Rest::Gone => {}
                    }
                }
            }
        }
        recs.extend(self.hot.iter().filter(|(c, _)| *c == chunk).map(|(_, r)| r.clone()));
        if st.items.contains(&KEY) {
            recs.extend(self.keyed.iter().filter(|(c, _)| *c == chunk).map(|(_, r)| r.clone()));
        }
        let span = |v: i32, half: i32| ((v - half + 0x800 + 15).div_euclid(16).clamp(0, L as i32 - 1) as usize, (v + half + 0x800).div_euclid(16).clamp(0, L as i32 - 1) as usize);
        let inside = |v: i32, half: i32| v + half >= -0x800 && v - half <= 0x7F0;
        let mut cover = vec![0u16; L * L];
        for (n, r) in recs.iter().enumerate() {
            let (x, z, half) = r.at();
            if !inside(x as i32, half) || !inside(z as i32, half) {
                continue;
            }
            let ((i0, i1), (j0, j1)) = (span(x as i32, half), span(z as i32, half));
            for j in j0..=j1 {
                for i in i0..=i1 {
                    if cover[j * L + i] == 0 {
                        cover[j * L + i] = n as u16 + 1;
                    }
                }
            }
        }
        let mut wall = vec![0u16; L * L];
        for (n, p) in actors.iter().enumerate().filter(|(_, p)| p.solid) {
            let r = (p.r2 as f64).sqrt() as i32 + 1;
            if !inside(p.x as i32, r) || !inside(p.z as i32, r) {
                continue;
            }
            let ((i0, i1), (j0, j1)) = (span(p.x as i32, r), span(p.z as i32, r));
            for j in j0..=j1 {
                for i in i0..=i1 {
                    let (dx, dz) = (i as i32 * 16 - 0x800 - p.x as i32, j as i32 * 16 - 0x800 - p.z as i32);
                    if dx * dx + dz * dz < p.r2 {
                        wall[j * L + i] = n as u16 + 1;
                    }
                }
            }
        }
        Live { pack, recs, actors, cover, wall }
    }

    /// A placed person's walk program (`WalkActor_RunScript`) run to where it stops for good, waits on a
    /// flag that isn't set, hides them or starts over.
    fn rest(&self, st: &Exact, k: usize, x: i16, z: i16, dir: u16, walk: usize) -> (Rest, Vec<u16>) {
        let d = self.ds[k];
        let word = |pc: usize| d.get(walk + pc * 2..walk + pc * 2 + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        let flag = |n: u16| st.flags.get(n as usize).copied().unwrap_or(false);
        let (mut px, mut pz, mut speed, mut ang) = (x as i32, z as i32, 0i32, dir as i32);
        let mut free = Vec::new();
        for pc in 0..256 {
            let op = word(pc);
            let n = op & 0xFFF;
            match op >> 12 {
                0 if n != 0 && flag(n) => {}
                0 => {
                    free.extend((1..512).contains(&n).then_some(n));
                    return (Rest::At(px as i16, pz as i16), free);
                }
                1 => ang = (n as i32) << 9,
                2 => {
                    let (dx, dz) = self.tables.polar(ang + if speed < 1 { 0x800 } else { 0 }, speed.abs());
                    px += dx * n as i32;
                    pz += dz * n as i32;
                }
                8 => speed = n as u8 as i8 as i32,
                6 => speed = -(n as u8 as i8 as i32),
                7 if n == 0 || flag(n) => return (Rest::Gone, free),
                7 if n < 512 => free.push(n),
                4 | 0xB => return (Rest::Roams, free),
                _ => {}
            }
        }
        (Rest::Roams, free)
    }

    /// Every lattice point he can walk to from `from` as things stand, per chunk (a bit each). People
    /// are walls but for `but` (chunk, slot); the boxes in `walls` are walls; a door's box is stepped
    /// into, not through.
    fn flood(&self, st: &Exact, from: (u16, usize, usize), walls: &[(u16, i16, i16, i32)], but: &[(u16, usize)]) -> Flood {
        let mut lives: HashMap<u16, Live> = HashMap::new();
        let mut seen: Flood = HashMap::new();
        let mut queue = std::collections::VecDeque::from([from]);
        seen.entry(from.0).or_insert_with(|| vec![0; L * L / 64])[(from.2 * L + from.1) >> 6] |= 1 << ((from.2 * L + from.1) & 63);
        while let Some((c, i, j)) = queue.pop_front() {
            let at = j * L + i;
            let lv = lives.entry(c).or_insert_with(|| self.live(st, c));
            if (c, i, j) != from && lv.cover[at] != 0 && matches!(lv.recs[lv.cover[at] as usize - 1], Rec::Door { .. }) {
                continue;
            }
            let ha = self.geos[c as usize].height[at];
            for (di, dj) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let Some((nc, ni, nj)) = self.over(c, i as i32 + di, j as i32 + dj) else { continue };
                let (geo, at) = (&self.geos[nc as usize], nj * L + ni);
                if geo.region[at] == NONE || (geo.height[at] as i32 - ha as i32).abs() > 0x20 || seen.get(&nc).is_some_and(|v| v[at >> 6] >> (at & 63) & 1 != 0) {
                    continue;
                }
                let lv = lives.entry(nc).or_insert_with(|| self.live(st, nc));
                if lv.wall[at] != 0 && !but.contains(&(nc, lv.actors[lv.wall[at] as usize - 1].slot)) {
                    continue;
                }
                let (x, z) = (ni as i32 * 16 - 0x800, nj as i32 * 16 - 0x800);
                if walls.iter().any(|&(wc, wx, wz, half)| wc == nc && (x - wx as i32).abs() <= half && (z - wz as i32).abs() <= half) {
                    continue;
                }
                seen.entry(nc).or_insert_with(|| vec![0; L * L / 64])[at >> 6] |= 1 << (at & 63);
                queue.push_back((nc, ni, nj));
            }
        }
        seen
    }

    /// A scripted walk of the Knight's: to its point, then the walk program he runs there. `8nnn` sets a
    /// speed (none: he stands; 12 and up: he runs), `1nnn` a heading, `2nnn` holds the pad that way for
    /// n frames: 6 units a frame, 12 at a run (measured in the game). A wall spends the frame; a door's
    /// box ends the walk, and the door takes him.
    fn stroll(&self, st: &mut Exact, x: i16, z: i16, dir: u16, rest: &[u16]) {
        (st.x, st.z) = (x, z);
        if rest.is_empty() {
            return;
        }
        let lv = self.live(st, st.chunk);
        let doors: Vec<(i16, i16, i32)> = lv.recs.iter().filter(|r| matches!(r, Rec::Door { .. })).map(Rec::at).collect();
        let (x, z, _) = stroll_on(&self.geos[st.chunk as usize], self.tables, x, z, dir, rest, &|n| st.flags.get(n as usize).copied().unwrap_or(false), &doors);
        (st.x, st.z) = (x, z);
    }

    /// The lattice point (i, j) of chunk c, which may lie one step over an edge of an overworld chunk.
    fn over(&self, c: u16, i: i32, j: i32) -> Option<(u16, usize, usize)> {
        let (mut c, mut i, mut j) = (c, i, j);
        let n = L as i32;
        if (0..n).contains(&i) && (0..n).contains(&j) {
            return Some((c, i as usize, j as usize));
        }
        if c as u32 >= world::GRID_CHUNKS {
            return None;
        }
        let at = |x: u32, y: u32| world::chunk_at(x % world::GRID_W, y % world::GRID_H).unwrap() as u16;
        let (w, h) = (world::GRID_W, world::GRID_H);
        if i < 0 || i >= n {
            let (gx, gy) = world::grid_cell(c as u32)?;
            c = if i < 0 { at(gx + w - 2, gy) } else { at(gx + 2, gy) };
            i = i.rem_euclid(n);
        }
        if j < 0 || j >= n {
            let (gx, gy) = world::grid_cell(c as u32)?;
            let gy = if j < 0 { gy + 1 } else { gy + h - 1 };
            c = if i < n / 2 { at(gx + w - 1, gy) } else { at(gx + 1, gy) };
            i = (i + n / 2) % n;
            j = j.rem_euclid(n);
        }
        Some((c, i as usize, j as usize))
    }

    /// Where a lattice point is in the world, for the distance still to go (the overworld wraps).
    /// How far apart two points are on each axis: on one map, or across the overworld (which wraps).
    fn apart(&self, a: (u16, i32, i32), b: (u16, i32, i32)) -> Option<(i32, i32)> {
        let grid = |c: u16| world::grid_cell(c as u32).filter(|_| (c as u32) < world::GRID_CHUNKS);
        match (grid(a.0), grid(b.0)) {
            (Some((ax, ay)), Some((bx, by))) => {
                let (px, pz) = (world::GRID_W as i32 * 2048, world::GRID_H as i32 * 4096);
                let dx = (ax as i32 * 2048 + a.1 - bx as i32 * 2048 - b.1).rem_euclid(px);
                let dz = (-(ay as i32) * 4096 + a.2 + by as i32 * 4096 - b.2).rem_euclid(pz);
                Some((dx.min(px - dx), dz.min(pz - dz)))
            }
            _ if a.0 == b.0 => Some(((a.1 - b.1).abs(), (a.2 - b.2).abs())),
            _ => None,
        }
    }

    fn far(&self, a: (u16, i32, i32), b: (u16, i32, i32)) -> u32 {
        let Some((dx, dz)) = self.apart(a, b) else { return 0 };
        let (lo, hi) = (dx.min(dz), dx.max(dz));
        ((hi - lo) + lo * DIAG as i32 / WALK as i32).max(0) as u32
    }

    /// The cheapest way on foot from `from` to a point `goal` accepts. `shut` are records he can't
    /// cross (index into the chunk's live records); `people` = whether those placed block him.
    #[allow(clippy::too_many_arguments)]
    fn path(&self, st: &Exact, lives: &mut HashMap<u16, Live>, from: (u16, usize, usize), aim: (u16, i32, i32), goal: &dyn Fn(u16, i32, i32) -> bool, shut: &[(u16, usize)], calm: &[(u16, usize)], people: bool) -> Option<Vec<(u16, usize, usize)>> {
        use std::cmp::Reverse;
        let key = |c: u16, i: usize, j: usize| (c as u32) << 16 | (j as u32) << 8 | i as u32;
        let mut seen: HashMap<u16, Vec<(u32, u32)>> = HashMap::new();
        let mut heap = std::collections::BinaryHeap::new();
        let xz = |i: usize, j: usize| (i as i32 * 16 - 0x800, j as i32 * 16 - 0x800);
        let h = |c: u16, i: usize, j: usize| {
            let (x, z) = xz(i, j);
            self.far((c, x, z), aim)
        };
        seen.entry(from.0).or_insert_with(|| vec![(u32::MAX, u32::MAX); L * L])[from.2 * L + from.1] = (0, u32::MAX);
        heap.push(Reverse((h(from.0, from.1, from.2), 0u32, key(from.0, from.1, from.2))));
        let mut pops = 0u32;
        while let Some(Reverse((_, g, k))) = heap.pop() {
            let (c, i, j) = ((k >> 16) as u16, (k & 0xFF) as usize, (k >> 8 & 0xFF) as usize);
            if seen[&c][j * L + i].0 < g {
                continue;
            }
            let (x, z) = xz(i, j);
            if goal(c, x, z) {
                let mut out = vec![(c, i, j)];
                let mut at = k;
                loop {
                    let p = seen[&((at >> 16) as u16)][(at >> 8 & 0xFF) as usize * L + (at & 0xFF) as usize].1;
                    if p == u32::MAX {
                        break;
                    }
                    out.push(((p >> 16) as u16, (p & 0xFF) as usize, (p >> 8 & 0xFF) as usize));
                    at = p;
                }
                out.reverse();
                return Some(out);
            }
            pops += 1;
            if pops > 6_000_000 {
                return None;
            }
            let ha = self.geos[c as usize].height[j * L + i];
            // Whether he can stand on a neighbour, a step from here.
            let open = |lives: &mut HashMap<u16, Live>, di: i32, dj: i32| -> Option<(u16, usize, usize, u32)> {
                let (nc, ni, nj) = self.over(c, i as i32 + di, j as i32 + dj)?;
                let geo = &self.geos[nc as usize];
                let at = nj * L + ni;
                if geo.region[at] == NONE || (geo.height[at] as i32 - ha as i32).abs() > 0x20 {
                    return None;
                }
                let lv = lives.entry(nc).or_insert_with(|| self.live(st, nc));
                // Through someone only to find who it is: dearer still through one who never moves.
                let through = match lv.wall[at] {
                    0 => 0,
                    _ if people => return None,
                    n if lv.actors[n as usize - 1].free.is_empty() => 1 << 26,
                    _ => 1 << 21,
                };
                let cost = match lv.cover[at] {
                    0 => 0,
                    r if shut.contains(&(nc, r as usize - 1)) => return None,
                    r if calm.contains(&(nc, r as usize - 1)) => 0,
                    _ => BOXCOST,
                };
                Some((nc, ni, nj, cost + through))
            };
            let side = [(1, 0), (-1, 0), (0, 1), (0, -1)].map(|(di, dj)| open(lives, di, dj));
            let mut next: Vec<(u16, usize, usize, u32)> = side.iter().flatten().map(|&(nc, ni, nj, cost)| (nc, ni, nj, cost + WALK)).collect();
            for (a, b, di, dj) in [(0, 2, 1, 1), (0, 3, 1, -1), (1, 2, -1, 1), (1, 3, -1, -1)] {
                if side[a].is_some() && side[b].is_some() {
                    if let Some((nc, ni, nj, cost)) = open(lives, di, dj) {
                        next.push((nc, ni, nj, cost + DIAG));
                    }
                }
            }
            for (nc, ni, nj, cost) in next {
                let ng = g.saturating_add(cost);
                let slot = &mut seen.entry(nc).or_insert_with(|| vec![(u32::MAX, u32::MAX); L * L])[nj * L + ni];
                if ng < slot.0 {
                    *slot = (ng, k);
                    heap.push(Reverse((ng.saturating_add(h(nc, ni, nj)), ng, key(nc, ni, nj))));
                }
            }
        }
        None
    }

    /// The turns of a walked line: the fewest of its points he can walk straight between, over the same
    /// ground and through no box the walk itself kept out of.
    fn pull(&self, st: &Exact, lives: &mut HashMap<u16, Live>, path: &[(u16, usize, usize)]) -> Vec<(u16, i16, i16)> {
        let n = path.len();
        let pt = |k: usize| (path[k].0, (path[k].1 as i32 * 16 - 0x800) as i16, (path[k].2 as i32 * 16 - 0x800) as i16);
        if n < 3 {
            return (0..n).map(pt).collect();
        }
        // Where each point is from the first, in lattice steps, across the chunks' edges.
        let mut g: Vec<(i32, i32)> = vec![(0, 0)];
        for k in 1..n {
            let ((c0, i0, j0), (c1, i1, j1)) = (path[k - 1], path[k]);
            let mut d = (i1 as i32 - i0 as i32, j1 as i32 - j0 as i32);
            if c0 != c1 {
                'find: for dj in -1..=1 {
                    for di in -1..=1 {
                        if self.over(c0, i0 as i32 + di, j0 as i32 + dj) == Some((c1, i1, j1)) {
                            d = (di, dj);
                            break 'find;
                        }
                    }
                }
            }
            g.push((g[k - 1].0 + d.0, g[k - 1].1 + d.1));
        }
        let mut own: std::collections::HashSet<(u16, u16)> = Default::default();
        for &(c, i, j) in path {
            let r = lives.entry(c).or_insert_with(|| self.live(st, c)).cover[j * L + i];
            if r != 0 {
                own.insert((c, r));
            }
        }
        let clear = |lives: &mut HashMap<u16, Live>, a: usize, b: usize| -> bool {
            let (mut c, mut i, mut j) = path[a];
            let (dx, dz) = (g[b].0 - g[a].0, g[b].1 - g[a].1);
            let steps = dx.abs().max(dz.abs());
            let (mut px, mut pz) = (0, 0);
            for s in 1..=steps {
                let (nx, nz) = ((2 * dx * s + steps).div_euclid(2 * steps), (2 * dz * s + steps).div_euclid(2 * steps));
                let (di, dj) = (nx - px, nz - pz);
                (px, pz) = (nx, nz);
                let ha = self.geos[c as usize].height[j * L + i] as i32;
                let mut one = |di: i32, dj: i32| -> Option<(u16, usize, usize)> {
                    let (nc, ni, nj) = self.over(c, i as i32 + di, j as i32 + dj)?;
                    let at = nj * L + ni;
                    let geo = &self.geos[nc as usize];
                    if geo.region[at] == NONE || (geo.height[at] as i32 - ha).abs() > 0x20 {
                        return None;
                    }
                    let lv = lives.entry(nc).or_insert_with(|| self.live(st, nc));
                    (lv.wall[at] == 0 && (lv.cover[at] == 0 || own.contains(&(nc, lv.cover[at])))).then_some((nc, ni, nj))
                };
                if di != 0 && dj != 0 && (one(di, 0).is_none() || one(0, dj).is_none()) {
                    return false;
                }
                let Some(next) = one(di, dj) else { return false };
                (c, i, j) = next;
            }
            (c, i, j) == path[b]
        };
        let mut out = vec![pt(0)];
        let mut a = 0;
        while a < n - 1 {
            let (mut best, mut miss, mut b) = (a + 1, 0, a + 2);
            while b < n && miss < 24 {
                if clear(lives, a, b) {
                    (best, miss) = (b, 0);
                } else {
                    miss += 1;
                }
                b += 1;
            }
            out.push(pt(best));
            a = best;
        }
        out
    }

    /// Plays a page down the lane the flags pick, with `ans` where it asks. True = it ended.
    fn run(&self, st: &mut Exact, pack: u16, flow: &[Step], ans: &mut Answers, tr: &mut Trace) -> bool {
        for s in flow {
            match &s.node {
                Node::Branch { kind, value, then, els, .. } => {
                    let take = match *kind {
                        "flag" => (1..512).contains(value) && st.flags[*value as usize],
                        "item" => st.items.contains(&(*value as u16)),
                        _ => {
                            ans.seen += 1;
                            tr.time.scenes += T_BOX;
                            ans.preset.get(ans.seen - 1).copied().unwrap_or(ans.yes)
                        }
                    };
                    if self.run(st, pack, if take { then } else { els }, ans, tr) {
                        return true;
                    }
                }
                Node::Flag { flag, set } => self.set(st, *flag, *set),
                Node::Say { lines, .. } => tr.time.scenes += T_BOX * lines.iter().map(|l| 1 + l.matches('¶').count() as u32).sum::<u32>(),
                Node::Chest { flag, item } => {
                    self.set(st, *flag, true);
                    st.items.insert(*item);
                    tr.time.scenes += T_BOX;
                }
                Node::Give { item } => {
                    st.items.insert(*item);
                    tr.time.scenes += T_BOX;
                }
                Node::Walk { baby: false, x, z, dir, rest } if (*x, *z) != (0, 0) => {
                    let was = (st.x as i32, st.z as i32);
                    self.stroll(st, *x, *z, *dir, rest);
                    tr.time.scenes += (((st.x as i32 - was.0).abs() + (st.z as i32 - was.1).abs()) as u32).min(4096) / WALK_PER;
                }
                Node::Warp { chunk, x, z, .. } | Node::Inn { chunk, x, z } if (*chunk as u32) < world::CHUNK_COUNT && world::valid_chunk(*chunk as u32) => {
                    tr.time.doors += T_DOOR;
                    st.pack = self.pack_on(st, *chunk);
                    (st.chunk, st.x, st.z) = (*chunk, *x, *z);
                    st.seen.clone_from(&st.flags);
                }
                Node::Battle { id } => {
                    tr.battles.push(*id);
                    tr.time.battles += T_BATTLE;
                    st.seen.clone_from(&st.flags);
                }
                Node::Stage { ops, .. } if pack == 38 && ops.iter().any(|o| o == "cutscene") => st.goal = true,
                Node::Stage { ops, .. } => tr.time.scenes += T_STAGE * ops.len() as u32,
                Node::End => return true,
                _ => {}
            }
        }
        false
    }

    /// Plays a page; where it asks, the answers that make `want` true if any do (else all yes).
    fn play(&self, st: &mut Exact, page: usize, want: Option<&dyn Fn(&Exact) -> bool>, tr: &mut Trace) {
        let pg = &self.pages[page];
        tr.scenes.push(page);
        let go = |st: &Exact, preset: Vec<bool>, yes: bool| {
            let (mut s, mut t) = (st.clone(), Trace::default());
            let mut ans = Answers { preset, seen: 0, yes };
            self.run(&mut s, pg.pack, &pg.flow, &mut ans, &mut t);
            (s, t, ans.seen)
        };
        let (mut best, mut bt, asked) = go(st, Vec::new(), true);
        if let Some(want) = want.filter(|w| !w(&best)) {
            let mut tries: Vec<(Vec<bool>, bool)> = vec![(Vec::new(), false)];
            for k in 0..asked.min(10) {
                let mut one = vec![true; k];
                one.push(false);
                tries.push((one, true));
                let mut other = vec![false; k];
                other.push(true);
                tries.push((other, false));
            }
            for (preset, yes) in tries {
                let (s, t, _) = go(st, preset, yes);
                if want(&s) {
                    (best, bt) = (s, t);
                    break;
                }
            }
        }
        *st = best;
        tr.time.scenes += T_TALK;
        tr.time.add(&bt.time);
        tr.battles.extend(bt.battles);
    }

    /// The live record whose box he stands in, if any.
    fn under(&self, st: &Exact, lv: &Live) -> Option<usize> {
        lv.recs.iter().position(|r| {
            let (x, z, half) = r.at();
            (st.x as i32 - x as i32).abs() <= half && (st.z as i32 - z as i32).abs() <= half
        })
    }

    /// Fires what he stands in, until nothing more does.
    fn settle(&self, st: &mut Exact, tr: &mut Trace) {
        for _ in 0..8 {
            let lv = self.live(st, st.chunk);
            let Some(n) = self.under(st, &lv) else { return };
            let was = st.clone();
            match lv.recs[n] {
                Rec::Set { flag, on, .. } => self.set(st, flag, on),
                Rec::Scene { page, .. } => self.play(st, page, None, tr),
                Rec::Door { to, tx, tz, x, z, .. } => {
                    tr.doors.push((st.chunk, x, z));
                    tr.time.doors += if to == st.chunk { T_DOOR_IN } else { T_DOOR };
                    tr.trail.push((1, vec![(st.chunk, x, z)]));
                    st.pack = self.pack_on(st, to);
                    (st.chunk, st.x, st.z) = (to, tx, tz);
                    st.seen.clone_from(&st.flags);
                }
            }
            if *st == was {
                return;
            }
        }
    }

    /// The standing lattice point nearest (x, z) on a chunk, within `within`.
    fn stand(&self, chunk: u16, x: i32, z: i32, within: i32) -> Option<(usize, usize)> {
        let geo = &self.geos[chunk as usize];
        let (ci, cj) = (((x + 0x800 + 8).div_euclid(16)).clamp(0, L as i32 - 1), ((z + 0x800 + 8).div_euclid(16)).clamp(0, L as i32 - 1));
        let mut best: Option<(i32, usize, usize)> = None;
        let r = within / 16 + 1;
        for j in (cj - r).max(0)..=(cj + r).min(L as i32 - 1) {
            for i in (ci - r).max(0)..=(ci + r).min(L as i32 - 1) {
                if geo.region[j as usize * L + i as usize] == NONE {
                    continue;
                }
                let (dx, dz) = (i * 16 - 0x800 - x, j * 16 - 0x800 - z);
                let d = dx * dx + dz * dz;
                if dx.abs().max(dz.abs()) <= within && best.is_none_or(|b| d < b.0) {
                    best = Some((d, i as usize, j as usize));
                }
            }
        }
        best.map(|b| (b.1, b.2))
    }

    /// Walks to a target, firing what he steps in on the way. A box target fires on arrival (a scene
    /// with the answers that make `want` true).
    /// An overworld chunk with no pack of its own keeps the one he walks in with: where that is the wrong
    /// one for what he is after there, he comes by way of the nearest chunk that loads the right one.
    fn bring_pack(&self, st: &mut Exact, tc: u16, tx: i32, tz: i32, tr: &mut Trace) -> Result<(), Block> {
        if (tc as u32) >= world::GRID_CHUNKS || (st.chunk as u32) >= world::GRID_CHUNKS || self.pack_table.iter().any(|(c, _)| *c == tc) {
            return Ok(());
        }
        let need = self.pack_land(st, tc);
        if need == st.pack {
            return Ok(());
        }
        let via: Vec<u16> = self.pack_table.iter().filter(|(c, _)| (*c as u32) < world::GRID_CHUNKS && self.pack_on(st, *c) == need).map(|(c, _)| *c).collect();
        let Some(from) = self.stand(st.chunk, st.x as i32, st.z as i32, 192).map(|(i, j)| (st.chunk, i, j)) else { return Ok(()) };
        let mut lives = HashMap::new();
        let Some(&(c, i, j)) = self.path(st, &mut lives, from, (tc, tx, tz), &|c, _, _| via.contains(&c), &[], &[], true).as_ref().and_then(|p| p.last()) else { return Ok(()) };
        self.go(st, &Target::Near { chunk: c, x: (i as i32 * 16 - 0x800) as i16, z: (j as i32 * 16 - 0x800) as i16, reach: 16 }, None, tr)
    }

    fn go(&self, st: &mut Exact, to: &Target, want: Option<&dyn Fn(&Exact) -> bool>, tr: &mut Trace) -> Result<(), Block> {
        let (tc, tx, tz) = match *to {
            Target::Box { chunk, x, z, .. } | Target::Near { chunk, x, z, .. } => (chunk, x as i32, z as i32),
        };
        self.bring_pack(st, tc, tx, tz, tr)?;
        let mut shut: Vec<(u16, usize)> = Vec::new();
        let mut calm: Vec<(u16, usize)> = Vec::new();
        let mut blocker: Option<Block> = None;
        for _ in 0..24 {
            let mut lives: HashMap<u16, Live> = HashMap::new();
            // The record he is after, as it is now.
            let aim = match *to {
                Target::Box { chunk, x, z, half } => {
                    let lv = lives.entry(chunk).or_insert_with(|| self.live(st, chunk));
                    let Some(n) = lv.recs.iter().position(|r| r.at() == (x, z, half)) else { return Err(Block::Gone(format!("nothing fires at ({x}, {z}) on chunk {chunk} now (pack {}, he is on chunk {} with pack {})", lv.pack, st.chunk, st.pack))) };
                    Some(n)
                }
                Target::Near { .. } => None,
            };
            let hit = |c: u16, x: i32, z: i32| match *to {
                Target::Box { half, .. } => c == tc && (x - tx).abs() <= half && (z - tz).abs() <= half,
                Target::Near { reach, .. } => c == tc && (x - tx).pow(2) + (z - tz).pow(2) <= reach * reach,
            };
            // Standing in it already (a scene left him there, or there is no ground under him).
            let here = st.chunk == tc && hit(tc, st.x as i32, st.z as i32);
            let path = if here {
                Vec::new()
            } else {
                let Some((i, j)) = self.stand(st.chunk, st.x as i32, st.z as i32, 192) else { return Err(Block::Gone(format!("no ground under him at ({}, {}) on chunk {}", st.x, st.z, st.chunk))) };
                let from = (st.chunk, i, j);
                if st.chunk != tc && (st.chunk as u32 >= world::GRID_CHUNKS || tc as u32 >= world::GRID_CHUNKS) {
                    return Err(Block::Moved(format!("he is on chunk {}, not {tc}", st.chunk)));
                }
                match self.path(st, &mut lives, from, (tc, tx, tz), &hit, &shut, &calm, true) {
                    Some(p) => p,
                    None => {
                        if let Some(mut b) = blocker {
                            if let Block::Scene { walls, own, page, .. } = &mut b {
                                for &(c, n) in &shut {
                                    let lv = lives.entry(c).or_insert_with(|| self.live(st, c));
                                    let (x, z, half) = lv.recs[n].at();
                                    if matches!(lv.recs[n], Rec::Scene { page: p, .. } if p == *page) { own.push((c, x, z, half)) } else { walls.push((c, x, z, half)) }
                                }
                            }
                            return Err(b);
                        }
                        // Through the people in the way: who are they, and would anything move them?
                        if let Some(p) = self.path(st, &mut lives, from, (tc, tx, tz), &hit, &shut, &calm, false) {
                            let (mut slots, mut free, mut fixed, mut pack) = (Vec::new(), Vec::new(), false, 0);
                            for &(c, i, j) in &p {
                                let lv = &lives[&c];
                                if lv.wall[j * L + i] != 0 {
                                    let a = &lv.actors[lv.wall[j * L + i] as usize - 1];
                                    if !slots.contains(&(c, a.slot)) {
                                        slots.push((c, a.slot));
                                        fixed |= a.free.is_empty();
                                        free.extend(&a.free);
                                        pack = lv.pack;
                                    }
                                }
                            }
                            if !slots.is_empty() {
                                return Err(Block::Actor { pack, slots, free: if fixed { Vec::new() } else { free } });
                            }
                        }
                        return Err(Block::Gone(format!("no way on foot from ({}, {}) on chunk {} to ({tx}, {tz}) on chunk {tc}", st.x, st.z, st.chunk)));
                    }
                }
            };
            // Along it, to the first box that fires.
            let mut fired = None;
            let mut walked = 0;
            for (k, &(c, i, j)) in path.iter().enumerate().skip(1) {
                walked = k;
                let (pc, pi, pj) = path[k - 1];
                tr.time.walked += if pc == c && pi != i && pj != j { DIAG } else { WALK };
                let (x, z) = ((i as i32 * 16 - 0x800) as i16, (j as i32 * 16 - 0x800) as i16);
                if c != st.chunk {
                    st.pack = self.pack_on(st, c);
                    st.seen.clone_from(&st.flags);
                }
                (st.chunk, st.x, st.z) = (c, x, z);
                tr.pts.push((c, x, z));
                let r = lives[&c].cover[j * L + i];
                if r != 0 && !calm.contains(&(c, r as usize - 1)) && !(c == tc && aim == Some(r as usize - 1)) && !hit(c, x as i32, z as i32) {
                    fired = Some((c, r as usize - 1));
                    break;
                }
                if hit(c, x as i32, z as i32) {
                    break;
                }
            }
            if self.trails.get() && walked > 0 {
                let line = self.pull(st, &mut lives, &path[..=walked]);
                tr.trail.push((0, line));
            }
            let Some((c, n)) = fired else {
                // There.
                if let Some(n) = aim {
                    let rec = lives[&tc].recs[n].clone();
                    match rec {
                        Rec::Door { to, tx, tz, x, z, .. } => {
                            tr.doors.push((st.chunk, x, z));
                    tr.time.doors += if to == st.chunk { T_DOOR_IN } else { T_DOOR };
                    tr.trail.push((1, vec![(st.chunk, x, z)]));
                            st.pack = self.pack_on(st, to);
                            (st.chunk, st.x, st.z) = (to, tx, tz);
                            st.seen.clone_from(&st.flags);
                        }
                        Rec::Set { flag, on, .. } => self.set(st, flag, on),
                        Rec::Scene { page, .. } => self.play(st, page, want, tr),
                    }
                    self.settle(st, tr);
                }
                return Ok(());
            };
            let rec = lives[&c].recs[n].clone();
            let was = st.clone();
            match rec {
                Rec::Door { to, tx, tz, x, z, .. } => {
                    tr.doors.push((st.chunk, x, z));
                    tr.time.doors += if to == st.chunk { T_DOOR_IN } else { T_DOOR };
                    tr.trail.push((1, vec![(st.chunk, x, z)]));
                    st.pack = self.pack_on(st, to);
                    (st.chunk, st.x, st.z) = (to, tx, tz);
                    st.seen.clone_from(&st.flags);
                    self.settle(st, tr);
                    return Err(Block::Moved(format!("the door at ({x}, {z}) on chunk {c} lies across the way")));
                }
                Rec::Set { flag, on, .. } => {
                    self.set(st, flag, on);
                    if *st == was {
                        calm.push((c, n));
                    }
                }
                Rec::Scene { page, pack, group, rung, .. } => {
                    self.play(st, page, None, tr);
                    if st.chunk == was.chunk && st.flags == was.flags && st.items == was.items {
                        // Nothing changed: it will fire each time. All its boxes are shut if it moved him, else harmless.
                        let same: Vec<(u16, usize)> = lives[&c].recs.iter().enumerate().filter(|(_, r)| matches!(r, Rec::Scene { page: p, .. } if *p == page)).map(|(m, _)| (c, m)).collect();
                        if (st.x, st.z) != (was.x, was.z) {
                            shut.extend(same);
                            blocker = Some(Block::Scene { pack, group, rung, page, walls: Vec::new(), own: Vec::new() });
                        } else {
                            calm.extend(same);
                        }
                    } else {
                        self.settle(st, tr);
                        if st.chunk != was.chunk && st.chunk != tc {
                            return Err(Block::Moved(format!("scene {} took him to chunk {}", self.pages[page].id, st.chunk)));
                        }
                        shut.clear();
                        calm.clear();
                        blocker = None;
                    }
                }
            }
        }
        Err(blocker.unwrap_or(Block::Gone("the way keeps changing".into())))
    }
}

/// A page's flow as a tree (`--page <id>`).
/// A scripted walk of the Knight's from its point (x, z): where the walk program he runs there leaves
/// him, and the door (of `doors`: x, z, half) whose box ended it. See [`Game::stroll`].
#[allow(clippy::too_many_arguments)]
fn stroll_on(geo: &Geo, t: &lt_core::scene::math::Tables, x: i16, z: i16, dir: u16, rest: &[u16], flag: &dyn Fn(u16) -> bool, doors: &[(i16, i16, i32)]) -> (i16, i16, Option<usize>) {
    let cell = |x: i32, z: i32| (((x + 0x800 + 8).div_euclid(16)).clamp(0, L as i32 - 1) as usize, ((z + 0x800 + 8).div_euclid(16)).clamp(0, L as i32 - 1) as usize);
    let (mut px, mut pz, mut speed, mut ang) = (x as i32, z as i32, 0i32, dir as i32);
    for &w in rest {
        let n = w & 0xFFF;
        match w >> 12 {
            8 => speed = n as u8 as i8 as i32,
            6 => speed = -(n as u8 as i8 as i32),
            1 => ang = (n as i32) << 9,
            2 if speed > 0 => {
                let (dx, dz) = t.polar(ang, if speed >= 12 { 12 } else { 6 });
                for _ in 0..n {
                    let (nx, nz) = (px + dx, pz + dz);
                    if !(-0x800..0x800).contains(&nx) || !(-0x800..0x800).contains(&nz) {
                        break;
                    }
                    let ((ci, cj), (ni, nj)) = (cell(px, pz), cell(nx, nz));
                    if (ci, cj) != (ni, nj) && geo.region[cj * L + ci] != NONE && (geo.region[nj * L + ni] == NONE || (geo.height[nj * L + ni] as i32 - geo.height[cj * L + ci] as i32).abs() > 0x20) {
                        continue;
                    }
                    (px, pz) = (nx, nz);
                    if let Some(k) = doors.iter().position(|d| (nx - d.0 as i32).abs() <= d.2 && (nz - d.1 as i32).abs() <= d.2) {
                        return (px as i16, pz as i16, Some(k));
                    }
                }
            }
            0 if n != 0 && flag(n) => {}
            0 | 4 | 7 | 0xB => break,
            _ => {}
        }
    }
    (px as i16, pz as i16, None)
}

/// Where a scripted walk leaves the Knight, for the search: [`Game::stroll`] with no walls or doors.
fn walk_end(x: i16, z: i16, dir: u16, rest: &[u16], flag: &dyn Fn(u16) -> bool) -> (i16, i16) {
    let (mut px, mut pz, mut speed, mut heading) = (x as f64, z as f64, 0i32, dir as f64);
    for &w in rest {
        let n = w & 0xFFF;
        match w >> 12 {
            8 => speed = n as u8 as i8 as i32,
            6 => speed = -(n as u8 as i8 as i32),
            1 => heading = (n as u32 * 512 % 4096) as f64,
            2 if speed > 0 => {
                let pace = if speed >= 12 { 12.0 } else { 6.0 };
                let a = heading * std::f64::consts::TAU / 4096.0;
                px += (a.sin() * pace).trunc() * n as f64;
                pz += (a.cos() * pace).trunc() * n as f64;
            }
            0 if n != 0 && flag(n) => {}
            0 | 4 | 7 | 0xB => break,
            _ => {}
        }
    }
    (px.round() as i16, pz.round() as i16)
}

fn show(flow: &[Step], depth: usize) {
    let pad = "  ".repeat(depth);
    for s in flow {
        match &s.node {
            Node::Branch { kind, value, question, yes, no, then, els } => {
                println!("{pad}IF {kind} 0x{value:X} {}{}", question.as_deref().map_or(String::new(), |q| format!("\"{}\" ", q.chars().take(40).collect::<String>())), yes.as_deref().zip(no.as_deref()).map_or(String::new(), |(y, n)| format!("[{y} / {n}]")));
                show(then, depth + 1);
                if !els.is_empty() {
                    println!("{pad}ELSE");
                    show(els, depth + 1);
                }
            }
            Node::Say { speaker, lines, .. } => println!("{pad}{}: \"{}\"{}", speaker.as_deref().unwrap_or("-"), lines.first().map_or(String::new(), |l| l.chars().take(50).collect()), if lines.len() > 1 { format!(" (+{})", lines.len() - 1) } else { String::new() }),
            Node::Stage { ops, .. } => println!("{pad}stage {}", ops.join(" ").chars().take(70).collect::<String>()),
            n => println!("{pad}{}", format!("{n:?}").chars().take(100).collect::<String>()),
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let why: Vec<String> = a.iter().position(|s| s == "--why").map(|i| a[i + 1..].iter().take_while(|s| !s.starts_with("--")).cloned().collect()).unwrap_or_default();
    let image = DiscImage::open(&a[1]).unwrap();
    let exe = PsxExe::from_disc(&image).unwrap();
    let table = FileTable::parse(&exe, image.sectors()).unwrap();
    let wd = WorldDisc { image: &image, table: &table, exe: &exe };

    // ── Packs, the story graph, names ──
    let bytes: Vec<(u16, Vec<u8>)> = (0..50).filter(|&p| p != PACK_ALIAS).filter_map(|p| Some((p, wd.file(&format!("npc/{p}")).ok()?))).collect();
    let parsed: Vec<NpcPack> = bytes.iter().map(|(_, b)| NpcPack::parse(b).unwrap()).collect();
    let ins: Vec<PackIn> = bytes.iter().zip(&parsed).map(|((index, b), p)| PackIn { index: *index, bytes: b, retail_actors: p.actors.len(), retail: None }).collect();
    let graph = story::build(&ins);
    let pack_at: HashMap<u16, usize> = bytes.iter().enumerate().map(|(k, (i, _))| (*i, k)).collect();
    let place_names = flags::places();
    let mut places: Vec<String> = Vec::new();
    let mut place_of: HashMap<u16, u16> = HashMap::new();
    for (index, _) in &bytes {
        let name = place_names.get(index).cloned().unwrap_or_else(|| format!("npc/{index}"));
        let id = places.iter().position(|p| *p == name).unwrap_or_else(|| {
            places.push(name.clone());
            places.len() - 1
        });
        place_of.insert(*index, id as u16);
    }
    let mut items: BTreeMap<u16, String> = BTreeMap::new();
    if let Ok(gd) = GameData::load(Source::new(&image, &exe, &table)) {
        for it in &gd.items.items {
            items.insert(it.id, it.name.clone());
        }
        for t in &gd.toys.roster {
            items.insert(1000 + t.row as u16, format!("{} (toy)", t.name));
        }
    }
    let fact_in = |pack: u16, f: u16| if f < 0x40 { Fact::Scratch(place_of[&pack], f) } else { Fact::Flag(f) };

    // ── Which pack a chunk loads (`Field_LookupChunkNpcBinId`): a pack's records count on a chunk
    //    the table gives it, or one the table doesn't list (the pack the Knight came with stays). ──
    let pack_table = world::pack_table_in(&exe, &wd.file("ovr/2").unwrap());
    let pack_ok = |pack: u16, chunk: u16| -> Option<Vec<Fact>> {
        let listed = pack_table.iter().find(|(c, _)| *c == chunk).map(|(_, p)| *p);
        let mut conds = Vec::new();
        match (listed, pack) {
            (None, _) => {}
            (Some(10), 39) | (Some(22), 21) => conds.push(Fact::Flag(0xE6)),
            (Some(22), 25) => conds.push(Fact::Flag(0xBA)),
            (Some(p), q) if p == q => {}
            _ => return None,
        }
        if chunk == 0xBC {
            conds.push(Fact::Flag(0xBA));
        }
        Some(conds)
    };

    // ── Doors: Tier-1 records, and the program's own proximity warps ──
    let mut doors: Vec<Door> = Vec::new();
    for ((index, b), pack) in bytes.iter().zip(&parsed) {
        for g in pack.triggers(b) {
            if g.chunk < 0 || !world::valid_chunk(g.chunk as u32) {
                continue;
            }
            let Some(base) = pack_ok(*index, g.chunk as u16) else { continue };
            for (ri, r) in g.rungs.iter().enumerate() {
                let dead: Vec<u16> = g.rungs[..ri].iter().map(|q| q.flag).collect();
                if dead.contains(&0) {
                    break;
                }
                for rec in &r.records {
                    let TriggerRecord::Door { x, z, to, tx, tz, .. } = *rec else { continue };
                    if !world::valid_chunk(to as u32) || to as u32 >= world::CHUNK_COUNT {
                        continue;
                    }
                    let mut conds = base.clone();
                    if r.flag != 0 {
                        conds.push(fact_in(*index, r.flag));
                    }
                    doors.push(Door { pack: *index, chunk: g.chunk as u16, x, z, to, tx, tz, kind: "door", from: Vec::new(), arrive: None, conds, dead: dead.clone() });
                }
            }
        }
    }
    for chunk in [0x50u16, 0x141, 0xBB, 0xBC] {
        for h in trigger::hotspots(&exe, chunk as u32) {
            if let Hotspot::Warp { x, z, to, tx, tz, .. } = h {
                doors.push(Door { pack: 0xFFFF, chunk, x, z, to, tx, tz, kind: "hotspot", from: Vec::new(), arrive: None, conds: Vec::new(), dead: Vec::new() });
            }
        }
    }

    // The Warp Gates: the key, used from the menu on a gate's square, takes the program's warp record
    // 1–7 (`Field_GetSpecialTransitionIndex` in OVR02 picks it by chunk and square).
    for (n, &(chunk, x, z)) in [(382u16, -1216i16, 912i16), (390, 1344, 1584), (498, -64, 496), (500, 496, 64), (501, -64, 496), (508, -64, 496), (509, -64, 496)].iter().enumerate() {
        let Ok(w) = exe.slice(exe.va(0x801B_7208) + (n as u32 + 1) * 10, 10) else { continue };
        let h = |o: usize| u16::from_le_bytes([w[o], w[o + 1]]);
        let (to, tx, tz) = (h(2), h(4) as i16, h(6) as i16);
        if world::valid_chunk(to as u32) && (to as u32) < world::CHUNK_COUNT {
            if a.iter().any(|s| s == "--gates") {
                println!("warp gate {}: chunk {chunk} ({x}, {z}) → chunk {to} ({tx}, {tz})", n + 1);
            }
            doors.push(Door { pack: 0xFFFF, chunk, x, z, to, tx, tz, kind: "key", from: Vec::new(), arrive: None, conds: vec![Fact::Item(KEY)], dead: Vec::new() });
        }
    }

    // ── Every spot that wakes a scene: (pack, record) → (chunk, x, z, rung flag) ──
    let mut wakes: HashMap<(u16, u32), Vec<(u16, i16, i16, u16, Vec<u16>)>> = HashMap::new();
    for ((index, b), pack) in bytes.iter().zip(&parsed) {
        for g in pack.triggers(b) {
            if g.chunk < 0 || g.chunk as u32 >= world::CHUNK_COUNT || !world::valid_chunk(g.chunk as u32) {
                continue;
            }
            for (ri, r) in g.rungs.iter().enumerate() {
                let dead: Vec<u16> = g.rungs[..ri].iter().map(|q| q.flag).collect();
                if dead.contains(&0) {
                    break;
                }
                for rec in &r.records {
                    if let TriggerRecord::Talk { actor, x, z, .. } = *rec {
                        if let Some(record) = lt_core::edit::scene::record_of(&pack.actors, actor) {
                            wakes.entry((*index, record as u32)).or_default().push((g.chunk as u16, x, z, r.flag, dead.clone()));
                        }
                    }
                }
            }
        }
    }

    // ── Pages: where each can start, and what each lane does ──
    let mut infos: Vec<PageInfo> = Vec::new();
    for pg in &graph.pages {
        let mut info = PageInfo { spots: Vec::new(), effects: Vec::new() };
        let live = !pg.removed && world::valid_chunk(pg.chunk as u32) && (pg.chunk as u32) < world::CHUNK_COUNT;
        if let (true, Some(base)) = (live, pack_ok(pg.pack, pg.chunk)) {
            let with = |f: u16| {
                let mut c = base.clone();
                if f != 0 {
                    c.push(if f >= 1000 { Fact::Item(f - 1000) } else { fact_in(pg.pack, f) });
                }
                c
            };
            match (&pg.start, pg.slot) {
                // Every record that wakes the scene, not only the one the catalogue names.
                (Start::WalkIn { .. }, Some(slot)) => {
                    for (chunk, x, z, flag, dead) in wakes.get(&(pg.pack, slot)).map_or(&[][..], Vec::as_slice) {
                        let (chunk, x, z, flag) = (*chunk, *x, *z, *flag);
                        if let Some(base) = pack_ok(pg.pack, chunk) {
                            let mut conds = base;
                            if flag != 0 {
                                conds.push(fact_in(pg.pack, flag));
                            }
                            info.spots.push(Spot { half: BOX, chunk, x, z, areas: Vec::new(), conds, dead: dead.clone() });
                        }
                    }
                }
                (Start::WalkIn { x, z, flag }, _) => info.spots.push(Spot { half: BOX, chunk: pg.chunk, x: *x, z: *z, areas: Vec::new(), conds: with(*flag), dead: Vec::new() }),
                (Start::Step { x, z, rung, .. }, _) => info.spots.push(Spot { half: BOX, chunk: pg.chunk, x: *x, z: *z, areas: Vec::new(), conds: with(*rung), dead: Vec::new() }),
                _ => {}
            }
            // Where its actor stands, the player can talk to it (a scene's actor too).
            if let Some(slot) = pg.slot {
                let k = pack_at[&pg.pack];
                let home = (parsed[k].actors[slot as usize].b & 0xFFFF) as u16;
                let half = if pg.kind == PageKind::Spot { SPOT } else { TALK };
                if let (true, Some(base)) = ((home as u32) < world::CHUNK_COUNT && world::valid_chunk(home as u32), pack_ok(pg.pack, home)) {
                    let ladder = parsed[k].placement(&bytes[k].1, slot as usize);
                    for (bi, br) in ladder.iter().enumerate() {
                        let dead: Vec<u16> = ladder[..bi].iter().map(|q| q.cond).collect();
                        if dead.contains(&0) {
                            break;
                        }
                        if let Outcome::Place { x, z, .. } = br.outcome {
                            if br.cond < flags::count() || br.cond >= 1000 {
                                let mut conds = base.clone();
                                if br.cond != 0 {
                                    conds.push(if br.cond >= 1000 { Fact::Item(br.cond - 1000) } else { fact_in(pg.pack, br.cond) });
                                }
                                info.spots.push(Spot { half, chunk: home, x, z, areas: Vec::new(), conds, dead });
                            }
                        }
                    }
                }
            }
            effects(&pg.flow, place_of[&pg.pack], &mut Vec::new(), &mut Vec::new(), pg.pack, &mut None, &mut info.effects);
        }
        infos.push(info);
    }

    // ── Geometry: every chunk's standing regions, joined into areas ──
    let mut entries: Vec<Vec<(i16, i16)>> = vec![Vec::new(); world::CHUNK_COUNT as usize];
    entries[START.0 as usize].push((START.1, START.2));
    for d in &doors {
        entries[d.to as usize].push((d.tx, d.tz));
    }
    for i in &infos {
        for e in &i.effects {
            match e.does {
                Does::Warp { chunk, x, z, .. } if (chunk as u32) < world::CHUNK_COUNT => entries[chunk as usize].push((x, z)),
                Does::Walk { x, z, dir, ref rest, .. } => {
                    let end = walk_end(x, z, dir, rest, &|_| true);
                    for s in &i.spots {
                        entries[s.chunk as usize].push((x, z));
                        entries[s.chunk as usize].push(end);
                    }
                }
                _ => {}
            }
        }
    }
    let geos: Vec<Geo> = (0..world::CHUNK_COUNT).map(|id| Geo::of(id, &wd.chunk(id).unwrap(), &entries[id as usize])).collect();
    let mut base = vec![0u32; geos.len() + 1];
    for (k, g) in geos.iter().enumerate() {
        base[k + 1] = base[k] + g.regions;
    }
    let mut uf = Uf((0..base[geos.len()]).collect());
    let step_ok = |a: i16, b: i16| (a as i32 - b as i32).abs() <= 0x20;
    for id in 0..world::GRID_CHUNKS {
        let (gx, gy) = world::grid_cell(id).unwrap();
        let at = |x: u32, y: u32| world::chunk_at(x % world::GRID_W, y % world::GRID_H).unwrap();
        let (ga, east) = (&geos[id as usize], at(gx + 2, gy));
        let gb = &geos[east as usize];
        for j in 0..L {
            let (pa, pb) = (j * L + L - 1, j * L);
            if ga.region[pa] != NONE && gb.region[pb] != NONE && step_ok(ga.height[pa], gb.height[pb]) {
                uf.join(base[id as usize] + ga.region[pa] as u32, base[east as usize] + gb.region[pb] as u32);
            }
        }
        // Row j = 0 (z = −2048) meets the row below's j = 255: the west half its west brick, the east half its east one.
        for i in 0..L {
            let below = if i < L / 2 { at(gx + world::GRID_W - 1, gy + 1) } else { at(gx + 1, gy + 1) };
            let gb = &geos[below as usize];
            let (pa, pb) = (i, (L - 1) * L + (i + L / 2) % L);
            if ga.region[pa] != NONE && gb.region[pb] != NONE && step_ok(ga.height[pa], gb.height[pb]) {
                uf.join(base[id as usize] + ga.region[pa] as u32, base[below as usize] + gb.region[pb] as u32);
            }
        }
    }
    let mut area = |chunk: u16, r: u16| uf.find(base[chunk as usize] + r as u32);
    let mut area_chunk: HashMap<u32, u16> = HashMap::new();
    for (k, g) in geos.iter().enumerate() {
        for r in 0..g.regions {
            area_chunk.entry(area(k as u16, r as u16)).or_insert(k as u16);
        }
    }
    for d in &mut doors {
        let half = half_of(d.kind);
        d.from = geos[d.chunk as usize].near(d.x as i32, d.z as i32, half).into_iter().map(|r| area(d.chunk, r)).collect();
        d.arrive = geos[d.to as usize].arrive(d.tx as i32, d.tz as i32, 64).map(|r| area(d.to, r));
    }
    // Any door of a chunk may end a scripted walk there (the search doesn't know which are live).
    let mut door_on: HashMap<u16, Vec<(i16, i16, u16, i16, i16)>> = HashMap::new();
    for d in doors.iter().filter(|d| d.kind == "door") {
        door_on.entry(d.chunk).or_default().push((d.x, d.z, d.to, d.tx, d.tz));
    }
    let tables = lt_core::scene::math::Tables::from_exe(&exe).expect("the EXE's tables");
    for info in &mut infos {
        for s in &mut info.spots {
            s.areas = geos[s.chunk as usize].near(s.x as i32, s.z as i32, s.half).into_iter().map(|r| area(s.chunk, r)).collect();
            s.areas.sort_unstable();
            s.areas.dedup();
        }
        let on: BTreeSet<u16> = info.spots.iter().map(|s| s.chunk).collect();
        for e in &mut info.effects {
            match &mut e.does {
                // A scene may put him on a bed or a deck: the nearest ground, a little further out.
                Does::Warp { chunk, x, z, area: at } if (*chunk as u32) < world::CHUNK_COUNT => *at = geos[*chunk as usize].arrive(*x as i32, *z as i32, 192).map(|r| area(*chunk, r)),
                Does::Walk { x, z, dir, rest, areas } => {
                    *areas = on
                        .iter()
                        .filter_map(|&c| {
                            let none = Vec::new();
                            let on_c = door_on.get(&c).unwrap_or(&none);
                            let boxes: Vec<(i16, i16, i32)> = on_c.iter().map(|d| (d.0, d.1, BOX)).collect();
                            let (ex, ez, hit) = stroll_on(&geos[c as usize], &tables, *x, *z, *dir, rest, &|_| true, &boxes);
                            let (ec, ex, ez, within) = match hit {
                                Some(k) => (on_c[k].2, on_c[k].3, on_c[k].4, 192),
                                None => (c, ex, ez, 64),
                            };
                            Some((c, area(ec, geos[ec as usize].arrive(ex as i32, ez as i32, within)?), ec, ex, ez))
                        })
                        .collect()
                }
                _ => {}
            }
        }
    }
    // ── The sea: water cells joined across the overworld, and the docks that reach them ──
    // (research 03 §2: a dock is attribute 6, 0x21 or 0xC7–0xEF; riding, only −1 cells pass.)
    const C: usize = 128;
    let grid = world::GRID_CHUNKS as usize;
    let cells: Vec<(Vec<i16>, Vec<u8>)> = (0..grid as u32).map(|id| { let c = wd.chunk(id).unwrap(); (world::heightmap(&c), world::attributes(&c)) }).collect();
    let mut sea = Uf((0..(grid * C * C) as u32).collect());
    let wet = |id: usize, x: usize, z: usize| cells[id].0[z * C + x] == -1;
    for id in 0..grid {
        let (gx, gy) = world::grid_cell(id as u32).unwrap();
        let at = |x: u32, y: u32| world::chunk_at(x % world::GRID_W, y % world::GRID_H).unwrap() as usize;
        let east = at(gx + 2, gy);
        for z in 0..C {
            for x in 0..C {
                if !wet(id, x, z) {
                    continue;
                }
                let me = (id * C * C + z * C + x) as u32;
                if x + 1 < C && wet(id, x + 1, z) {
                    sea.join(me, me + 1);
                }
                if z + 1 < C && wet(id, x, z + 1) {
                    sea.join(me, me + C as u32);
                }
                if x == C - 1 && wet(east, 0, z) {
                    sea.join(me, (east * C * C + z * C) as u32);
                }
                if z == 0 {
                    let below = if x < C / 2 { at(gx + world::GRID_W - 1, gy + 1) } else { at(gx + 1, gy + 1) };
                    let bx = (x + C / 2) % C;
                    if wet(below, bx, C - 1) {
                        sea.join(me, (below * C * C + (C - 1) * C + bx) as u32);
                    }
                }
            }
        }
    }
    // (land area, sea) pairs: a dock cell with ground within a cell of it and water within a cell.
    let mut docks: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut dock_at: BTreeMap<(u32, u32), (u16, i16, i16)> = BTreeMap::new();
    let mut dock_cells = 0;
    for id in 0..grid {
        for z in 0..C {
            for x in 0..C {
                if !matches!(cells[id].1[z * C + x], 6 | 0x21 | 0xC7..=0xEF) {
                    continue;
                }
                dock_cells += 1;
                let (wx, wz) = (-2048 + 32 * x as i32 + 16, -2048 + 32 * z as i32 + 16);
                let land: Vec<u32> = geos[id].near(wx, wz, 48).into_iter().map(|r| area(id as u16, r)).collect();
                for dz in -2i32..=2 {
                    for dx in -2i32..=2 {
                        let (nx, nz) = (x as i32 + dx, z as i32 + dz);
                        if nx >= 0 && nz >= 0 && (nx as usize) < C && (nz as usize) < C && wet(id, nx as usize, nz as usize) {
                            let w = sea.find((id * C * C + nz as usize * C + nx as usize) as u32);
                            docks.extend(land.iter().map(|&l| (l, w)));
                            for &l in &land {
                                dock_at.entry((l, w)).or_insert((id as u16, wx as i16, wz as i16));
                            }
                        }
                    }
                }
            }
        }
    }
    let seas: BTreeSet<u32> = docks.iter().map(|d| d.1).collect();
    println!("{dock_cells} dock cells: {} landings on {} seas", docks.len(), seas.len());
    let mut overworld: BTreeSet<u32> = (0..grid).flat_map(|id| (0..geos[id].regions).map(move |r| (id, r))).map(|(id, r)| area(id as u16, r as u16)).collect();

    // A scene may warp him to a point with no ground (a stage for the next scene): a point area of
    // its own, from which what fires at that very point can start.
    let mut points: BTreeMap<(u16, i16, i16), u32> = BTreeMap::new();
    let mut next = base[geos.len()];
    for info in &mut infos {
        for e in &mut info.effects {
            if let Does::Warp { chunk, x, z, area: at @ None } = &mut e.does {
                if (*chunk as u32) < world::CHUNK_COUNT && world::valid_chunk(*chunk as u32) {
                    *at = Some(*points.entry((*chunk, *x, *z)).or_insert_with(|| {
                        next += 1;
                        next - 1
                    }));
                }
            }
        }
    }
    for (&(chunk, x, z), &id) in &points {
        area_chunk.insert(id, chunk);
        let at = |sx: i16, sz: i16, half: i32| (sx as i32 - x as i32).abs() <= half && (sz as i32 - z as i32).abs() <= half;
        for sp in infos.iter_mut().flat_map(|i| &mut i.spots).filter(|sp| sp.chunk == chunk && at(sp.x, sp.z, sp.half)) {
            sp.areas.push(id);
        }
        for d in doors.iter_mut().filter(|d| d.chunk == chunk && at(d.x, d.z, BOX)) {
            d.from.push(id);
        }
    }
    // A chunk's regions as a picture, 64 × 64 (each letter 64 units; north up).
    if let Some(c) = a.iter().position(|s| s == "--map").and_then(|i| a.get(i + 1)).and_then(|c| c.parse::<usize>().ok()) {
        let g = &geos[c];
        for row in 0..64 {
            let line: String = (0..64)
                .map(|col| {
                    let mut r = NONE;
                    for j in 0..4 {
                        for i in 0..4 {
                            let v = g.region[(row * 4 + j) * L + col * 4 + i];
                            if v != NONE {
                                r = v;
                            }
                        }
                    }
                    if r == NONE { '.' } else { (b'a' + (r % 26) as u8) as char }
                })
                .collect();
            println!("{:5} {line}", -2048 + row as i32 * 64);
        }
        println!("entries: {:?}", entries[c]);
    }
    let names = Names { flags: flags::meanings(), items, places, area_chunk };
    // ── A chunk as the game sets it up (`--look <chunk>`), and everything that reads a flag (`--reads <hex>`) ──
    {
        let page_of = |pack: u16, slot: u32| graph.pages.iter().find(|p| p.pack == pack && p.slot == Some(slot));
        let say = |p: &story::Page| format!("{} {:?} \"{}\" tests {:X?} sets {:X?} clears {:X?}", p.id, p.kind, p.line.as_deref().unwrap_or("").chars().take(44).collect::<String>(), p.tests, p.sets, p.clears);
        let fl = |pack: u16, f: u16| if f == 0 { "always".to_string() } else if f >= 1000 { format!("item {}", f - 1000) } else { names.fact(&fact_in(pack, f)) };
        let rec = |index: u16, pack: &NpcPack, r: &TriggerRecord| match *r {
            TriggerRecord::Door { x, z, to, tx, tz, .. } => format!("door ({x}, {z}) → chunk {to} ({tx}, {tz})"),
            TriggerRecord::Set { x, z, flag, .. } => format!("set 0x{flag:03X} at ({x}, {z})"),
            TriggerRecord::Clear { x, z, flag, .. } => format!("clear 0x{flag:03X} at ({x}, {z})"),
            TriggerRecord::Talk { x, z, actor, .. } => format!("scene at ({x}, {z}) actor {actor}: {}", lt_core::edit::scene::record_of(&pack.actors, actor).and_then(|s| page_of(index, s as u32)).map_or("?".into(), say)),
            TriggerRecord::Other { x, z, typ, arg, .. } => format!("type {typ} arg {arg} at ({x}, {z})"),
        };
        let opt = |name: &str| -> Vec<String> { a.iter().position(|s| s == name).map(|i| a[i + 1..].iter().take_while(|s| !s.starts_with("--")).cloned().collect()).unwrap_or_default() };
        for c in opt("--look").iter().map(|c| c.parse::<u16>().unwrap()) {
            println!("── chunk {c} (table pack {:?}) ──", pack_table.iter().find(|(k, _)| *k == c).map(|(_, p)| *p));
            for ((index, b), pack) in bytes.iter().zip(&parsed) {
                let Some(base) = pack_ok(*index, c) else { continue };
                for g in pack.triggers(b).iter().filter(|g| g.chunk == c as i16) {
                    println!("npc/{index} table {} (pack needs {:?})", g.pass, base.iter().map(|f| names.fact(f)).collect::<Vec<_>>());
                    for (k, r) in g.rungs.iter().enumerate() {
                        println!("  rung {k}: {}", fl(*index, r.flag));
                        for q in &r.records {
                            println!("      {}", rec(*index, pack, q));
                        }
                    }
                }
                for (slot, act) in pack.actors.iter().enumerate().filter(|(slot, act)| (act.b & 0xFFFF) as u16 == c || (*slot < 2 && pack.triggers(b).iter().any(|g| g.chunk == c as i16))) {
                    println!("  npc/{index} actor {slot} size {} kind {:02X} model {:02X} script {:X} {:02X?}: {}", act.d & 0xFF, (act.d >> 8) & 0xFF, (act.b >> 16) & 0xFF, act.script, b.get((pack.d + act.script) as usize..(pack.d + act.script) as usize + 12).unwrap_or(&[]), page_of(*index, slot as u32).map_or("no page".into(), say));
                    for br in pack.placement(b, slot) {
                        println!("      {} → {:?}", fl(*index, br.cond), br.outcome);
                    }
                }
            }
        }
        for id in opt("--page") {
            for p in graph.pages.iter().filter(|p| p.id == id) {
                println!("── page {} chunk {} {} start {:?} ──", say(p), p.chunk, p.place, p.start);
                show(&p.flow, 1);
            }
        }
        for f in opt("--reads").iter().map(|f| u16::from_str_radix(f.trim_start_matches("0x"), 16).unwrap()) {
            println!("── who reads 0x{f:03X} {} ──", names.flags.get(&(f, None)).map_or("", |m| m.name.as_str()));
            for ((index, b), pack) in bytes.iter().zip(&parsed) {
                for g in pack.triggers(b) {
                    for (k, r) in g.rungs.iter().enumerate().filter(|(_, r)| r.flag == f) {
                        println!("  npc/{index} chunk {} rung {k} of {}:", g.chunk, g.rungs.len());
                        for q in &r.records {
                            println!("      {}", rec(*index, pack, q));
                        }
                    }
                }
                for (slot, act) in pack.actors.iter().enumerate() {
                    for br in pack.placement(b, slot).iter().filter(|br| br.cond == f) {
                        println!("  npc/{index} actor {slot} (chunk {}, size {}) → {:?}: {}", act.b & 0xFFFF, act.d & 0xFF, br.outcome, page_of(*index, slot as u32).map_or("no page".into(), say));
                    }
                }
            }
            for p in graph.pages.iter().filter(|p| p.tests.contains(&f) || p.sets.contains(&f) || p.clears.contains(&f)) {
                println!("  page chunk {} {}: {}", p.chunk, p.place, say(p));
            }
        }
    }
    let unreached_doors = doors.iter().filter(|d| d.from.is_empty() || d.arrive.is_none()).count();
    let unplaced = graph.pages.iter().zip(&infos).filter(|(p, i)| !p.removed && p.kind != PageKind::Spot && i.spots.iter().all(|s| s.areas.is_empty())).count();
    println!("{} pages, {} doors ({} with no ground at one end), {} areas; {} story pages with no spot on ground", graph.pages.len(), doors.len(), unreached_doors, names.area_chunk.len(), unplaced);

    // ── The game itself, to try the search's legs on ──
    let mut area_tab: Vec<Vec<u32>> = Vec::new();
    for (c, g) in geos.iter().enumerate() {
        area_tab.push((0..g.regions).map(|r| area(c as u16, r as u16)).collect());
    }
    let game = Game {
        parsed: &parsed,
        pack_at: &pack_at,
        groups: bytes.iter().zip(&parsed).map(|((_, b), p)| p.triggers(b)).collect(),
        ladders: bytes.iter().zip(&parsed).map(|((_, b), p)| (0..p.actors.len()).map(|slot| p.placement(b, slot)).collect()).collect(),
        page_of: graph.pages.iter().enumerate().filter_map(|(i, p)| Some(((p.pack, p.slot?), i))).collect(),
        pages: &graph.pages,
        geos: &geos,
        pack_table: &pack_table,
        hot: doors.iter().filter(|d| d.kind == "hotspot").map(|d| (d.chunk, Rec::Door { x: d.x, z: d.z, half: HOTSPOT, to: d.to, tx: d.tx, tz: d.tz })).collect(),
        trails: Default::default(),
        keyed: doors.iter().filter(|d| d.kind == "key").map(|d| (d.chunk, Rec::Door { x: d.x, z: d.z, half: GATE, to: d.to, tx: d.tx, tz: d.tz })).collect(),
        radius2: tables.radius2.map(|r| r as i32),
        ds: bytes.iter().zip(&parsed).map(|((_, b), p)| p.d_block(b)).collect(),
        tables: &tables,
    };
    println!("people block within √{:?} of them", game.radius2);
    // What playing it found: an area someone or something cuts in two while it stands there. The far
    // side becomes an area of its own, with a way through ("pass") that opens with a gate.
    #[derive(Clone)]
    struct Split {
        of: u32,
        new: u32,
        set: Flood,
    }
    let splits: std::cell::RefCell<Vec<Split>> = Default::default();
    let area_cell = |chunk: u16, i: usize, j: usize| -> u32 {
        let mut a = area_tab[chunk as usize][geos[chunk as usize].region[j * L + i] as usize];
        for sp in splits.borrow().iter() {
            if sp.of == a && sp.set.get(&chunk).is_some_and(|v| v[(j * L + i) >> 6] >> ((j * L + i) & 63) & 1 != 0) {
                a = sp.new;
            }
        }
        a
    };
    let area_at = |chunk: u16, x: i16, z: i16| -> Option<u32> { game.stand(chunk, x as i32, z as i32, 192).map(|(i, j)| area_cell(chunk, i, j)).or_else(|| points.get(&(chunk, x, z)).copied()) };
    // Any standing point of a box, or the point he would stand on at (x, z), in a flood.
    let box_in = |set: &Flood, chunk: u16, x: i16, z: i16, half: i32| -> bool {
        let Some(v) = set.get(&chunk) else { return false };
        let (x, z) = (x as i32, z as i32);
        if x + half < -0x800 || x - half > 0x7FF || z + half < -0x800 || z - half > 0x7FF {
            return false;
        }
        let lo = |v: i32| ((v - half + 0x800 + 15).div_euclid(16)).clamp(0, L as i32 - 1) as usize;
        let hi = |v: i32| ((v + half + 0x800).div_euclid(16)).clamp(0, L as i32 - 1) as usize;
        (lo(z)..=hi(z)).any(|j| (lo(x)..=hi(x)).any(|i| v[(j * L + i) >> 6] >> ((j * L + i) & 63) & 1 != 0))
    };
    let pt_in = |set: &Flood, chunk: u16, x: i16, z: i16, within: i32| -> bool { game.stand(chunk, x as i32, z as i32, within).is_some_and(|(i, j)| set.get(&chunk).is_some_and(|v| v[(j * L + i) >> 6] >> ((j * L + i) & 63) & 1 != 0)) };
    let mut gates: Vec<Vec<Fact>> = Vec::new();
    let mut carry;
    let holds = |e: &Exact, f: &Fact| match *f {
        Fact::Flag(n) | Fact::Scratch(_, n) => e.flags.get(n as usize).copied().unwrap_or(false),
        Fact::Item(i) => e.items.contains(&i),
        Fact::Area(a) => area_at(e.chunk, e.x, e.z) == Some(a),
        Fact::Goal => e.goal,
        Fact::Gate(_) => false,
    };
    #[derive(Serialize, Clone)]
    #[serde(rename_all = "camelCase")]
    struct Hop {
        kind: &'static str,
        chunk: u16,
        x: i16,
        z: i16,
        /// The door of the search it is, and where a ride lands.
        #[serde(skip)]
        door: Option<usize>,
        #[serde(skip)]
        to: Option<(u16, i16, i16)>,
        /// A page that moves him, taken as a door: its page and spot, and the area it leaves him in.
        #[serde(skip)]
        page: Option<(usize, usize)>,
        #[serde(skip)]
        land: Option<u32>,
    }
    #[derive(Serialize, Clone)]
    #[serde(rename_all = "camelCase")]
    struct Leg {
        n: usize,
        page: String,
        kind: PageKind,
        place: String,
        chunk: u16,
        x: i16,
        z: i16,
        line: String,
        gives: Vec<String>,
        battles: Vec<u16>,
        /// The story flag that says this leg is behind him.
        done: Option<u16>,
        /// A scratch flag it sets, when no story flag marks it (wiped when he leaves the place).
        scratch: Option<u16>,
        /// A gate the search took on trust: a scratch flag from another place.
        carried: bool,
        /// What the search took the page to wait for: flags (story and scratch, by number) and items.
        need_flags: Vec<u16>,
        need_items: Vec<u16>,
        /// The doors (and rides) from the leg before to this one.
        hops: Vec<Hop>,
        /// The scenes that fired on the way (the game's doing, not his).
        also: Vec<String>,
        /// The line he walks, door to door: (chunk, x, z) at each turn.
        path: Vec<(u16, i16, i16)>,
        /// The line to follow to it: (0, a stretch on foot, turn by turn), (1, a door), (2, the spot of a
        /// page that moves him), (3, a dock to ride from).
        trail: Vec<(u8, Vec<(u16, i16, i16)>)>,
        /// Played in the simulator, trigger by trigger. False: only the search's word for it.
        verified: bool,
        /// On the way to this page the game took him somewhere else: the stop is that, not the page.
        moved: bool,
        /// What the way to it and the stop itself take, by the clock.
        time: Time,
        /// The door or page he was making for when it did (none: the stop's own spot).
        #[serde(skip)]
        aim: Option<Hop>,
        #[serde(skip)]
        from: u32,
        #[serde(skip)]
        stamp: u32,
        #[serde(skip)]
        ends: Option<u32>,
        #[serde(skip)]
        page_ix: usize,
        #[serde(skip)]
        spot_ix: usize,
        #[serde(skip)]
        effect_ix: usize,
        #[serde(skip)]
        wants: Vec<Fact>,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum Tgt {
        Door(usize),
        Spot(usize, usize),
        Effect(usize, usize),
        /// A flight to the point (chunk, x, z), in a list played again.
        Fly(u16, i16, i16),
    }
    // The turns of a walked line.
    let thin = |pts: &[(u16, i16, i16)]| -> Vec<(u16, i16, i16)> {
        let mut out: Vec<(u16, i16, i16)> = Vec::new();
        for (k, &p) in pts.iter().enumerate() {
            let turn = match (k.checked_sub(1).map(|q| pts[q]), pts.get(k + 1)) {
                (Some(a), Some(&b)) => a.0 != p.0 || b.0 != p.0 || (p.1 - a.1, p.2 - a.2) != (b.1 - p.1, b.2 - p.2),
                _ => true,
            };
            if turn {
                out.push(p);
            }
        }
        out
    };
    let list = |legs: &[Leg]| {
        for l in legs {
            let b = if l.battles.is_empty() { String::new() } else { format!(" · battle {}", l.battles.iter().map(|b| format!("0x{b:X}")).collect::<Vec<_>>().join(", ")) };
            let way: Vec<String> = l.hops.iter().map(|h| format!("{}@{}", h.kind, h.chunk)).collect();
            let also = if l.also.is_empty() { String::new() } else { format!("\n       on the way: {}", l.also.join(", ")) };
            println!("{:3}. {:<8} {:<7?} {:<22} chunk {:3} ({:5},{:5})  {}{}{}\n       via {}{also}\n       → {}", l.n, l.page, l.kind, l.place.chars().take(22).collect::<String>(), l.chunk, l.x, l.z, l.line, b, if l.carried { " · CARRIED" } else { "" }, way.join(" "), format!("{}  [{}]", l.gives.join("; "), clock(l.time.all())));
        }
    };
    let relaxed_only = a.iter().any(|s| s == "--relaxed");
    let quiet = a.iter().any(|s| s == "--quiet");
    let toys = a.iter().any(|s| s == "toys");
    let mut st = Exact { flags: vec![false; 512], items: BTreeSet::new(), chunk: START.0, x: START.1, z: START.2, pack: 0, goal: false, seen: vec![false; 512] };
    for &f in flags::NEW_GAME.iter() {
        st.flags[f as usize] = true;
    }
    st.pack = game.pack_on(&st, START.0);
    let mut route: Vec<Leg> = Vec::new();
    {
        // The scene he wakes up in.
        let (new, mut tr) = (st.clone(), Trace::default());
        game.settle(&mut st, &mut tr);
        if let Some(&p) = tr.scenes.first() {
            let pg = &graph.pages[p];
            let first = |lo: usize, hi: usize| (lo..hi).find(|&n| st.flags[n] && !new.flags[n]).map(|n| n as u16);
            let tr_time = tr.time;
            route.push(Leg { n: 1, page: pg.id.clone(), kind: pg.kind, place: pg.place.clone(), chunk: START.0, x: START.1, z: START.2, line: pg.line.clone().unwrap_or_default().chars().take(60).collect(), gives: Vec::new(), battles: tr.battles.clone(), done: first(0x40, 0xF0), scratch: first(1, 0x40), carried: false, need_flags: Vec::new(), need_items: Vec::new(), hops: Vec::new(), also: Vec::new(), path: Vec::new(), trail: Vec::new(), verified: true, moved: false, time: tr_time, aim: None, from: 0, stamp: 0, ends: None, page_ix: p, spot_ix: 0, effect_ix: 0, wants: Vec::new() });
        }
    }
    // A state to plan from, for looking at one part of the game: --from chunk x z [--flags hex…] [--items n…]
    if let Some(i) = a.iter().position(|s| s == "--from") {
        let n: Vec<i32> = a[i + 1..].iter().take(3).map(|s| s.parse().expect("--from chunk x z")).collect();
        let list = |key: &str| a.iter().position(|s| s == key).map(|i| a[i + 1..].iter().take_while(|s| !s.starts_with("--")).cloned().collect::<Vec<_>>()).unwrap_or_default();
        st.flags.fill(false);
        for f in list("--flags") {
            st.flags[usize::from_str_radix(&f, 16).expect("a flag in hex")] = true;
        }
        st.items = list("--items").iter().map(|s| s.parse().expect("an item id")).collect();
        (st.chunk, st.x, st.z) = (n[0] as u16, n[1] as i16, n[2] as i16);
        st.pack = game.pack_land(&st, st.chunk);
        st.seen = st.flags.clone();
        route.clear();
    }
    if a.iter().any(|s| s == "--walks") {
        fn each(flow: &[Step], f: &mut dyn FnMut(&Node)) {
            for s in flow {
                f(&s.node);
                if let Node::Branch { then, els, .. } = &s.node {
                    each(then, f);
                    each(els, f);
                }
            }
        }
        for p in &graph.pages {
            each(&p.flow, &mut |n| {
                if let Node::Walk { baby, x, z, dir, rest } = n {
                    if !rest.is_empty() {
                        let end = walk_end(*x, *z, *dir, rest, &|_| true);
                        println!("{} {} ({x}, {z}) facing {dir:03X}: {} → {end:?}", p.id, if *baby { "baby" } else { "knight" }, rest.iter().map(|w| format!("{w:04X}")).collect::<Vec<_>>().join(" "));
                    }
                }
            });
        }
        return;
    }
    if let Some(i) = a.iter().position(|s| s == "--walk") {
        let n: Vec<i32> = a[i + 1..].iter().take(6).map(|v| v.parse().unwrap()).collect();
        let mut w = st.clone();
        for f in a.iter().position(|s| s == "--set").map(|i| a[i + 1..].iter().take_while(|s| !s.starts_with("--")).collect::<Vec<_>>()).unwrap_or_default() {
            w.flags[usize::from_str_radix(f, 16).unwrap()] = true;
        }
        (w.chunk, w.x, w.z) = (n[0] as u16, n[1] as i16, n[2] as i16);
        w.pack = game.pack_on(&w, w.chunk);
        let (tc, tx, tz) = (n[3] as u16, n[4], n[5]);
        let hit = |c: u16, x: i32, z: i32| c == tc && (x - tx).abs() <= 16 && (z - tz).abs() <= 16;
        let from = game.stand(w.chunk, n[1], n[2], 192).map(|(i, j)| (w.chunk, i, j)).expect("ground at the start");
        for people in [true, false] {
            let mut lives = HashMap::new();
            match game.path(&w, &mut lives, from, (tc, tx, tz), &hit, &[], &[], people) {
                None => println!("# {}: no way", if people { "with the people placed" } else { "through people" }),
                Some(p) => {
                    let pts: Vec<(u16, i16, i16)> = p.iter().map(|&(c, i, j)| (c, (i as i32 * 16 - 0x800) as i16, (j as i32 * 16 - 0x800) as i16)).collect();
                    println!("# {}: {} points", if people { "with the people placed" } else { "through people" }, pts.len());
                    for (c, i, j) in p.iter().filter(|&&(c, i, j)| lives[&c].wall[j * L + i] != 0 || lives[&c].cover[j * L + i] != 0) {
                        let lv = &lives[c];
                        let who = if lv.wall[j * L + i] != 0 { format!("npc/{} actor {}", lv.pack, lv.actors[lv.wall[j * L + i] as usize - 1].slot) } else { format!("{:?}", lv.recs[lv.cover[j * L + i] as usize - 1]) };
                        println!("#   at chunk {c} ({}, {}): {who}", *i as i32 * 16 - 0x800, *j as i32 * 16 - 0x800);
                    }
                    for (c, x, z) in thin(&pts) {
                        println!("walkto {c} {x} {z}");
                    }
                    break;
                }
            }
        }
        return;
    }
    // The search's model as built, to fall back on where playing it runs out of road.
    let fresh = (doors.clone(), infos.clone(), docks.clone(), dock_at.clone(), overworld.clone());
    let mut trust;
    // The model before the last lesson, the leg that taught it, where he stood and what went wrong.
    type Model = (Vec<Door>, Vec<PageInfo>, BTreeSet<(u32, u32)>, BTreeMap<(u32, u32), (u16, i16, i16)>, BTreeSet<u32>, Vec<Vec<Fact>>, Vec<Split>, u32);
    let mut lesson: Option<(Model, Leg, Exact, String)>;
    let mut forced;
    // The state after each stop played, to cut the rounds that end where they began.
    let mut after: Vec<(Vec<bool>, BTreeSet<u16>, u16, i16, i16)>;
    let mut failed: HashMap<(Vec<bool>, u16, Tgt), u32> = HashMap::new();
    // Passes are pushed in pairs (there and back) after this many doors, so one is the other's index ^ 1.
    if doors.len() % 2 == 1 {
        let mut d = doors[0].clone();
        d.conds.push(NEVER);
        d.kind = "pad";
        doors.push(d);
    }
    let pass_base = doors.len();
    // The first run finds out what stands in the way and leaves its detours in the list. After it the
    // list is played again from the start without each stop in turn: a stop the ending is still reached
    // without was a detour, and goes.
    let (st0, route0) = (st.clone(), route.clone());
    let trim = !a.iter().any(|s| s == "--no-trim");
    let no_fly = a.iter().any(|s| s == "--no-fly");
    // Flying (OVR02 func_801FB9E0, and the Baby's menu): he comes down only where the ground's attribute is 0 or
    // 0x40 and up, and not 0xBB, so not in a town's own zone; the menu greys Fly out on 0xBB too, and while flag 0x0F0 (a town under siege) is set. A flight for a
    // point sets him down on the nearest such ground of the area he is after, on that map or one beside it.
    let attr = |c: u16, i: usize, j: usize| cells.get(c as usize).map_or(0, |cl| cl.1[(j / 2) * C + i / 2]);
    let can_rise = |c: u16, x: i32, z: i32| (c as usize) < grid && game.stand(c, x, z, 192).is_some_and(|(i, j)| attr(c, i, j) != 0xBB);
    // Nor does he come down (the emulator refused it at two doors): on ground at the sea's height or with none
    // (a height of -1 or more); within 0x20 each way of any trigger record of the map, or 0x40 of one of the
    // program's own warps, since in flight ScanFieldEventTriggers and FUN_8019040c answer 1 there and the field
    // task sets the bit that bars the landing; within 64 of
    // an examine spot or within reach of somebody (CheckNpcAtPosition). Here every record, spot and standing
    // place of the map counts, whatever its flag: fewer places to land than the game allows, never more.
    let no_land: HashMap<u16, Vec<(i32, i32, i32)>> = {
        let mut m: HashMap<u16, Vec<(i32, i32, i32)>> = HashMap::new();
        for g in game.groups.iter().flatten().filter(|g| g.chunk >= 0) {
            for q in g.rungs.iter().flat_map(|r| &r.records) {
                let (x, z) = match *q {
                    TriggerRecord::Door { x, z, .. } | TriggerRecord::Set { x, z, .. } | TriggerRecord::Clear { x, z, .. } | TriggerRecord::Talk { x, z, .. } | TriggerRecord::Other { x, z, .. } => (x, z),
                };
                m.entry(g.chunk as u16).or_default().push((x as i32, z as i32, 0));
            }
        }
        for d in &doors {
            m.entry(d.chunk).or_default().push((d.x as i32, d.z as i32, if d.kind == "hotspot" { -(HOTSPOT as i32) } else { 0 }));
        }
        for sp in infos.iter().flat_map(|i| &i.spots).filter(|sp| sp.half != BOX) {
            m.entry(sp.chunk).or_default().push((sp.x as i32, sp.z as i32, if sp.half == SPOT { 0x1000 } else { 10000 }));
        }
        m
    };
    let barred = |c: u16, x: i32, z: i32| {
        no_land.get(&c).is_some_and(|v| v.iter().any(|&(bx, bz, r2)| if r2 <= 0 { (x - bx).abs() <= 0x20.max(-r2) && (z - bz).abs() <= 0x20.max(-r2) } else { (x - bx).pow(2) + (z - bz).pow(2) < r2 }))
    };
    let landings: std::cell::RefCell<HashMap<(u16, i16, i16, u32), Option<(u16, i16, i16)>>> = Default::default();
    let landing = |tc: u16, tx: i16, tz: i16, into: u32, keep: bool| -> Option<(u16, i16, i16)> {
        if (tc as usize) >= grid {
            return None;
        }
        if let Some(l) = landings.borrow().get(&(tc, tx, tz, into)).filter(|_| keep) {
            return *l;
        }
        let mut maps = vec![tc];
        for (i, j) in [(-1, 128), (256, 128), (128, -1), (128, 256)] {
            if let Some((c, ..)) = game.over(tc, i, j).filter(|m| !maps.contains(&m.0)) {
                maps.push(c);
            }
        }
        // A place with room, if the area has one. The game takes the ground's attribute and height from a square
        // of 32, and in the air he moves ten units at a time: a point on the edge of such ground is refused more
        // often than not. (The emulator, at the helmet's shrine: the first choice was chunk 223 (-448, -1824),
        // and 14 units west of it the attribute is 5.) So the squares all round his must pass as well, and he
        // comes down in the middle of his: 48 units of room each way.
        let mut best: Option<((bool, i64), (u16, i16, i16))> = None;
        for c in maps {
            let geo = &geos[c as usize];
            let fine = |i: usize, j: usize| {
                matches!(attr(c, i, j), 0 | 0x40..=0xBA | 0xBC..=0xFF) && cells[c as usize].0[(j / 2) * C + i / 2] < -1 && !barred(c, i as i32 * 16 - 0x800, j as i32 * 16 - 0x800)
            };
            for p in (0..L * L).filter(|&p| geo.region[p] != NONE) {
                let (i, j) = (p % L, p / L);
                if area_cell(c, i, j) != into || !fine(i, j) {
                    continue;
                }
                let (x, z) = (i as i32 * 16 - 0x800, j as i32 * 16 - 0x800);
                let Some((dx, dz)) = game.apart((c, x, z), (tc, tx as i32, tz as i32)) else { continue };
                let d = dx as i64 * dx as i64 + dz as i64 * dz as i64;
                if best.is_some_and(|b| !b.0.0 && d >= b.0.1) {
                    continue;
                }
                let roomy = i % 2 == 1 && j % 2 == 1 && [-2i32, 0, 2].iter().all(|&di| {
                    [-2i32, 0, 2].iter().all(|&dj| {
                        let (a, b) = (i as i32 + di, j as i32 + dj);
                        a >= 0 && b >= 0 && (a as usize) < L && (b as usize) < L && fine(a as usize, b as usize)
                    })
                });
                if best.is_none_or(|b| (!roomy, d) < b.0) {
                    best = Some(((!roomy, d), (c, x as i16, z as i16)));
                }
            }
        }
        let l = best.map(|b| b.1);
        if keep {
            landings.borrow_mut().insert((tc, tx, tz, into), l);
        }
        l
    };
    // --land <chunk> <x> <z>…: where a flight for that point sets him down.
    {
        let v: Vec<i32> = a.iter().position(|s| s == "--land").map(|i| a[i + 1..].iter().take_while(|s| !s.starts_with("--")).map(|s| s.parse().unwrap()).collect()).unwrap_or_default();
        for t in v.chunks_exact(3) {
            let (c, x, z) = (t[0] as u16, t[1], t[2]);
            let into = game.stand(c, x, z, 192).map(|(i, j)| area_cell(c, i, j));
            println!("a flight for chunk {c} ({x}, {z}), area {into:?}, comes down at {:?}", into.and_then(|n| landing(c, x as i16, z as i16, n, false)));
            let mut near: Vec<_> = no_land.get(&c).into_iter().flatten().filter(|b| (b.0 - x).abs() < 400 && (b.1 - z).abs() < 400).collect();
            near.sort();
            near.dedup();
            println!("   no landing by: {near:?}");
            for dz in -6..=6 {
                println!("   {}", (-6..=6).map(|dx| { let (px, pz) = (x + dx * 16, z + dz * 16); match game.stand(c, px, pz, 0) { Some((i, j)) => format!("{:5}{}", cells[c as usize].0[(j / 2) * C + i / 2], if barred(c, px, pz) { '#' } else { ' ' }), None => "    . ".into() } }).collect::<String>());
            }
        }
    }
    // The second pass's way from stop to stop (the fewest doors), to put a time on it.
    let by_doors = a.iter().any(|s| s == "--by-doors");
    // Every plan and leg of the last play, the whole one, even with --quiet.
    let loud = a.iter().any(|s| s == "--loud");
    // 0: the first run; 1: its list played again as it stands; 2: without one stop; 3: what is left, whole.
    let mut phase = 0;
    let mut script: Option<Vec<Leg>>;
    let (mut si, mut shift, mut retries, mut recorded);
    let mut shut: std::collections::HashSet<Tgt> = Default::default();
    let mut reject = String::new();
    // The list that stands, as last played, and the state before each of its stops.
    let mut cur: Vec<Leg> = Vec::new();
    let mut snaps: Vec<(Exact, Trace)> = Vec::new();
    let mut snaps_new: Vec<(Exact, Trace)> = Vec::new();
    let (mut drop_ix, mut dropped, mut sweeps, mut replays) = (0usize, 0usize, 0u32, 0u32);
    // The move being tried (phase 4): the stops [i, i + b) put after the d stops that follow them.
    let mut mv = (0usize, 1usize, 0usize);
    let (mut moves, mut order_sweeps, mut tried) = (0u32, 0u32, 0u32);
    let mut fallback: Option<Vec<Leg>> = None;
    let order = !a.iter().any(|s| s == "--no-order");
    let total = |legs: &[Leg]| legs.iter().map(|l| l.time.all()).sum::<u32>();
    // The next move worth playing. Not one that puts a stop before another that sets a flag or gives an item
    // its own page waits for: that can't work, and most of the story is such a chain.
    fn next_move(cur: &[Leg], snaps: &[(Exact, Trace)], mut at: (usize, usize, usize)) -> Option<(usize, usize, usize)> {
        let n = cur.len().min(snaps.len());
        loop {
            at.2 += 1;
            if at.2 > 6 || at.0 + at.1 + at.2 > n {
                (at.1, at.2) = (at.1 + 1, 1);
            }
            if at.1 > 3 || at.0 + at.1 + at.2 > n {
                at = (at.0 + 1, 1, 1);
            }
            let (i, b, d) = at;
            if i + 2 > n {
                return None;
            }
            let (was, now) = (&snaps[i].0, &snaps[i + b].0);
            let waits = cur[i + b..i + b + d].iter().any(|l| l.need_flags.iter().any(|&f| (f as usize) < 512 && now.flags[f as usize] && !was.flags[f as usize]) || l.need_items.iter().any(|it| now.items.contains(it) && !was.items.contains(it)));
            if !waits {
                return Some(at);
            }
        }
    }
    let mut explored: Vec<Leg> = Vec::new();
    let clock_ = std::time::Instant::now();
    let (mut plans, mut ended, mut fails);
    loop {
    (plans, ended, fails) = (0u32, "the plans ran out", 0u32);
    (lesson, forced, trust) = (None, 0, false);
    (retries, si, shift, recorded) = (0u32, 0usize, 0usize, false);
    shut.clear();
    reject.clear();
    if phase == 2 {
        (st, carry) = snaps[drop_ix].clone();
        route = route0.iter().chain(&cur[..drop_ix]).cloned().collect();
        let mut s = cur.clone();
        s.remove(drop_ix);
        script = Some(s);
        (si, shift) = (drop_ix, 1);
        snaps_new = snaps[..drop_ix].to_vec();
    } else if phase == 4 {
        let (i, b, d) = mv;
        (st, carry) = snaps[i].clone();
        route = route0.iter().chain(&cur[..i]).cloned().collect();
        let mut s = cur.clone();
        s[i..i + b + d].rotate_left(b);
        script = Some(s);
        (si, shift) = (i, 0);
        snaps_new = snaps[..i].to_vec();
    } else {
        st = st0.clone();
        route = route0.clone();
        carry = Trace::default();
        script = (phase > 0).then(|| cur.clone());
        snaps_new.clear();
    }
    after = route.iter().map(|_| (st.flags.clone(), st.items.clone(), st.chunk, st.x, st.z)).collect();
    game.trails.set(phase == 3 || !trim);
    'plan: loop {
    plans += 1;
    let opening = plans == 1 && script.is_none();
    let quiet = !(loud && phase == 3) && (quiet || phase >= 2);
    if st.goal {
        ended = "the ending";
        break;
    }
    if plans > script.as_ref().map_or(600, |s| 4 * s.len() as u32 + 50) {
        reject = "too many tries".into();
        break;
    }
    if let Some(sc) = &script {
        if snaps_new.len() == si {
            // The very state he was in before this stop the last time: the rest plays as it did.
            if (phase == 2 || (phase == 4 && si + shift >= mv.0 + mv.1 + mv.2)) && snaps.get(si + shift).is_some_and(|s| s.0 == st) {
                route.extend(cur[si + shift..].iter().cloned());
                snaps_new.extend(snaps[si + shift..].iter().cloned());
                ended = "the ending";
                break;
            }
            snaps_new.push((st.clone(), carry.clone()));
        }
        if si >= sc.len() {
            reject = "the list ran out before the ending".into();
            break;
        }
    }
    // ── The search, from where he is now: add facts until nothing new comes ──
    let mut facts: HashMap<Fact, Prov> = HashMap::new();
    let mut stamp = 0u32;
    let Some(start_area) = area_at(st.chunk, st.x, st.z) else {
        println!("no ground and no stage under him at ({}, {}) on chunk {}", st.x, st.z, st.chunk);
        break;
    };
    let now = (0x40..512u16).filter(|&n| st.flags[n as usize]).map(Fact::Flag);
    let now = now.chain((1..0x40u16).filter(|&n| st.flags[n as usize]).filter_map(|n| Some(Fact::Scratch(*place_of.get(&st.pack)?, n))));
    let now: Vec<Fact> = now.chain(st.items.iter().map(|&i| Fact::Item(i))).chain([Fact::Area(start_area)]).collect();
    for f in now {
        facts.insert(f, Prov { stamp, via: Via::Start, needs: Vec::new() });
    }
    // Set by the program, not by a page (research 08 §3.4): the Baby's flight is one, see the notes.
    let mut rounds = 0;
    loop {
        rounds += 1;
        if script.is_some() {
            break;
        }
        let before = facts.len();
        for (k, d) in doors.iter().enumerate() {
            let Some(to) = d.arrive else { continue };
            if facts.contains_key(&Fact::Area(to)) || !d.conds.iter().all(|c| facts.contains_key(c)) || !none_hold(&st, &d.dead) {
                continue;
            }
            if let Some(from) = d.from.iter().find(|a| facts.contains_key(&Fact::Area(**a))) {
                stamp += 1;
                let mut needs = vec![Fact::Area(*from)];
                needs.extend(&d.conds);
                facts.insert(Fact::Area(to), Prov { stamp, via: Via::Door(k), needs });
            }
        }
        for (p, info) in infos.iter().enumerate() {
            // The spots he can start it from now.
            let usable: Vec<(usize, &Spot, u32)> = info
                .spots
                .iter()
                .enumerate()
                .filter(|(_, spot)| spot.conds.iter().all(|c| facts.contains_key(c)) && none_held_here(&st, spot))
                .filter_map(|(s, spot)| spot.areas.iter().find(|a| facts.contains_key(&Fact::Area(**a))).map(|a| (s, spot, *a)))
                .collect();
            let Some(&first) = usable.first() else { continue };
            for (e, eff) in info.effects.iter().enumerate() {
                let (mut s, mut spot, mut from) = first;
                let got = match &eff.does {
                    Does::Set(f) => *f,
                    Does::Warp { area: Some(a), .. } => Fact::Area(*a),
                    Does::Walk { areas, .. } => {
                        let Some((u, a)) = usable.iter().find_map(|u| areas.iter().find(|(c, a, ..)| *c == u.1.chunk && !facts.contains_key(&Fact::Area(*a))).map(|(_, a, ..)| (*u, *a))) else { continue };
                        (s, spot, from) = u;
                        Fact::Area(a)
                    }
                    Does::Goal => Fact::Goal,
                    _ => continue,
                };
                if facts.contains_key(&got) || !eff.conds.iter().all(|c| facts.contains_key(c)) {
                    continue;
                }
                stamp += 1;
                let mut needs = vec![Fact::Area(from)];
                needs.extend(&spot.conds);
                needs.extend(&eff.conds);
                facts.insert(got, Prov { stamp, via: Via::Page { page: p, effect: e, spot: s }, needs });
            }
        }
        for (g, alts) in gates.iter().enumerate() {
            let f = Fact::Gate(g as u32);
            if let (false, Some(alt)) = (facts.contains_key(&f), alts.iter().find(|a| facts.contains_key(a))) {
                stamp += 1;
                facts.insert(f, Prov { stamp, via: Via::Gate, needs: vec![*alt] });
            }
        }
        // The water bug, once the Chief's flute is his (0x086): from a dock to any dock on that sea.
        if facts.contains_key(&Fact::Flag(0x86)) {
            let reached: BTreeMap<u32, u32> = docks.iter().filter(|(l, _)| facts.contains_key(&Fact::Area(*l))).map(|&(l, w)| (w, l)).collect();
            for &(l, w) in &docks {
                if let (false, Some(&from)) = (facts.contains_key(&Fact::Area(l)), reached.get(&w)) {
                    stamp += 1;
                    facts.insert(Fact::Area(l), Prov { stamp, via: Via::WaterBug, needs: vec![Fact::Flag(0x86), Fact::Area(from)] });
                }
            }
        }
        // "Fly", once the Baby has carried the party out of God's Tower (0x08B).
        if facts.contains_key(&Fact::Flag(0x8B)) {
            if let Some(&from) = overworld.iter().find(|a| facts.contains_key(&Fact::Area(**a))) {
                for &l in &overworld {
                    if !facts.contains_key(&Fact::Area(l)) {
                        stamp += 1;
                        facts.insert(Fact::Area(l), Prov { stamp, via: Via::Fly, needs: vec![Fact::Flag(0x8B), Fact::Area(from)] });
                    }
                }
            }
        }
        if facts.len() == before {
            // Nothing new: let a wanted scratch flag come from another place that set it.
            let mut wanted: BTreeSet<Fact> = BTreeSet::new();
            for c in doors.iter().flat_map(|d| &d.conds).chain(infos.iter().flat_map(|i| i.spots.iter().flat_map(|s| &s.conds).chain(i.effects.iter().flat_map(|e| &e.conds)))) {
                if matches!(c, Fact::Scratch(..)) && !facts.contains_key(c) {
                    wanted.insert(*c);
                }
            }
            for w in wanted {
                let Fact::Scratch(_, f) = w else { continue };
                let from = facts.iter().filter(|(k, _)| matches!(k, Fact::Scratch(_, g) if *g == f)).min_by_key(|(_, p)| p.stamp).map(|(k, _)| *k);
                if let Some(from) = from {
                    stamp += 1;
                    facts.insert(w, Prov { stamp, via: Via::Carry, needs: vec![from] });
                }
            }
            if facts.len() == before {
                break;
            }
        }
    }
    let story_flags = facts.keys().filter(|f| matches!(f, Fact::Flag(n) if *n >= 0x40)).count();
    let areas = facts.keys().filter(|f| matches!(f, Fact::Area(_))).count();
    if opening || !quiet {
        print!("plan {plans} from chunk {} ({}, {}) pack {} scratch {:X?}: ", st.chunk, st.x, st.z, st.pack, (1..0x40).filter(|&n| st.flags[n]).collect::<Vec<_>>());
    }
    if opening || !quiet {
    println!("search: {rounds} rounds, {} facts ({story_flags} story flags, {areas} of {} areas); goal {}", facts.len(), names.area_chunk.len(), if facts.contains_key(&Fact::Goal) { "reached" } else { "NOT reached" });
    }

    if opening && a.iter().any(|s| s == "--list") {
        let mut got: Vec<(&Fact, &Prov)> = facts.iter().collect();
        got.sort_by_key(|(_, p)| p.stamp);
        for (f, p) in got {
            let how = match p.via {
                Via::Page { page, .. } => format!("page {}", graph.pages[page].id),
                Via::Door(k) => format!("{} npc/{} chunk {} → {}", doors[k].kind, doors[k].pack, doors[k].chunk, doors[k].to),
                v => format!("{v:?}"),
            };
            println!("{:4} {}  ← {how}", p.stamp, names.fact(f));
        }
    }
    // The edge of the search: what one more fact would open.
    if opening && a.iter().any(|s| s == "--frontier") {
        let mut wants: BTreeMap<Fact, Vec<String>> = BTreeMap::new();
        for (p, info) in infos.iter().enumerate() {
            let pg = &graph.pages[p];
            for s in &info.spots {
                if !s.areas.iter().any(|a| facts.contains_key(&Fact::Area(*a))) {
                    continue;
                }
                for eff in &info.effects {
                    let got = match eff.does {
                        Does::Set(f) => f,
                        Does::Warp { area: Some(a), .. } => Fact::Area(a),
                        _ => continue,
                    };
                    if facts.contains_key(&got) {
                        continue;
                    }
                    let miss: Vec<Fact> = s.conds.iter().chain(&eff.conds).filter(|c| !facts.contains_key(c)).copied().collect();
                    if let [one] = miss[..] {
                        wants.entry(one).or_default().push(format!("page {} ({}) gives {}", pg.id, pg.place, names.fact(&got)));
                    }
                }
            }
        }
        for d in &doors {
            let Some(to) = d.arrive else { continue };
            if facts.contains_key(&Fact::Area(to)) || !d.from.iter().any(|a| facts.contains_key(&Fact::Area(*a))) {
                continue;
            }
            let miss: Vec<Fact> = d.conds.iter().filter(|c| !facts.contains_key(c)).copied().collect();
            if let [one] = miss[..] {
                wants.entry(one).or_default().push(format!("{} npc/{} chunk {} → chunk {} gives {}", d.kind, d.pack, d.chunk, d.to, names.fact(&Fact::Area(to))));
            }
        }
        println!("the edge: one missing fact, and what it would open");
        for (f, v) in &wants {
            println!("  {}", names.fact(f));
            for l in v.iter().take(6) {
                println!("      {l}");
            }
            if v.len() > 6 {
                println!("      … {} more", v.len() - 6);
            }
        }
    }

    // ── Why not: what a fact still waits for ──
    let explain = |target: Fact| {
        println!("why not {}:", names.fact(&target));
        let missing = |needs: &[Fact]| needs.iter().filter(|c| !facts.contains_key(c)).map(|c| names.fact(c)).collect::<Vec<_>>();
        let mut shown = 0;
        for (p, info) in infos.iter().enumerate() {
            for eff in &info.effects {
                let hit = match &eff.does {
                    Does::Set(f) => *f == target,
                    Does::Warp { area: Some(a), .. } => Fact::Area(*a) == target,
                    Does::Walk { areas, .. } => areas.iter().any(|(_, a, ..)| Fact::Area(*a) == target),
                    Does::Goal => target == Fact::Goal,
                    _ => false,
                };
                if !hit {
                    continue;
                }
                let pg = &graph.pages[p];
                shown += 1;
                println!("  page {} ({:?}, {}, chunk {}): lane needs {:?}", pg.id, pg.kind, pg.place, pg.chunk, missing(&eff.conds));
                for s in &info.spots {
                    let reach = s.areas.iter().any(|a| facts.contains_key(&Fact::Area(*a)));
                    println!("     spot ({}, {}) chunk {}: {} · needs {:?} · areas {:?}", s.x, s.z, s.chunk, if reach { "can stand there" } else { "can't get there" }, missing(&s.conds), s.areas);
                }
                if info.spots.is_empty() {
                    println!("     no spot");
                }
            }
        }
        if let Fact::Area(a) = target {
            for d in doors.iter().filter(|d| d.arrive == Some(a)) {
                shown += 1;
                let reach = d.from.iter().any(|a| facts.contains_key(&Fact::Area(*a)));
                println!("  {} npc/{} chunk {} ({}, {}) → chunk {}: {} · needs {:?} · from areas {:?}", d.kind, d.pack, d.chunk, d.x, d.z, d.to, if reach { "can stand at it" } else { "can't get to it" }, missing(&d.conds), d.from);
            }
        }
        if shown == 0 {
            println!("  nothing gives it");
        }
    };
    for w in why.iter().filter(|_| opening) {
        let target = if w == "goal" {
            Fact::Goal
        } else if let Some(a) = w.strip_prefix("area:") {
            Fact::Area(a.parse().unwrap())
        } else if let Some(c) = w.strip_prefix("chunk:") {
            // Every area of the chunk, reached or not.
            let c: u16 = c.parse().unwrap();
            let mut seen = BTreeSet::new();
            for r in 0..geos[c as usize].regions {
                let a = area(c, r as u16);
                if seen.insert(a) {
                    println!("chunk {c} region {r}: area {a} {}", if facts.contains_key(&Fact::Area(a)) { "reached" } else { "not reached" });
                }
            }
            continue;
        } else if let Some(sf) = w.strip_prefix("s:") {
            let (p, f) = sf.split_once(':').unwrap();
            Fact::Scratch(place_of[&p.parse().unwrap()], u16::from_str_radix(f.trim_start_matches("0x"), 16).unwrap())
        } else if let Some(i) = w.strip_prefix("item:") {
            Fact::Item(i.parse().unwrap())
        } else {
            Fact::Flag(u16::from_str_radix(w.trim_start_matches("0x"), 16).unwrap())
        };
        if let Some(p) = facts.get(&target) {
            println!("{} came at stamp {} via {:?}, needing {:?}", names.fact(&target), p.stamp, p.via, p.needs.iter().map(|c| names.fact(c)).collect::<Vec<_>>());
        } else {
            explain(target);
        }
    }
    if script.is_none() && !facts.contains_key(&Fact::Goal) {
        let set: Vec<String> = (1..512).filter(|&n| st.flags[n]).map(|n| format!("{n:X}")).collect();
        println!("\nplan {plans}: from chunk {} ({}, {}) with flags {} the search can't reach the ending", st.chunk, st.x, st.z, set.join(" "));
        explain(Fact::Goal);
        if let Some((m, leg, was, why)) = lesson.take() {
            // The last lesson shut the only way on: the simulator can't play that leg, the game may.
            let splits_were;
            (doors, infos, docks, dock_at, overworld, gates, splits_were, next) = m;
            *splits.borrow_mut() = splits_were;
            st = was;
            let s = infos[leg.page_ix].spots[leg.spot_ix].clone();
            let put = |st: &mut Exact, c: u16, x: i16, z: i16| {
                st.pack = game.pack_land(st, c);
                (st.chunk, st.x, st.z) = match game.stand(c, x as i32, z as i32, 192) {
                    Some((i, j)) => (c, (i as i32 * 16 - 0x800) as i16, (j as i32 * 16 - 0x800) as i16),
                    None => (c, x, z),
                };
                st.seen.clone_from(&st.flags);
            };
            put(&mut st, s.chunk, s.x, s.z);
            let mut tr = Trace::default();
            game.play(&mut st, leg.page_ix, Some(&|e: &Exact| leg.wants.iter().all(|w| holds(e, w))), &mut tr);
            game.settle(&mut st, &mut tr);
            for w in &leg.wants {
                if holds(&st, w) {
                    continue;
                }
                match *w {
                    Fact::Flag(n) | Fact::Scratch(_, n) => game.set(&mut st, n, true),
                    Fact::Item(i) => {
                        st.items.insert(i);
                    }
                    Fact::Area(a) => match &infos[leg.page_ix].effects[leg.effect_ix].does {
                        Does::Warp { chunk, x, z, .. } => put(&mut st, *chunk, *x, *z),
                        Does::Walk { areas, .. } => {
                            if let Some(t) = areas.iter().find(|t| t.1 == a) {
                                put(&mut st, t.2, t.3, t.4);
                            }
                        }
                        _ => {}
                    },
                    Fact::Goal => st.goal = true,
                    Fact::Gate(_) => {}
                }
            }
            let mut done = leg.clone();
            (done.n, done.verified) = (route.len() + 1, false);
            done.battles = tr.battles.clone();
            println!("   ! {:3}. {} ({}, chunk {}) taken on the search's word: {why}", done.n, done.page, done.place.chars().take(20).collect::<String>(), done.chunk);
            route.push(done);
            after.push((st.flags.clone(), st.items.clone(), st.chunk, st.x, st.z));
            carry = Trace::default();
            forced += 1;
            continue 'plan;
        }
        if trust {
            ended = "the search has no way on";
            break 'plan;
        }
        // What playing it taught has shut the way: the rest is the search's word, from here.
        println!("\nfrom here the route is the search's, not played\n");
        (doors, infos, docks, dock_at, overworld) = fresh.clone();
        gates.clear();
        splits.borrow_mut().clear();
        trust = true;
        continue 'plan;
    }

    // ── Back from the goals: the facts and pages they need ──
    // The ending alone, or with every Living Toy the search could reach (`--want toys`).
    let mut stack = if script.is_some() { Vec::new() } else { vec![Fact::Goal] };
    if toys {
        stack.extend(facts.keys().filter(|f| matches!(f, Fact::Item(i) if *i >= 1000)));
    }
    let mut needed: BTreeMap<u32, Fact> = BTreeMap::new();
    let mut seen: BTreeSet<Fact> = BTreeSet::new();
    while let Some(f) = stack.pop() {
        if !seen.insert(f) {
            continue;
        }
        let p = &facts[&f];
        needed.insert(p.stamp, f);
        stack.extend(&p.needs);
    }
    let mut legs: Vec<Leg> = Vec::new();
    let mut door_hops = 0;
    for f in needed.values() {
        let p = &facts[f];
        match p.via {
            Via::Door(_) => door_hops += 1,
            Via::Page { page, effect, spot } => {
                let (pg, info) = (&graph.pages[page], &infos[page]);
                let s = &info.spots[spot];
                let lane = &info.effects[effect].conds;
                let gives = names.fact(f);
                let flag = match f {
                    Fact::Flag(n) if (0x40..0xF0).contains(n) || *n >= 0x100 => Some(*n),
                    _ => None,
                };
                let scratch = match f {
                    Fact::Scratch(_, n) => Some(*n),
                    _ => None,
                };
                let ends = match f {
                    Fact::Area(a) => Some(*a),
                    _ => None,
                };
                if let Some(last) = legs.last_mut().filter(|l| l.page == pg.id) {
                    last.gives.push(gives);
                    last.wants.push(*f);
                    last.done = last.done.or(flag);
                    last.scratch = last.scratch.or(scratch);
                    last.ends = ends.or(last.ends);
                    continue;
                }
                // The battles on this lane (those whose own `if`s are among the lane's).
                let battles = info.effects.iter().filter_map(|e| match e.does {
                    Does::Battle(id) if e.conds.iter().all(|c| lane.contains(c)) => Some(id),
                    _ => None,
                });
                let line = match (&pg.speaker, &pg.line) {
                    (Some(sp), Some(l)) => format!("{sp}: {l}"),
                    (None, Some(l)) => l.clone(),
                    _ => String::new(),
                };
                // A flag this lane is the first to set says the leg is behind him, even one the ending
                // doesn't need.
                let firsts = |story: bool| {
                    info.effects.iter().filter(|e| e.conds.iter().all(|c| lane.contains(c))).find_map(|e| match e.does {
                        Does::Set(g @ Fact::Flag(n)) if story && ((0x40..0xF0).contains(&n) || n >= 0x100) => matches!(facts[&g].via, Via::Page { page: q, .. } if q == page).then_some(n),
                        Does::Set(g @ Fact::Scratch(_, n)) if !story => matches!(facts[&g].via, Via::Page { page: q, .. } if q == page).then_some(n),
                        _ => None,
                    })
                };
                let (flag, scratch) = (flag.or_else(|| firsts(true)), scratch.or_else(|| firsts(false)));
                let Fact::Area(from) = p.needs[0] else { unreachable!() };
                let carried = p.needs.iter().any(|c| matches!(facts[c].via, Via::Carry));
                let need_flags = p.needs.iter().filter_map(|c| match c {
                    Fact::Flag(n) | Fact::Scratch(_, n) => Some(*n),
                    _ => None,
                });
                let need_items = p.needs.iter().filter_map(|c| match c {
                    Fact::Item(n) => Some(*n),
                    _ => None,
                });
                let (need_flags, need_items) = (need_flags.collect(), need_items.collect());
                let tr_time = Time::default();
                legs.push(Leg { n: legs.len() + 1, page: pg.id.clone(), kind: pg.kind, place: pg.place.clone(), chunk: s.chunk, x: s.x, z: s.z, line: line.chars().take(60).collect(), gives: vec![gives], battles: battles.collect(), done: flag, scratch, carried, need_flags, need_items, hops: Vec::new(), also: Vec::new(), path: Vec::new(), trail: Vec::new(), verified: true, moved: false, time: tr_time, aim: None, from, stamp: p.stamp, ends, page_ix: page, spot_ix: spot, effect_ix: effect, wants: vec![*f] });
            }
            _ => {}
        }
    }

    // A list played again: its next stop, as it stands.
    let scripted = script.is_some();

    if let Some(sc) = &script {
        legs = vec![sc[si].clone()];
    }

    // ── From each leg to the next: the fewest doors, over what is open by then ──
    // A page that moves him (a silent door, a scene that ends elsewhere) is a way too.
    let mut warps: Vec<(usize, usize, usize, u32)> = Vec::new();
    for (p, info) in infos.iter().enumerate() {
        for (e, eff) in info.effects.iter().enumerate() {
            match &eff.does {
                Does::Warp { area: Some(a), .. } => warps.extend((0..info.spots.len()).map(|s| (p, s, e, *a))),
                Does::Walk { areas, .. } => {
                    for (s, spot) in info.spots.iter().enumerate() {
                        warps.extend(areas.iter().filter(|t| t.0 == spot.chunk).map(|t| (p, s, e, t.1)));
                    }
                }
                _ => {}
            }
        }
    }
    let mut here = start_area;
    let mut gaps = 0;
    for k in 0..legs.len() {
        if scripted && recorded {
            // No way found by what holds now: the doors he took the first time, in their order.
            if let Some(h) = legs[k].aim.clone().filter(|_| legs[k].moved) {
                legs[k].hops.push(h);
            }
            continue;
        }
        let (mut to, by) = (legs[k].from, legs[k].stamp);
        // A list played again goes by what holds now, and to whichever side of the stop is nearest.
        let goals: Vec<u32> = match legs[k].aim.as_ref().filter(|_| legs[k].moved) {
            _ if !scripted => vec![to],
            // (taken on the way: to the door or page he was making for when the game took him)
            Some(Hop { door: Some(d), .. }) => doors[*d].from.clone(),
            Some(Hop { page: Some((p, sp)), .. }) => infos[*p].spots[*sp].areas.clone(),
            Some(_) => vec![here],
            None => infos[legs[k].page_ix].spots[legs[k].spot_ix].areas.clone(),
        };
        let mut found = !scripted;
        let open = |conds: &[Fact]| {
            conds.iter().all(|c| match c {
                _ if !scripted => facts.get(c).is_some_and(|p| p.stamp < by),
                Fact::Gate(g) => gates[*g as usize].iter().any(|a| match a {
                    Fact::Scratch(pl, n) => place_of.get(&st.pack) != Some(pl) || st.flags[*n as usize],
                    a => holds(&st, a),
                }),
                // (another place's scratch flags can't be told from here: the walk will show)
                Fact::Scratch(pl, n) => place_of.get(&st.pack) != Some(pl) || st.flags[*n as usize],
                c => holds(&st, c),
            })
        };
        let has = |f: u16| if scripted { st.flags[f as usize] } else { facts.get(&Fact::Flag(f)).is_some_and(|p| p.stamp < by) };
        // A list played again goes by the clock: the way that takes least time, by the straight distance between
        // its doors, with a flight or a ride where one is quicker. (The first run keeps to the fewest doors.)
        let timed: Option<(u32, Vec<Hop>)> = if !scripted || by_doors {
            None
        } else {
            use std::cmp::Reverse;
            let walk = |a: (u16, i32, i32), b: (u16, i32, i32)| {
                let d = game.far(a, b);
                (if (a.0 as usize) < grid && (b.0 as usize) < grid { d * ROUND / 10 } else { d }) / WALK_PER
            };
            let end: (u16, i32, i32) = match legs[k].aim.as_ref().filter(|_| legs[k].moved) {
                Some(h) if h.door.is_some() || h.page.is_some() => (h.chunk, h.x as i32, h.z as i32),
                Some(_) => (st.chunk, st.x as i32, st.z as i32),
                None => {
                    let s = &infos[legs[k].page_ix].spots[legs[k].spot_ix];
                    (s.chunk, s.x as i32, s.z as i32)
                }
            };
            let mut out_of: HashMap<u32, Vec<usize>> = HashMap::new();
            for (n, d) in doors.iter().enumerate() {
                for a in &d.from {
                    out_of.entry(*a).or_default().push(n);
                }
            }
            let dock_list: Vec<(u32, u32)> = docks.iter().copied().collect();
            // The doors he can fly for, and the ways through a gate (a "pass"): the helmet's shrine stands behind one,
            // in a pocket with nowhere to land, and flying only for doors sent him to Kerple's beach door, into the
            // beach map and out again, and 6,000 units on foot.
            let flown: Vec<(usize, u32)> = if has(0x8B) && !no_fly { doors.iter().enumerate().filter_map(|(n, d)| d.from.iter().find(|a| overworld.contains(a)).map(|a| (n, *a))).collect() } else { Vec::new() };
            let usable = |n: usize| doors[n].arrive.is_some() && open(&doors[n].conds) && none_hold(&st, &doors[n].dead) && !shut.contains(&Tgt::Door(n));
            let hop_of = |n: usize| Hop { kind: doors[n].kind, chunk: doors[n].chunk, x: doors[n].x, z: doors[n].z, door: Some(n), to: None, page: None, land: None };
            let door_time = |d: &Door| match d.kind {
                "pass" => 0,
                "key" => T_DOOR + T_KEY,
                _ if d.to == d.chunk => T_DOOR_IN,
                _ => T_DOOR,
            };
            // A point he comes out at: the start, or beyond a door (0), a page that moves him (1), a ride (2).
            let mut nodes: Vec<(u32, (u16, i32, i32))> = vec![(here, (st.chunk, st.x as i32, st.z as i32))];
            let mut cost = vec![0u32];
            let mut back: Vec<(usize, Vec<Hop>)> = vec![(0, Vec::new())];
            let mut id_of: HashMap<(u8, usize), usize> = HashMap::new();
            let mut heap = std::collections::BinaryHeap::from([Reverse((0u32, 0usize))]);
            let mut best: Option<(u32, usize, Option<Hop>, u32)> = None;
            while let Some(Reverse((g, n))) = heap.pop() {
                if g > cost[n] {
                    continue;
                }
                if best.as_ref().is_some_and(|b| b.0 <= g) {
                    break;
                }
                let (at, pos) = nodes[n];
                if goals.contains(&at) {
                    let c = g + walk(pos, end);
                    if best.as_ref().is_none_or(|b| c < b.0) {
                        best = Some((c, n, None, at));
                    }
                }
                let mut edges: Vec<((u8, usize), u32, (u16, i32, i32), u32, Vec<Hop>)> = Vec::new();
                for &m in out_of.get(&at).into_iter().flatten().filter(|m| usable(**m)) {
                    let d = &doors[m];
                    edges.push(((0, m), d.arrive.unwrap(), (d.to, d.tx as i32, d.tz as i32), g + walk(pos, (d.chunk, d.x as i32, d.z as i32)) + door_time(d), vec![hop_of(m)]));
                }
                for (w, &(p, sp, e, land)) in warps.iter().enumerate().filter(|(_, w)| infos[w.0].spots[w.1].areas.contains(&at)) {
                    let (spot, eff) = (&infos[p].spots[sp], &infos[p].effects[e]);
                    if !(open(&spot.conds) && open(&eff.conds) && none_held_here(&st, spot) && !shut.contains(&Tgt::Spot(p, sp))) {
                        continue;
                    }
                    // The `else` side of an `if` that holds now is not what the page does. Without this the Warp
                    // Gate Key's scene at a shrine's door looked like a short cut: its "no key" side walks him
                    // back, and from inside that seemed to be a walk towards the guardian. With the key the
                    // scene puts him out of the shrine instead, and he went in and out six times.
                    if eff.nots.iter().any(|c| match c {
                        Fact::Scratch(pl, n) => place_of.get(&st.pack) == Some(pl) && st.flags[*n as usize],
                        c => holds(&st, c),
                    }) {
                        continue;
                    }
                    let lands = match &eff.does {
                        Does::Warp { chunk, x, z, .. } => (*chunk, *x as i32, *z as i32),
                        Does::Walk { areas, .. } => areas.iter().find(|t| t.1 == land).map_or(pos, |t| (t.2, t.3 as i32, t.4 as i32)),
                        _ => pos,
                    };
                    edges.push(((1, w), land, lands, g + walk(pos, (spot.chunk, spot.x as i32, spot.z as i32)) + T_TALK + T_DOOR, vec![Hop { kind: "page", chunk: spot.chunk, x: spot.x, z: spot.z, door: None, to: None, page: Some((p, sp)), land: Some(land) }]));
                }
                if has(0x86) {
                    for &(l, w) in dock_list.iter().filter(|(l, _)| *l == at) {
                        let (chunk, x, z) = dock_at[&(l, w)];
                        for (m, &(l2, _)) in dock_list.iter().enumerate().filter(|(_, (l2, w2))| *w2 == w && *l2 != at) {
                            let Some(&(c2, x2, z2)) = dock_at.get(&(l2, w)) else { continue };
                            let (a, b) = ((chunk, x as i32, z as i32), (c2, x2 as i32, z2 as i32));
                            edges.push(((2, m), l2, b, g + walk(pos, a) + T_RIDE + game.far(a, b) / WALK_PER, vec![Hop { kind: "waterBug", chunk, x, z, door: None, to: Some((c2, x2, z2)), page: None, land: None }]));
                        }
                    }
                }
                if has(0x8B) && !has(0xF0) && !no_fly && overworld.contains(&at) && can_rise(pos.0, pos.1, pos.2) {
                    let fly = |to: (u16, i32, i32), into: u32| Hop { kind: "fly", chunk: to.0, x: to.1 as i16, z: to.2 as i16, door: None, to: Some((to.0, to.1 as i16, to.2 as i16)), page: None, land: Some(into) };
                    // Where the flight for a point sets him down, unless that flight failed a moment ago.
                    let down = |to: (u16, i32, i32), into: u32| landing(to.0, to.1 as i16, to.2 as i16, into, true).filter(|_| !shut.contains(&Tgt::Fly(to.0, to.1 as i16, to.2 as i16))).map(|l| (l.0, l.1 as i32, l.2 as i32));
                    for &(m, into) in flown.iter().filter(|(m, _)| usable(*m)) {
                        let d = &doors[m];
                        let dp = (d.chunk, d.x as i32, d.z as i32);
                        let Some(l) = down(dp, into) else { continue };
                        edges.push(((0, m), d.arrive.unwrap(), (d.to, d.tx as i32, d.tz as i32), g + T_FLY + game.far(pos, l) / FLY_PER + walk(l, dp) + door_time(d), vec![fly(dp, into), hop_of(m)]));
                    }
                    for &into in goals.iter().filter(|a| overworld.contains(a)) {
                        let Some(l) = down(end, into) else { continue };
                        let c = g + T_FLY + game.far(pos, l) / FLY_PER + walk(l, end);
                        if best.as_ref().is_none_or(|b| c < b.0) {
                            best = Some((c, n, Some(fly(end, into)), into));
                        }
                    }
                }
                for (key, area, p, c, hops) in edges {
                    let m = *id_of.entry(key).or_insert_with(|| {
                        nodes.push((area, p));
                        cost.push(u32::MAX);
                        back.push((0, Vec::new()));
                        nodes.len() - 1
                    });
                    if c < cost[m] {
                        (cost[m], back[m]) = (c, (n, hops));
                        heap.push(Reverse((c, m)));
                    }
                }
            }
            best.map(|(_, mut n, fly, area)| {
                let mut hops: Vec<Hop> = fly.into_iter().collect();
                while n != 0 {
                    let (p, h) = &back[n];
                    hops.splice(0..0, h.iter().cloned());
                    n = *p;
                }
                (area, hops)
            })
        };
        let mut prev: HashMap<u32, (u32, Hop)> = HashMap::new();
        let mut queue = std::collections::VecDeque::from(if scripted && !by_doors { Vec::new() } else { vec![here] });
        while let Some(at) = queue.pop_front() {
            if goals.contains(&at) {
                (to, found) = (at, true);
                break;
            }
            let mut step = |next: u32, hop: Hop, queue: &mut std::collections::VecDeque<u32>| {
                if next != here && !prev.contains_key(&next) {
                    prev.insert(next, (at, hop));
                    queue.push_back(next);
                }
            };
            for (k, d) in doors.iter().enumerate().filter(|(k, d)| d.from.contains(&at) && open(&d.conds) && none_hold(&st, &d.dead) && !shut.contains(&Tgt::Door(*k))) {
                if let Some(next) = d.arrive {
                    step(next, Hop { kind: d.kind, chunk: d.chunk, x: d.x, z: d.z, door: Some(k), to: None, page: None, land: None }, &mut queue);
                }
            }
            for &(p, s, e, land) in warps.iter().filter(|w| infos[w.0].spots[w.1].areas.contains(&at)) {
                let (spot, eff) = (&infos[p].spots[s], &infos[p].effects[e]);
                if open(&spot.conds) && open(&eff.conds) && none_held_here(&st, spot) && !shut.contains(&Tgt::Spot(p, s)) {
                    step(land, Hop { kind: "page", chunk: spot.chunk, x: spot.x, z: spot.z, door: None, to: None, page: Some((p, s)), land: Some(land) }, &mut queue);
                }
            }
            if has(0x86) {
                for &(l, w) in docks.iter().filter(|(l, _)| *l == at) {
                    let (chunk, x, z) = dock_at[&(l, w)];
                    for &(l2, _) in docks.iter().filter(|(l2, w2)| *w2 == w && *l2 != at) {
                        step(l2, Hop { kind: "waterBug", chunk, x, z, door: None, to: dock_at.get(&(l2, w)).copied(), page: None, land: None }, &mut queue);
                    }
                }
            }
            if has(0x8B) && overworld.contains(&at) {
                for &g in goals.iter().filter(|g| overworld.contains(g)) {
                    step(g, Hop { kind: "fly", chunk: names.area_chunk.get(&g).copied().unwrap_or(legs[k].chunk), x: 0, z: 0, door: None, to: None, page: None, land: None }, &mut queue);
                }
            }
        }
        let mut hops = Vec::new();
        let mut at = to;
        while at != here {
            let Some((back, hop)) = prev.get(&at) else {
                gaps += 1;
                hops.push(Hop { kind: "gap", chunk: legs[k].chunk, x: legs[k].x, z: legs[k].z, door: None, to: None, page: None, land: None });
                break;
            };
            hops.push(hop.clone());
            at = *back;
        }
        hops.reverse();
        if let Some((t, h)) = timed {
            (to, found, hops) = (t, true, h);
        }
        if !found {
            hops = vec![Hop { kind: "gap", chunk: legs[k].chunk, x: legs[k].x, z: legs[k].z, door: None, to: None, page: None, land: None }];
        } else if let Some(h) = legs[k].aim.clone().filter(|_| scripted && legs[k].moved) {
            hops.push(h);
        }
        if loud && phase == 3 && scripted {
            println!("      to {} from area {here} at chunk {} ({}, {}), goals {goals:?}: {}", legs[k].page, st.chunk, st.x, st.z, hops.iter().map(|h| format!("{}@{}({},{})→{:?}", h.kind, h.chunk, h.x, h.z, h.land)).collect::<Vec<_>>().join(" "));
        }
        legs[k].hops = hops;
        if scripted {
            legs[k].from = to;
        }
        here = legs[k].ends.unwrap_or(to);
    }
    if scripted && !recorded && legs[0].hops.iter().any(|h| h.kind == "gap") {
        recorded = true;
        continue 'plan;
    }
    if scripted && legs[0].hops.iter().any(|h| h.kind == "gap") {
        reject = format!("{} ({}, chunk {}): no way there from chunk {} ({}, {})", legs[0].page, legs[0].place, legs[0].chunk, st.chunk, st.x, st.z);
        break 'plan;
    }
    if relaxed_only {
        let hops: usize = legs.iter().map(|l| l.hops.len()).sum();
        println!("\n{} as the search has it: {} facts, {} page visits, {} doors and rides between them ({} gaps), {} first-time door hops\n", if toys { "the ending with every Living Toy" } else { "the ending" }, needed.len(), legs.len(), hops, gaps, door_hops);
        if !quiet {
            list(&legs);
        }
        if let Some(out) = a.get(2).filter(|s| !s.starts_with("--")) {
            std::fs::write(out, serde_json::to_string_pretty(&legs).unwrap()).unwrap();
        }
        return;
    }
    if legs.is_empty() {
        break;
    }
    if trust {
        for leg in &legs {
            let mut l = leg.clone();
            (l.n, l.verified) = (route.len() + 1, false);
            route.push(l);
        }
        ended = "the ending (the last part not played)";
        break 'plan;
    }

    // ── The legs, as the game plays them ──
    for (li, leg) in legs.iter().enumerate() {
        let before = st.clone();
        let carried = carry.clone();
        let mut tr = std::mem::take(&mut carry);
        let mut hops: Vec<Hop> = Vec::new();
        let mut taken = 0;
        let mut fail: Option<(Tgt, Block)> = None;
        let mut aim: Option<Hop> = None;
        // The flags as they stood when he reached the stop itself, after the doors and scenes on the way.
        let mut seen: Option<Vec<bool>> = None;
        // A way the search took to be clear (a "pass") that he hasn't walked through yet.
        let mut passing: Option<usize> = None;
        let spot_tgt = Tgt::Spot(leg.page_ix, leg.spot_ix);
        let s = &infos[leg.page_ix].spots[leg.spot_ix];
        let pg = &graph.pages[leg.page_ix];
        let tgt_of = |hop: &Hop| match (hop.door, hop.page) {
            _ if scripted && hop.kind == "fly" => Tgt::Fly(hop.chunk, hop.x, hop.z),
            (Some(k), _) => Tgt::Door(k),
            (_, Some((p, sp))) => Tgt::Spot(p, sp),
            _ => spot_tgt,
        };
        // Start a page from one of its spots: walk into its box, or up to its person and talk.
        let visit = |st: &mut Exact, tr: &mut Trace, p: usize, sp: usize, ok: &dyn Fn(&Exact) -> bool| -> Result<(), Block> {
            let (s, pg) = (&infos[p].spots[sp], &graph.pages[p]);
            if s.half == BOX {
                return game.go(st, &Target::Box { chunk: s.chunk, x: s.x, z: s.z, half: BOX }, Some(ok), tr);
            }
            game.bring_pack(st, s.chunk, s.x as i32, s.z as i32, tr)?;
            // The person or thing must be where the search took it to be.
            let lv = game.live(st, s.chunk);
            // (Their walk may have taken them on from where they were placed.)
            let placed = |x: i16, z: i16| pack_at.get(&lv.pack).is_some_and(|&k| pg.slot.is_some_and(|sl| game.ladders[k][sl as usize].iter().any(|b| matches!(b.outcome, Outcome::Place { x: bx, z: bz, .. } if (bx, bz) == (x, z)))));
            match lv.actors.iter().find(|a| Some(a.slot as u32) == pg.slot).filter(|a| lv.pack == pg.pack && ((a.x, a.z) == (s.x, s.z) || placed(s.x, s.z))) {
                None => Err(Block::Gone(format!("{} isn't on chunk {} now", pg.id, s.chunk))),
                Some(a) => {
                    let reach = if a.solid { (a.r2 as f64).sqrt() as i32 + 48 } else { 64 };
                    game.go(st, &Target::Near { chunk: s.chunk, x: a.x, z: a.z, reach }, None, tr).map(|()| {
                        game.play(st, p, Some(ok), tr);
                        game.settle(st, tr);
                    })
                }
            }
        };
        let mut hi = 0;
        while hi < leg.hops.len() {
            let hop = &leg.hops[hi];
            hi += 1;
            let r = match hop.kind {
                "pass" => {
                    passing = hop.door;
                    Ok(())
                }
                "door" | "hotspot" | "key" => game.go(&mut st, &Target::Box { chunk: hop.chunk, x: hop.x, z: hop.z, half: half_of(hop.kind) }, None, &mut tr),
                "page" => {
                    let (p, sp) = hop.page.expect("a page hop's page");
                    let r = visit(&mut st, &mut tr, p, sp, &|e: &Exact| area_at(e.chunk, e.x, e.z) == hop.land);
                    if r.is_ok() {
                        hops.push(hop.clone());
                        tr.trail.push((2, vec![(hop.chunk, hop.x, hop.z)]));
                    }
                    r
                }
                "waterBug" => match hop.to {
                    Some((c, x, z)) if st.flags[0x86] => game.go(&mut st, &Target::Near { chunk: hop.chunk, x: hop.x, z: hop.z, reach: 64 }, None, &mut tr).and_then(|()| {
                        let (i, j) = game.stand(c, x as i32, z as i32, 64).ok_or(Block::Gone("no ground at the landing".into()))?;
                        tr.time.doors += T_RIDE + game.far((hop.chunk, hop.x as i32, hop.z as i32), (c, x as i32, z as i32)) / WALK_PER;
                        st.pack = game.pack_land(&st, c);
                        (st.chunk, st.x, st.z) = (c, (i as i32 * 16 - 0x800) as i16, (j as i32 * 16 - 0x800) as i16);
                        st.seen.clone_from(&st.flags);
                        Ok(())
                    }),
                    _ => Err(Block::Gone("no water bug yet".into())),
                },
                // On the Baby's back to the ground nearest the door or the stop he makes for, in its area.
                "fly" if st.flags[0x8B] && !st.flags[0xF0] => {
                    let (tc, tx, tz) = hop.to.unwrap_or((s.chunk, s.x, s.z));
                    let into = hop.land.unwrap_or(leg.from);
                    match landing(tc, tx, tz, into, scripted).filter(|_| can_rise(st.chunk, st.x as i32, st.z as i32)) {
                        Some((lc, lx, lz)) => {
                            if phase == 3 {
                                println!("   ✈ from chunk {} ({}, {}) to chunk {lc} ({lx}, {lz}), for chunk {tc} ({tx}, {tz}): {} units", st.chunk, st.x, st.z, game.far((st.chunk, st.x as i32, st.z as i32), (lc, lx as i32, lz as i32)));
                            }
                            tr.time.fly += T_FLY + game.far((st.chunk, st.x as i32, st.z as i32), (lc, lx as i32, lz as i32)) / FLY_PER;
                            tr.trail.push((4, vec![(lc, lx, lz)]));
                            st.pack = game.pack_land(&st, lc);
                            (st.chunk, st.x, st.z) = (lc, lx, lz);
                            st.seen.clone_from(&st.flags);
                            Ok(())
                        }
                        None => {
                            if phase == 3 {
                                println!("   ✗ no flight from chunk {} ({}, {}) for chunk {tc} ({tx}, {tz}): {}", st.chunk, st.x, st.z, if can_rise(st.chunk, st.x as i32, st.z as i32) { "nowhere to come down" } else { "he can't take off there" });
                            }
                            Err(Block::Gone("nowhere to take off or to land".into()))
                        }
                    }
                }
                _ => Ok(()),
            };
            hops.extend(tr.doors[taken..].iter().map(|&(chunk, x, z)| Hop { kind: "door", chunk, x, z, door: None, to: None, page: None, land: None }));
            taken = tr.doors.len();
            if matches!(hop.kind, "waterBug" | "fly") && r.is_ok() {
                hops.push(hop.clone());
                if hop.kind == "waterBug" {
                    tr.trail.push((3, vec![(hop.chunk, hop.x, hop.z)]));
                }
            }
            // Through the door, but a scene on the far side may have taken him on.
            let lands = match hop.kind {
                "pass" => None,
                "page" => hop.land,
                _ => hop.door.and_then(|k| doors[k].arrive),
            };
            let r = match r {
                Ok(()) if lands.is_some() && area_at(st.chunk, st.x, st.z) != lands => Err(Block::Moved(format!("past the {} on chunk {} the game took him on", hop.kind, hop.chunk))),
                r => r,
            };
            match r {
                Ok(()) => {
                    if hop.kind != "pass" {
                        passing = None;
                    }
                }
                Err(Block::Moved(w)) => {
                    // Something took him elsewhere: on with the leg if that is where it was heading anyway.
                    let here = area_at(st.chunk, st.x, st.z);
                    let ahead = (hi - 1..leg.hops.len()).rev().find(|&j| here.is_some() && (leg.hops[j].land == here || leg.hops[j].door.is_some_and(|k| doors[k].arrive == here)));
                    if here == Some(leg.from) {
                        (hi, passing) = (leg.hops.len(), None);
                    } else if let Some(j) = ahead {
                        (hi, passing) = (j + 1, None);
                    } else if scripted && recorded {
                        // On with what he did next the first time.
                    } else {
                        (fail, aim) = (Some((tgt_of(hop), Block::Moved(w))), Some(hop.clone()));
                        break;
                    }
                }
                Err(b) => {
                    (fail, aim) = (Some((tgt_of(hop), b)), Some(hop.clone()));
                    break;
                }
            }
        }
        // The game may have played it for him on the way (a door that lands him in its box).
        let got = |e: &Exact| leg.wants.iter().any(|w| !holds(&before, w) && holds(e, w));
        if fail.is_none() && !got(&st) && !(scripted && leg.moved && leg.aim.is_some()) {
            let ok = |e: &Exact| leg.wants.iter().all(|w| holds(e, w));
            seen = Some(st.flags.clone());
            let r = visit(&mut st, &mut tr, leg.page_ix, leg.spot_ix, &ok);
            match r {
                Err(b) => fail = Some((spot_tgt, b)),
                Ok(()) if got(&st) => {}
                // The game took it another way: that is what happened, if anything did.
                Ok(()) if st.flags != before.flags || st.items != before.items || st.chunk != before.chunk => {
                    if !quiet {
                        println!("   ~ {} gave something else than {}", pg.id, leg.gives.join("; "));
                    }
                }
                Ok(()) => fail = Some((Tgt::Effect(leg.page_ix, leg.effect_ix), Block::Gone(format!("{} didn't give {}", pg.id, leg.gives.join("; "))))),
            }
        }
        if scripted {
            let taken_on = matches!(fail, Some((_, Block::Moved(_))));
            if taken_on && (leg.moved || got(&st)) {
                // Taken on as the first time, or taken on with what the stop was for.
                fail = None;
            } else if leg.moved && !(leg.aim.is_none() && fail.is_none()) {
                // The game didn't take him on this time: the stop is nothing now.
                st = before;
                carry = carried;
                if !quiet {
                    println!("   · {} ({}, chunk {}): the game doesn't take him on this time", leg.page, leg.place.chars().take(20).collect::<String>(), leg.chunk);
                }
                script.as_mut().unwrap().remove(si);
                snaps_new.truncate(si);
                shift += 1;
                (retries, recorded) = (0, false);
                shut.clear();
                continue 'plan;
            }
        }
        if let Some((tgt, block)) = fail {
            // Where it happened; he is back where the leg began unless the game moved him on.
            let at = std::mem::replace(&mut st, before.clone());
            if scripted {
                // A list played again learns nothing: another way round, or the list fails.
                retries += 1;
                match &block {
                    Block::Moved(_) if !recorded && retries <= 6 => {
                        st = at;
                        carry = tr;
                    }
                    _ if !recorded && retries <= 14 && tgt != spot_tgt && !matches!(tgt, Tgt::Effect(..)) => {
                        shut.insert(tgt);
                        carry = carried;
                    }
                    _ if !recorded => {
                        // No way round by what holds now: the doors he took the first time.
                        recorded = true;
                        carry = carried;
                    }
                    b => {
                        let why = match b {
                            Block::Gone(w) | Block::Moved(w) => w.clone(),
                            Block::Scene { page, .. } => format!("scene {} turns him back", graph.pages[*page].id),
                            Block::Actor { pack, slots, .. } => format!("npc/{pack} actor {:?} in the way", slots.iter().map(|s| s.1).collect::<Vec<_>>()),
                        };
                        reject = format!("{} ({}, chunk {}): {why}", leg.page, leg.place, leg.chunk);
                        break 'plan;
                    }
                }
                continue 'plan;
            }
            let tries = {
                let n = failed.entry((before.flags.clone(), before.chunk, tgt)).or_insert(0);
                *n += 1;
                *n
            };
            fails += u32::from(!matches!(block, Block::Moved(_)) || tries > 1);
            let fact_of = |pack: u16, c: u16| match c {
                1..=511 => Some(fact_in(pack, c)),
                0 | 512..=999 => None,
                c => Some(Fact::Item(c - 1000)),
            };
            let name = format!("{} ({}, chunk {}) [{}]", leg.page, leg.place.chars().take(20).collect::<String>(), leg.chunk, leg.hops.iter().map(|h| format!("{}@{}", h.kind, h.chunk)).collect::<Vec<_>>().join(" "));
            match &block {
                Block::Moved(w) if tries == 1 => {
                    if !quiet {
                        println!("   ↷ {name}: {w} · he goes on from chunk {} ({}, {})", at.chunk, at.x, at.z);
                    }
                    hops.extend(tr.doors[taken..].iter().map(|&(chunk, x, z)| Hop { kind: "door", chunk, x, z, door: None, to: None, page: None, land: None }));
                    st = at;
                    // A stop of its own: the game's doing, on the way to the one he set out for.
                    let newly = |lo: usize, hi: usize| (lo..hi).find(|&n| st.flags[n] && !before.flags[n]).map(|n| n as u16);
                    let mut done = leg.clone();
                    done.n = route.len() + 1;
                    done.moved = !leg.wants.iter().any(|w| !holds(&before, w) && holds(&st, w));
                    done.aim = aim;
                    if done.moved {
                        done.gives = vec![format!("the game takes him on ({w})")];
                    }
                    done.hops = hops;
                    done.battles = tr.battles.clone();
                    done.also = tr.scenes.iter().map(|&p| graph.pages[p].id.clone()).collect();
                    done.done = newly(0x40, 0xF0).or_else(|| newly(0x100, 512));
                    done.scratch = newly(1, 0x40);
                    done.path = thin(&tr.pts);
                    done.trail = tr.trail.clone();
                    done.time = tr.time;
                    route.push(done);
                    after.push((st.flags.clone(), st.items.clone(), st.chunk, st.x, st.z));
                    carry = Trace::default();
                    lesson = None;
                    continue 'plan;
                }
                Block::Gone(w) | Block::Moved(w) => {
                    carry = carried;
                    let kill = li == 0 || tries >= 2;
                    if kill {
                        lesson = Some(((doors.clone(), infos.clone(), docks.clone(), dock_at.clone(), overworld.clone(), gates.clone(), splits.borrow().clone(), next), leg.clone(), before.clone(), w.clone()));
                    }
                    if !quiet {
                        println!("   ✗ {name}: {w}{}", if kill { " · shut" } else { "" });
                    }
                    if kill {
                        match tgt {
                            Tgt::Door(k) => doors[k].conds.push(NEVER),
                            Tgt::Spot(p, sp) => infos[p].spots[sp].conds.push(NEVER),
                            Tgt::Effect(p, e) => infos[p].effects[e].conds.push(NEVER),
                            Tgt::Fly(..) => {}
                        }
                    }
                }
                Block::Scene { .. } | Block::Actor { .. } => {
                    carry = carried;
                    lesson = Some(((doors.clone(), infos.clone(), docks.clone(), dock_at.clone(), overworld.clone(), gates.clone(), splits.borrow().clone(), next), leg.clone(), before.clone(), "someone or something stands in the way".to_string()));
                    let (mut alts, why, walls, own, but): (Vec<Fact>, String, Boxes, Boxes, Vec<(u16, usize)>) = match &block {
                        Block::Scene { pack, group, rung, page, walls, own } => {
                            let bp = &graph.pages[*page];
                            let mut alts: Vec<Fact> = game.groups[pack_at[pack]][*group].rungs[..*rung].iter().filter(|r| !game.has(&at, r.flag)).filter_map(|r| fact_of(*pack, r.flag)).collect();
                            alts.extend(bp.tests.iter().filter(|&&t| (1..512).contains(&t) && !at.flags[t as usize]).filter_map(|&t| fact_of(bp.pack, t)));
                            (alts, format!("scene {} turns him back", bp.id), walls.clone(), own.clone(), Vec::new())
                        }
                        Block::Actor { pack, slots, free } => (free.iter().filter_map(|&c| fact_of(*pack, c)).collect(), format!("npc/{pack} actor {:?} in the way", slots.iter().map(|s| s.1).collect::<Vec<_>>()), Vec::new(), Vec::new(), slots.clone()),
                        _ => unreachable!(),
                    };
                    alts.sort_unstable();
                    alts.dedup();
                    let g = Fact::Gate(gates.len() as u32);
                    let until = if alts.is_empty() { "for good".to_string() } else { format!("until one of {:?}", alts.iter().map(|f| names.fact(f)).collect::<Vec<_>>()) };
                    gates.push(alts);
                    let cur = area_at(at.chunk, at.x, at.z);
                    // A way taken to be clear that wasn't: it needs this too.
                    if let Some(k) = passing.filter(|&k| cur.is_some() && doors[k].arrive != cur) {
                        doors[k].conds.push(g);
                        doors[k ^ 1].conds.push(g);
                        if !quiet {
                            println!("   ✗ {name}: {why} · the way past stays shut {until}");
                        }
                        continue 'plan;
                    }
                    // What it hides: all he could reach with it gone that he can't now.
                    let from = game.stand(at.chunk, at.x as i32, at.z as i32, 192).map(|(i, j)| (at.chunk, i, j));
                    let (near, far) = match from {
                        Some(from) => {
                            let both: Boxes = walls.iter().chain(&own).copied().collect();
                            (game.flood(&at, from, &both, &[]), game.flood(&at, from, &walls, &but))
                        }
                        None => Default::default(),
                    };
                    let mut set: Flood = HashMap::new();
                    for (c, v) in &far {
                        let w: Vec<u64> = v.iter().enumerate().map(|(k, b)| b & !near.get(c).map_or(0, |n| n[k])).collect();
                        if w.iter().any(|b| *b != 0) {
                            set.insert(*c, w);
                        }
                    }
                    let hidden = |chunk: u16, x: i16, z: i16, half: i32| box_in(&set, chunk, x, z, half) && !box_in(&near, chunk, x, z, half);
                    let behind = match tgt {
                        Tgt::Door(k) => hidden(doors[k].chunk, doors[k].x, doors[k].z, half_of(doors[k].kind)),
                        Tgt::Spot(p, sp) => {
                            let t = &infos[p].spots[sp];
                            hidden(t.chunk, t.x, t.z, t.half)
                        }
                        Tgt::Effect(..) | Tgt::Fly(..) => false,
                    };
                    let Some(cur) = cur.filter(|_| behind && tries < 3) else {
                        if tries >= 3 {
                            match tgt {
                                Tgt::Door(k) => doors[k].conds.push(NEVER),
                                Tgt::Spot(p, sp) => infos[p].spots[sp].conds.push(NEVER),
                                Tgt::Effect(p, e) => infos[p].effects[e].conds.push(NEVER),
                            Tgt::Fly(..) => {}
                            }
                        }
                        // Not cleanly behind it: only what he was after waits for it.
                        match tgt {
                            Tgt::Door(k) => doors[k].conds.push(g),
                            Tgt::Spot(p, sp) => infos[p].spots[sp].conds.push(g),
                            Tgt::Effect(p, e) => infos[p].effects[e].conds.push(g),
                            Tgt::Fly(..) => {}
                        }
                        if !quiet {
                            println!("   ✗ {name}: {why} · shut {until}");
                        }
                        continue 'plan;
                    };
                    let new = next;
                    next += 1;
                    let mut moved = 0;
                    for d in doors.iter_mut() {
                        let half = half_of(d.kind);
                        if d.kind != "pass" {
                            if let Some(p) = d.from.iter().position(|a| *a == cur) {
                                if box_in(&set, d.chunk, d.x, d.z, half) {
                                    moved += 1;
                                    if box_in(&near, d.chunk, d.x, d.z, half) { d.from.push(new) } else { d.from[p] = new }
                                }
                            }
                            if d.arrive == Some(cur) && pt_in(&set, d.to, d.tx, d.tz, 64) {
                                d.arrive = Some(new);
                            }
                        }
                    }
                    for info in infos.iter_mut() {
                        for t in info.spots.iter_mut() {
                            if let Some(p) = t.areas.iter().position(|a| *a == cur) {
                                if box_in(&set, t.chunk, t.x, t.z, t.half) {
                                    moved += 1;
                                    if box_in(&near, t.chunk, t.x, t.z, t.half) { t.areas.push(new) } else { t.areas[p] = new }
                                }
                            }
                        }
                        for e in info.effects.iter_mut() {
                            match &mut e.does {
                                Does::Warp { chunk, x, z, area: Some(a) } if *a == cur && pt_in(&set, *chunk, *x, *z, 192) => *a = new,
                                Does::Walk { areas, .. } => {
                                    for t in areas.iter_mut().filter(|t| t.1 == cur) {
                                        if pt_in(&set, t.2, t.3, t.4, 192) {
                                            t.1 = new;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    for (l, w) in docks.clone().into_iter().filter(|d| d.0 == cur) {
                        let (c, x, z) = dock_at[&(l, w)];
                        if pt_in(&set, c, x, z, 64) {
                            docks.remove(&(l, w));
                            docks.insert((new, w));
                            dock_at.remove(&(l, w));
                            dock_at.insert((new, w), (c, x, z));
                        }
                    }
                    if overworld.contains(&cur) {
                        overworld.insert(new);
                    }
                    for (a, b) in [(cur, new), (new, cur)] {
                        doors.push(Door { pack: 0, chunk: at.chunk, x: at.x, z: at.z, to: at.chunk, tx: at.x, tz: at.z, kind: "pass", from: vec![a], arrive: Some(b), conds: vec![g], dead: Vec::new() });
                    }
                    debug_assert!(doors.len() % 2 == pass_base % 2);
                    splits.borrow_mut().push(Split { of: cur, new, set });
                    if moved == 0 {
                        // Nothing lay behind it but what he was after.
                        match tgt {
                            Tgt::Door(k) => doors[k].conds.push(g),
                            Tgt::Spot(p, sp) => infos[p].spots[sp].conds.push(g),
                            Tgt::Effect(p, e) => infos[p].effects[e].conds.push(g),
                            Tgt::Fly(..) => {}
                        }
                    }
                    if !quiet {
                        println!("   ✗ {name}: {why} · {moved} doors and spots behind it wait {until}");
                    }
                }
            }
            continue 'plan;
        }
        hops.extend(tr.doors[taken..].iter().map(|&(chunk, x, z)| Hop { kind: "door", chunk, x, z, door: None, to: None, page: None, land: None }));
        // The flag that tells the game's arrow this stop is behind him: the one the stop is for, or else the first
        // its own visit set. Not one a scene on the way set (the lowest newly set, as it was): the arrow moved on
        // at that scene, with the stop still ahead. 0x071 at the Warp Gates' hub did that to the helmet's guardian.
        let since = seen.as_ref().unwrap_or(&before.flags);
        let first = |lo: usize, hi: usize| (lo..hi).find(|&n| st.flags[n] && !since[n]).map(|n| n as u16);
        let new = |n: u16| st.flags[n as usize] && !before.flags[n as usize];
        let own = leg.wants.iter().find_map(|w| match *w {
            Fact::Flag(n) if ((0x40..0xF0).contains(&n) || (0x100..512).contains(&n)) && new(n) => Some(n),
            _ => None,
        });
        let own_scratch = leg.wants.iter().find_map(|w| match *w {
            Fact::Scratch(_, n) if st.flags[n as usize] && !since[n as usize] => Some(n),
            _ => None,
        });
        let mut done = leg.clone();
        done.n = route.len() + 1;
        done.hops = hops;
        done.battles = tr.battles.clone();
        done.also = tr.scenes.iter().filter(|&&p| p != leg.page_ix).map(|&p| graph.pages[p].id.clone()).collect();
        done.done = own.or_else(|| first(0x40, 0xF0)).or_else(|| first(0x100, 512));
        done.scratch = own_scratch.or_else(|| first(1, 0x40));
        done.path = thin(&tr.pts);
        done.trail = tr.trail.clone();
                    done.time = tr.time;
        if !quiet {
            println!("   ✓ {:3}. {} ({}, chunk {}) → {}", done.n, done.page, done.place.chars().take(20).collect::<String>(), done.chunk, done.gives.join("; "));
        }
        route.push(done);
        if scripted {
            si += 1;
            (retries, recorded) = (0, false);
            shut.clear();
        }
        lesson = None;
        after.push((st.flags.clone(), st.items.clone(), st.chunk, st.x, st.z));
        if st.goal {
            ended = "the ending";
            break 'plan;
        }
    }
    }

    replays += u32::from(phase > 0);
    let reached = ended == "the ending";
    let number = |legs: &mut [Leg]| {
        for (n, l) in legs.iter_mut().enumerate() {
            l.n = n + 1;
        }
    };
    if phase == 0 {
        // A round that ends in the very state it began in did nothing: cut it.
        let played = after.len();
        let mut keep = vec![true; route.len()];
        let mut i = 0;
        while i < played {
            match (i + 1..played).rev().find(|&j| after[j] == after[i]) {
                Some(j) => {
                    keep[i + 1..=j].fill(false);
                    i = j + 1;
                }
                None => i += 1,
            }
        }
        let cut = keep.iter().filter(|k| !**k).count();
        let mut k = 0;
        route.retain(|_| {
            k += 1;
            keep[k - 1]
        });
        number(&mut route);
        let played = played - cut;
        println!("\nfirst run: {} stops to {ended} after {plans} plans, {fails} legs failed on the way; {} played ({cut} cut as rounds that changed nothing), {forced} taken on the search's word where the simulator couldn't play them, {} more from the search alone at the end", route.len(), played - forced, route.len() - played);
        if !(trim && reached && forced == 0 && route.len() == played) {
            break;
        }
        explored = route.clone();
        cur = route[route0.len()..].to_vec();
        phase = 1;
        continue;
    }
    if phase == 1 {
        if !reached {
            println!("played again from the start the list fails at {reject}: it stays as first found");
            (route, ended) = (explored.clone(), "the ending");
            break;
        }
        cur = route[route0.len()..].to_vec();
        snaps = std::mem::take(&mut snaps_new);
        println!("played again from the start: {} stops reach the ending, {} by the clock ({:.0} s so far)", cur.len(), clock(total(&cur)), clock_.elapsed().as_secs_f32());
        (phase, drop_ix) = (if snaps.len() == cur.len() { 2 } else { 3 }, 0);
        continue;
    }
    if phase == 2 {
        // A stop the ending is reached without goes, unless the way round it takes longer than the stop did.
        let (new, old) = (total(&route[route0.len()..]), total(&cur));
        if reached && !by_doors && new > old + T_SPARE {
            let l = &cur[drop_ix];
            println!("   = {} ({}, chunk {}) stays: the ending is reached without it, but {} later", l.page, l.place.chars().take(20).collect::<String>(), l.chunk, clock(new - old));
            drop_ix += 1;
        } else if reached {
            let l = &cur[drop_ix];
            if !quiet {
                println!("   − without {} ({}, chunk {}) → {}: still to the ending", l.page, l.place.chars().take(20).collect::<String>(), l.chunk, l.gives.join("; "));
            }
            cur = route[route0.len()..].to_vec();
            snaps = std::mem::take(&mut snaps_new);
            dropped += 1;
            if snaps.len() != cur.len() {
                println!("the states and the stops fell out of step ({} and {}): no more is dropped", snaps.len(), cur.len());
                phase = 3;
                continue;
            }
        } else {
            drop_ix += 1;
        }
        if drop_ix >= cur.len() {
            sweeps += 1;
            if dropped > 0 && sweeps < 4 {
                println!("sweep {sweeps}: {dropped} stops dropped, {} left ({:.0} s so far)", cur.len(), clock_.elapsed().as_secs_f32());
                (drop_ix, dropped) = (0, 0);
            } else {
                println!("trimmed to {} stops: {} by the clock ({:.0} s so far)", cur.len(), clock(total(&cur)), clock_.elapsed().as_secs_f32());
                phase = 3;
                if let Some(m) = next_move(&cur, &snaps, (0, 1, 0)).filter(|_| order && snaps.len() == cur.len()) {
                    (phase, mv, fallback) = (4, m, Some(cur.clone()));
                }
            }
        }
        continue;
    }
    if phase == 4 {
        // Another order: kept when the ending is still reached, and sooner.
        tried += 1;
        let (new, old) = (total(&route[route0.len()..]), total(&cur));
        if reached && new < old && snaps_new.len() == route.len() - route0.len() {
            let (i, b, d) = mv;
            let name = |l: &Leg| format!("{} ({})", l.page, l.place.chars().take(16).collect::<String>());
            println!("   ⇄ {} {} after {}: {} sooner", if b == 1 { "stop".to_string() } else { format!("{b} stops from") }, name(&cur[i]), name(&cur[i + b + d - 1]), clock(old - new));
            cur = route[route0.len()..].to_vec();
            snaps = std::mem::take(&mut snaps_new);
            moves += 1;
        }
        match next_move(&cur, &snaps, mv) {
            Some(m) => mv = m,
            None => {
                order_sweeps += 1;
                println!("order sweep {order_sweeps}: {tried} orders played, {moves} kept, {} by the clock ({:.0} s so far)", clock(total(&cur)), clock_.elapsed().as_secs_f32());
                match next_move(&cur, &snaps, (0, 1, 0)).filter(|_| moves > 0 && order_sweeps < 3) {
                    Some(m) => (mv, moves, tried) = (m, 0, 0),
                    None => phase = 3,
                }
            }
        }
        continue;
    }
    if !reached {
        if let Some(f) = fallback.take() {
            println!("the new order fails when played whole, at {reject}: back to the order before");
            cur = f;
            continue;
        }
    }
    if !reached {
        println!("what is left fails when played whole, at {reject}: the list stays as first found");
        route = explored.clone();
    }
    ended = "the ending";
    println!("\n{} stops of the first run's {} were detours: {replays} replays, {:.0} s", explored.len().saturating_sub(route.len()), explored.len(), clock_.elapsed().as_secs_f32());
    break;
    }
    for (n, l) in route.iter_mut().enumerate() {
        l.n = n + 1;
    }
    let battles: usize = route.iter().map(|l| l.battles.len()).sum();
    let doors_taken: usize = route.iter().map(|l| l.hops.len()).sum();
    println!("\nthe route as the game plays it, to {ended}: {} stops, {doors_taken} doors and rides, {battles} battles, after {plans} plans\n", route.len());
    let mut sum = Time::default();
    for l in &route {
        sum.add(&l.time);
    }
    // The drawn line is what he follows: straighter than the lattice's eight directions.
    let mut drawn = 0f64;
    for (kind, pts) in route.iter().flat_map(|l| &l.trail) {
        if *kind == 0 {
            for w in pts.windows(2) {
                let (a, b) = ((w[0].0, w[0].1 as i32, w[0].2 as i32), (w[1].0, w[1].1 as i32, w[1].2 as i32));
                drawn += match game.apart(a, b) {
                    Some((dx, dz)) => ((dx * dx + dz * dz) as f64).sqrt(),
                    None => 0.0,
                };
            }
        }
    }
    let flights = route.iter().flat_map(|l| &l.trail).filter(|t| t.0 == 4).count();
    println!("by the clock: {} ({} frames): on foot {} ({} units by the lattice{}), {} flights {}, doors and rides {}, scenes {}, battles {}\n", clock(sum.all()), sum.all(), clock(sum.walked / WALK_PER), sum.walked, if drawn > 0.0 { format!(", {:.0} along the drawn line", drawn) } else { String::new() }, flights, clock(sum.fly), clock(sum.doors), clock(sum.scenes), clock(sum.battles));
    list(&route);
    if let Some(out) = a.get(2).filter(|s| !s.starts_with("--")) {
        std::fs::write(out, serde_json::to_string_pretty(&route).unwrap()).unwrap();
    }
}
