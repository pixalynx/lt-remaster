//! Waypoints for a route through the game (screen 25, Pathfinder): an arrow by the compass that points to the
//! next spot of the route, and a ribbon of light on the ground along the way there.
//!
//! The game code is the decomp's `mods/waypoint/` (its `way.h` explains it), built by its
//! `waypoint.py` into `data/waypoint.json`. [`set`] appends that code to `ovr/1` with a route, byte
//! for byte as the script's `--ovr` does: the head of `Fmv_PlayerTask` jumps to a stub, which copies
//! the code and the route into pieces of main the game never reaches. Those pieces are the USA
//! release's own, so a base that moves main can't have it, and neither can a title program that
//! already starts another add-on from that head ([`super::title_live`], the Darkbeat menus).
//!
//! A route is a list of [`Waypoint`]s in the order he meets them. Each is one spot in the game: the
//! arrow points at it until it is behind him, and how the game tells that depends on its [`Kind`].
//! The way he walks to it is the waypoint's `line`, which the ribbon follows.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::{EditError, Result};
use crate::layout::Layout;
use crate::movie::OVR01_VADDR;

/// What a waypoint is, which is how the game knows it is behind him.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// A door, a dock, a spot that takes him somewhere: he was at it and is suddenly elsewhere.
    #[default]
    Door,
    /// A scene or a talk: its story flag is set. Without one (0), it is a door.
    Scene,
    /// A place to come down at after a flight: the arrow is gold, and no line leads there.
    Land,
    /// A point to reach, with nothing to do there: he is within 96 units of it.
    Reach,
}

/// One spot of a route.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Waypoint {
    pub kind: Kind,
    pub chunk: u16,
    /// Chunk-local. The game keeps a spot to 16 units.
    pub x: i16,
    pub z: i16,
    /// A scene's story flag; 0 for none, and for every other kind.
    pub flag: u16,
    /// For the list. The game shows no words.
    pub name: String,
    /// The way he walks to it: `[chunk, x, z]` points, the first where he comes in. The ribbon
    /// follows it; empty, it runs straight.
    pub line: Vec<[i32; 3]>,
}

/// A route, and what of it the game draws.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Route {
    /// 1 the arrow, 2 the numbers beside it, 4 the ribbon on the ground, added up.
    pub show: u16,
    pub waypoints: Vec<Waypoint>,
}

impl Default for Route {
    fn default() -> Self {
        Self { show: 7, waypoints: Vec::new() }
    }
}

/// How much of the game's room a route takes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub spots: usize,
    /// Scenes, landing places and points to reach: each has a place in a table of `max_stops`.
    pub stops: usize,
    pub max_stops: usize,
    /// Bends of the ribbon, after thinning.
    pub turns: usize,
    /// Spots and turns together, of `room`.
    pub bytes: usize,
    pub room: usize,
    /// Every line is kept within this far of the walked one, so that the route fits; 0 = as walked.
    pub smooth: u32,
    /// Lines with more bends than a spot can have (31), which keep the ones that matter most.
    pub thinned: Vec<Thinned>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thinned {
    /// Which waypoint, from 0.
    pub waypoint: usize,
    /// Its line stays within this far of the walked one.
    pub within: u32,
}

/// What [`read`] finds on a title program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub spots: u16,
    pub stops: u16,
    pub show: u16,
    /// Its code isn't what [`set`] writes now: saving the route again brings it up to date.
    pub outdated: bool,
}

/// `data/waypoint.json` (`mods/waypoint/waypoint.py` in the decomp).
#[derive(Deserialize)]
struct Patch {
    /// Where it goes: the end of the game's own OVR01.
    at: u32,
    head: Head,
    retail: Head,
    /// Where `struct Route` and the stub's list of what to copy where are in the code.
    route: usize,
    copies: usize,
    stops: usize,
    /// Each piece of memory the route may take, in the order they fill.
    free: Vec<(u32, u32)>,
    code: String,
}

/// The first two words of `Fmv_PlayerTask`; `retail`'s also has where in the code they go.
#[derive(Deserialize)]
struct Head {
    va: u32,
    words: [u32; 2],
    #[serde(default)]
    at: usize,
}

fn patch() -> &'static Patch {
    static P: OnceLock<Patch> = OnceLock::new();
    P.get_or_init(|| serde_json::from_str(include_str!("../../data/waypoint.json")).expect("data/waypoint.json"))
}

const MAGIC: &[u8] = b"WAYP";
/// `way_stub.s`: the version of `struct Route` and of the route's words.
const VERSION: u32 = 4;
/// `way.h`.
const STOP: u32 = 1 << 26;
const LAND: u16 = 0xFFFF;
const PASS: u16 = 0xFFFE;
const PIECES: usize = 8;
const MAX_TURNS: usize = 31;
/// `struct Route` up to its flags: two counts, the spots' address, the pieces' addresses and counts,
/// the count of stops.
const ROUTE_HEAD: usize = 4 + 4 + PIECES * 4 + PIECES * 2 + 2;
/// The stub's list has room for the spots and the pieces, three words each, and a zero.
const COPIES: usize = (PIECES + 1) * 12 + 4;
/// The overworld's maps, and the way round it (as far in z: 18 rows of 4096).
const GRID: i32 = 324;
const ROUND: i32 = 36 * 2048;
/// A spot's map is ten bits.
const MAPS: u16 = 1 << 10;

fn bad(code: &'static str, m: impl Into<String>) -> EditError {
    EditError::new(code, m)
}

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |w| u32::from_le_bytes(w.try_into().expect("4 bytes")))
}

fn half(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |w| u16::from_le_bytes(w.try_into().expect("2 bytes")))
}

fn put(b: &mut [u8], at: usize, w: u32) {
    b[at..at + 4].copy_from_slice(&w.to_le_bytes());
}

fn put_half(b: &mut [u8], at: usize, w: u16) {
    b[at..at + 2].copy_from_slice(&w.to_le_bytes());
}

/// The game's own OVR01 ends here.
fn end() -> usize {
    (patch().at - OVR01_VADDR) as usize
}

fn head(ovr01: &[u8]) -> [u32; 2] {
    let at = (patch().head.va - OVR01_VADDR) as usize;
    [word(ovr01, at), word(ovr01, at + 4)]
}

/// The code as built, with no route.
fn code() -> Vec<u8> {
    let p = patch();
    let mut out: Vec<u8> = p.code.as_bytes().chunks(2).map(|h| u8::from_str_radix(std::str::from_utf8(h).expect("hex"), 16).expect("hex")).collect();
    for (k, w) in p.retail.words.iter().enumerate() {
        put(&mut out, p.retail.at + k * 4, *w);
    }
    out
}

/* ───────────────────────── The line ───────────────────────── */

/// From one point to another, the short way round on the overworld. None: two maps with no way to
/// tell how they lie.
pub(super) fn step(a: [i32; 3], b: [i32; 3]) -> Option<(i32, i32)> {
    if a[0] == b[0] {
        return Some((b[1] - a[1], b[2] - a[2]));
    }
    if a[0] >= GRID || b[0] >= GRID || a[0] < 0 || b[0] < 0 {
        return None;
    }
    let world = |p: [i32; 3]| ((p[0] % 36) * 2048 + p[1], -(p[0] / 36 * 2 + (p[0] & 1)) * 4096 + p[2]);
    let ((ax, az), (bx, bz)) = (world(a), world(b));
    let wrap = |d: i32| (d + ROUND / 2).rem_euclid(ROUND) - ROUND / 2;
    Some((wrap(bx - ax), wrap(bz - az)))
}

/// `v / 16` to the nearest, a half to the even one (as the script rounds).
fn round16(v: i32) -> i32 {
    let (q, r) = (v.div_euclid(16), v.rem_euclid(16));
    if r > 8 || r == 8 && q & 1 == 1 {
        q + 1
    } else {
        q
    }
}

/// Douglas-Peucker: the points of a line that keep it within `tol` of itself. The ends stay.
fn thin(pts: &[(i32, i32)], tol: i64) -> Vec<(i32, i32)> {
    kept(pts, tol).into_iter().map(|i| pts[i]).collect()
}

/// [`thin`], as which points stay.
pub(super) fn kept(pts: &[(i32, i32)], tol: i64) -> Vec<usize> {
    if pts.len() < 3 {
        return (0..pts.len()).collect();
    }
    let ((ax, az), (bx, bz)) = (pts[0], pts[pts.len() - 1]);
    let (dx, dz) = ((bx - ax) as i64, (bz - az) as i64);
    let n2 = dx * dx + dz * dz;
    // How far a point is from the straight line, times that line's length; from the ends, squared,
    // when the two are one point.
    let far = |&(x, z): &(i32, i32)| {
        let (px, pz) = ((x - ax) as i64, (z - az) as i64);
        if n2 != 0 {
            (px * dz - pz * dx).abs()
        } else {
            px * px + pz * pz
        }
    };
    let (mut k, mut most) = (1, -1);
    for (i, p) in pts[1..pts.len() - 1].iter().enumerate() {
        if far(p) > most {
            (k, most) = (i + 1, far(p));
        }
    }
    let (most, tol2) = (most as i128, (tol as i128) * (tol as i128));
    let within = if n2 != 0 { most * most <= tol2 * n2 as i128 } else { most <= tol2 };
    if within {
        return vec![0, pts.len() - 1];
    }
    let mut out = kept(&pts[..=k], tol);
    out.pop();
    out.extend(kept(&pts[k..], tol).into_iter().map(|i| i + k));
    out
}

/// The turns of a walk to a spot, as `way.h` has them: each as far from the next, in steps of 16,
/// the last from the spot; and how far from the walked line they stay. The first point is where he
/// comes in, and the last is left out when it is at the spot.
fn turns(stroke: &[[i32; 3]], spot: [i32; 3], smooth: u32) -> (Vec<(i8, i8)>, u32) {
    // Only the end of the walk that is on the spot's map (or on the overworld with it) can be drawn.
    let (mut from, mut next) = (stroke.len(), spot);
    while from > 0 && step(stroke[from - 1], next).is_some() {
        next = stroke[from - 1];
        from -= 1;
    }
    let stroke = &stroke[from..];
    let Some(&last) = stroke.last() else { return (Vec::new(), 0) };
    let (mut x, mut z) = (0, 0);
    let mut line = vec![(0, 0)];
    for w in stroke.windows(2) {
        let (dx, dz) = step(w[0], w[1]).expect("on one map");
        (x, z) = (x + dx, z + dz);
        line.push((x, z));
    }
    let (dx, dz) = step(last, spot).expect("on one map");
    if line.len() > 1 && dx.abs() + dz.abs() <= 72 {
        line.pop();
    }
    let end = (x + dx, z + dz);
    let mut line: Vec<(i32, i32)> = line.iter().map(|&(px, pz)| (round16(px - end.0), round16(pz - end.1))).collect();
    line.push((0, 0));
    let mut tol = (smooth / 16) as i64;
    let mut out = loop {
        // A turn is a signed byte each way: a longer stretch gets points along it.
        let kept = thin(&line, tol);
        let mut out = Vec::new();
        for w in kept.windows(2).skip(1) {
            let ((ax, az), (bx, bz)) = (w[0], w[1]);
            let n = (((ax - bx).abs().max((az - bz).abs()) + 126) / 127).max(1);
            out.extend((0..n).map(|i| (ax + ((bx - ax) * i).div_euclid(n), az + ((bz - az) * i).div_euclid(n))));
        }
        if out.len() <= MAX_TURNS {
            break out;
        }
        tol += 1;
    };
    out.push((0, 0));
    let turns = out.windows(2).filter(|w| w[0] != w[1]).map(|w| ((w[0].0 - w[1].0) as i8, (w[0].1 - w[1].1) as i8)).collect();
    (turns, (tol * 16) as u32)
}

/* ───────────────────────── The route ───────────────────────── */

/// A spot as the game has it, and how far from the walked line its turns stay.
struct Spot {
    word: u32,
    turns: Vec<(i8, i8)>,
    within: u32,
}

/// The route's spots and its stops' flags, with every line within `smooth` of the walked one.
fn spots(route: &Route, smooth: u32) -> (Vec<Spot>, Vec<u16>) {
    let clamp = |v: i16| round16(v as i32 + 2048).clamp(0, 255) as u32;
    let mut flags = Vec::new();
    let spots = route
        .waypoints
        .iter()
        .map(|w| {
            let at = [w.chunk as i32, w.x as i32, w.z as i32];
            // No line leads to a place he flies to.
            let (turns, within) = if w.kind == Kind::Land || w.line.is_empty() { (Vec::new(), 0) } else { turns(&w.line, at, smooth) };
            let stop = match w.kind {
                Kind::Door => None,
                Kind::Scene => Some(w.flag),
                Kind::Land => Some(LAND),
                Kind::Reach => Some(PASS),
            };
            flags.extend(stop);
            let word = w.chunk as u32 | clamp(w.x) << 10 | clamp(w.z) << 18 | if stop.is_some() { STOP } else { 0 } | (turns.len() as u32) << 27;
            Spot { word, turns, within }
        })
        .collect();
    (spots, flags)
}

/// A route ready to go into the game: its spots' words, its turns, its flags.
struct Packed {
    words: Vec<u8>,
    line: Vec<u8>,
    flags: Vec<u16>,
    stats: Stats,
}

fn pack(route: &Route) -> Result<Packed> {
    let p = patch();
    for (i, w) in route.waypoints.iter().enumerate() {
        let n = i + 1;
        if w.chunk >= MAPS {
            return Err(bad("WAYPOINT_MAP", format!("Waypoint {n} is on chunk {}. The game's list holds maps up to {}, so a route can't go to an area the project added.", w.chunk, MAPS - 1)));
        }
        if !(-2048..2048).contains(&w.x) || !(-2048..2048).contains(&w.z) {
            return Err(bad("WAYPOINT_SPOT", format!("Waypoint {n} is at ({}, {}), off its map: a map runs from -2048 to 2047 each way.", w.x, w.z)));
        }
        if w.kind == Kind::Scene && w.flag >= 0x8000 {
            return Err(bad("WAYPOINT_FLAG", format!("Waypoint {n} waits on flag 0x{:X}, which isn't one of the game's story flags.", w.flag)));
        }
    }
    let room: usize = p.free.iter().map(|&(lo, hi)| (hi - lo) as usize).sum();
    // A line too long for the room gives up the turns that matter least, a step of the ground's
    // grid at a time.
    let mut smooth = 0;
    let (spots, flags) = loop {
        let (spots, flags) = spots(route, smooth);
        let bytes = spots.len() * 4 + spots.iter().map(|s| s.turns.len() * 2).sum::<usize>();
        if bytes + 16 <= room || smooth >= 160 {
            break (spots, flags);
        }
        smooth += 16;
    };
    let words: Vec<u8> = spots.iter().flat_map(|s| s.word.to_le_bytes()).collect();
    let line: Vec<u8> = spots.iter().flat_map(|s| &s.turns).flat_map(|&(dx, dz)| [dx as u8, dz as u8]).collect();
    let stats = Stats {
        spots: spots.len(),
        stops: flags.len(),
        max_stops: p.stops,
        turns: line.len() / 2,
        bytes: words.len() + line.len(),
        room,
        smooth,
        thinned: spots.iter().enumerate().filter(|(_, s)| s.within > smooth).map(|(i, s)| Thinned { waypoint: i, within: s.within }).collect(),
    };
    if flags.len() > p.stops {
        return Err(bad(
            "WAYPOINT_STOPS",
            format!("The route has {} scenes, landing places and points to reach, and the game's table holds {}. Doors don't count: take some of the others out, or let a point to reach be a bend of the line instead.", flags.len(), p.stops),
        ));
    }
    Ok(Packed { words, line, flags, stats })
}

/// How much of the game's room `route` would take, without a disc.
pub fn measure(route: &Route) -> Result<Stats> {
    let packed = pack(route)?;
    place(&packed)?;
    Ok(packed.stats)
}

/// Where each part goes in memory: the spots where they fit first, then the turns, piece by piece.
fn place(packed: &Packed) -> Result<Vec<(u32, &[u8])>> {
    let p = patch();
    let (words, line) = (&packed.words[..], &packed.line[..]);
    let mut free = p.free.clone();
    let k = free.iter().position(|&(lo, hi)| lo as usize + words.len() <= hi as usize).ok_or_else(|| {
        let most = p.free.iter().map(|&(lo, hi)| (hi - lo) / 4).max().unwrap_or(0);
        bad("WAYPOINT_SPOTS", format!("The route has {} waypoints, and {most} fit in the game. Take some out.", words.len() / 4))
    })?;
    let mut pieces = vec![(free[k].0, words)];
    free[k].0 += words.len() as u32;
    let mut at = 0;
    for &(lo, hi) in &free {
        let n = ((hi - lo) as usize / 4 * 4).min(line.len() - at);
        pieces.push((lo, &line[at..at + n]));
        at += n;
    }
    if at < line.len() {
        return Err(bad(
            "WAYPOINT_ROOM",
            format!("The route's lines have {} bends, and only {} fit beside its {} waypoints, even thinned. Take out some waypoints, or draw the longest lines with fewer points.", line.len() / 2, at / 2, words.len() / 4),
        ));
    }
    Ok(pieces)
}

/// The route `ovr01` carries; `None` when it has none.
pub fn read(ovr01: &[u8]) -> Option<Found> {
    let p = patch();
    let mine = ovr01.get(end()..)?;
    let [jump, _] = head(ovr01);
    if jump >> 26 != 2 || !mine.starts_with(MAGIC) {
        return None;
    }
    let route = (word(mine, 8) as usize).checked_sub(end())?;
    // The code is the same but for the route and the list of what to copy where.
    let mut now = code();
    let same = |now: &mut Vec<u8>, at: usize, n: usize| {
        if let (Some(to), Some(from)) = (now.get_mut(at..at + n), mine.get(at..at + n)) {
            to.copy_from_slice(from);
        }
    };
    same(&mut now, p.route, ROUTE_HEAD + p.stops * 2);
    same(&mut now, p.copies, COPIES);
    let outdated = word(mine, 4) != VERSION || route != p.route || head(ovr01) != p.head.words || !mine.starts_with(&now);
    Some(Found { spots: half(mine, route), show: half(mine, route + 2), stops: half(mine, route + ROUTE_HEAD - 2), outdated })
}

/// A number that tells one game's waypoints from another's: the code and the route as `ovr01` carries
/// them. `None` without waypoints. The running game keeps both in memory from its title on, so a
/// snapshot of it is that route's alone.
pub fn mark(ovr01: &[u8]) -> Option<u64> {
    read(ovr01)?;
    let mine = &ovr01[end()..];
    // A file read off a disc is padded to its sector.
    let n = mine.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    Some(mine[..n].iter().fold(0xcbf2_9ce4_8422_2325, |h: u64, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)))
}

/// `ovr01` with `route` in the game, or without the waypoints again (`None`). `layout` is the EXE's
/// ([`crate::layout::for_exe`]).
pub fn set(ovr01: &[u8], layout: Option<&Layout>, route: Option<&Route>) -> Result<(Vec<u8>, Stats)> {
    let p = patch();
    let on = read(ovr01).is_some();
    if ovr01.len() < end() || !on && (head(ovr01) != p.retail.words || ovr01.len() != end()) {
        let other = ovr01.len() > end() && head(ovr01)[0] >> 26 == 2;
        return Err(if other {
            bad("WAYPOINT_TAKEN", "The title code (ovr/1) already starts another add-on: a live scene behind the title, or the Darkbeat menus. A disc has that or the waypoints. Take it off first.")
        } else {
            bad("WAYPOINT_CODE", "This disc's title code (ovr/1) isn't laid out like the USA release's, so the waypoints can't start from it.")
        });
    }
    let mut out = ovr01[..end()].to_vec();
    let at = (p.head.va - OVR01_VADDR) as usize;
    let Some(route) = route else {
        p.retail.words.iter().enumerate().for_each(|(k, w)| put(&mut out, at + k * 4, *w));
        return Ok((out, Stats::default()));
    };
    if layout.is_some() {
        return Err(bad("WAYPOINT_BASE", "The waypoints live in parts of the USA release's program that this project's base has moved or removed. They need a project on the plain USA disc."));
    }
    let packed = pack(route)?;
    let pieces = place(&packed)?;
    p.head.words.iter().enumerate().for_each(|(k, w)| put(&mut out, at + k * 4, *w));
    out.extend_from_slice(&code());
    // struct Route: how many spots, what to draw, where the spots and each piece of turns are, how
    // many turns each piece holds, how many stops, their flags.
    let r = end() + p.route;
    put_half(&mut out, r, pieces[0].1.len() as u16 / 4);
    put_half(&mut out, r + 2, route.show);
    put(&mut out, r + 4, pieces[0].0);
    for (k, (to, data)) in pieces[1..].iter().enumerate() {
        put(&mut out, r + 8 + k * 4, *to);
        put_half(&mut out, r + 8 + PIECES * 4 + k * 2, data.len() as u16 / 2);
    }
    put_half(&mut out, r + ROUTE_HEAD - 2, packed.flags.len() as u16);
    for (k, f) in packed.flags.iter().enumerate() {
        put_half(&mut out, r + ROUTE_HEAD + k * 2, *f);
    }
    // The stub's list: from where in OVR01, to where in memory, the end of that.
    let mut copies = end() + p.copies;
    for (to, data) in pieces {
        if data.is_empty() {
            continue;
        }
        let n = data.len().next_multiple_of(4);
        let from = OVR01_VADDR + out.len() as u32;
        for (k, w) in [from, to, to + n as u32].into_iter().enumerate() {
            put(&mut out, copies + k * 4, w);
        }
        copies += 12;
        out.extend_from_slice(data);
        out.resize(out.len() + n - data.len(), 0);
    }
    Ok((out, packed.stats))
}

/* ───────────────────────── A route from the planner ───────────────────────── */

/// One stop of the route the `speedrun_route` example writes (research 18).
#[derive(Deserialize)]
struct Leg {
    chunk: i32,
    x: i32,
    z: i32,
    #[serde(default)]
    done: Option<u16>,
    #[serde(default)]
    scratch: Option<u16>,
    #[serde(default)]
    place: String,
    #[serde(default)]
    line: String,
    /// What he does on the way, in order: 0 a walk, 1 a door, 2 a scene's spot, 3 a dock, 4 where a
    /// flight sets him down, 5 a point to reach; each with its points.
    #[serde(default)]
    trail: Vec<(u8, Vec<[i32; 3]>)>,
}

fn short(s: &str, letters: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= letters {
        return s.to_string();
    }
    let mut out: String = s.chars().take(letters - 1).collect();
    out.push('…');
    out
}

/// The planner's `route.json` as a route: each stop's doors and landing places, then the stop.
pub fn from_planner(json: &str) -> Result<Route> {
    let legs: Vec<Leg> = serde_json::from_str(json).map_err(|e| bad("WAYPOINT_FILE", format!("That isn't a route the planner wrote: {e}")))?;
    let at = |p: [i32; 3], kind: Kind, name: String, line: Vec<[i32; 3]>| -> Result<Waypoint> {
        let fits = (0..MAPS as i32).contains(&p[0]) && (-2048..2048).contains(&p[1]) && (-2048..2048).contains(&p[2]);
        if !fits {
            return Err(bad("WAYPOINT_FILE", format!("The route names chunk {} ({}, {}), which the game's list can't hold.", p[0], p[1], p[2])));
        }
        Ok(Waypoint { kind, chunk: p[0] as u16, x: p[1] as i16, z: p[2] as i16, flag: 0, name, line })
    };
    let mut out = Vec::new();
    for leg in legs {
        let mut walk: Vec<[i32; 3]> = Vec::new();
        for (kind, pts) in leg.trail {
            let Some(&first) = pts.first() else { continue };
            match kind {
                0 => walk = pts,
                4 => {
                    out.push(at(first, Kind::Land, "Fly here".into(), Vec::new())?);
                    walk.clear();
                }
                5 => out.push(at(first, Kind::Reach, String::new(), std::mem::take(&mut walk))?),
                // A door, the spot of a scene that moves him, or a dock: he is somewhere else after it.
                _ => out.push(at(first, Kind::Door, String::new(), std::mem::take(&mut walk))?),
            }
        }
        let mut stop = [leg.chunk, leg.x, leg.z];
        // He talks across to another map: the spot is where he stands.
        if let Some(&last) = walk.last() {
            if last[0] != stop[0] && stop[0] >= GRID {
                stop = last;
                walk.pop();
            }
        }
        let name = match (leg.place.trim(), leg.line.trim()) {
            ("", line) => short(line, 60),
            (place, "") => place.to_string(),
            (place, line) => format!("{place}: {}", short(line, 60)),
        };
        let mut w = at(stop, Kind::Scene, name, walk)?;
        w.flag = leg.done.or(leg.scratch).unwrap_or(0);
        out.push(w);
    }
    Ok(Route { waypoints: out, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ovr01() -> Vec<u8> {
        let p = patch();
        let mut b: Vec<u8> = (0..end()).map(|i| i as u8).collect();
        p.retail.words.iter().enumerate().for_each(|(k, w)| put(&mut b, (p.head.va - OVR01_VADDR) as usize + k * 4, *w));
        b
    }

    fn way(kind: Kind, chunk: u16, x: i16, z: i16) -> Waypoint {
        Waypoint { kind, chunk, x, z, ..Default::default() }
    }

    fn route() -> Route {
        Route {
            show: 7,
            waypoints: vec![
                Waypoint { line: vec![[78, -32, -880], [78, 416, -688], [78, 704, -208], [78, 736, -176]], ..way(Kind::Door, 78, 768, -128) },
                Waypoint { flag: 0x20, name: "The Mayor".into(), line: vec![[324, -816, 432]], ..way(Kind::Scene, 324, -576, 656) },
                way(Kind::Land, 223, -400, -1840),
                Waypoint { line: vec![[223, -400, -1840], [223, -640, -1952]], ..way(Kind::Reach, 223, -1408, -1904) },
            ],
        }
    }

    /// The spots and the turns `set` wrote, read back as the game reads them.
    fn written(ovr: &[u8]) -> (Vec<u32>, Vec<(i8, i8)>, Vec<u16>) {
        let p = patch();
        let r = end() + p.route;
        // Memory as the stub fills it.
        let mut copies = end() + p.copies;
        let mut memory: Vec<(u32, &[u8])> = Vec::new();
        while word(ovr, copies) != 0 {
            let (from, to, stop) = (word(ovr, copies), word(ovr, copies + 4), word(ovr, copies + 8));
            let at = (from - OVR01_VADDR) as usize;
            memory.push((to, &ovr[at..at + (stop - to) as usize]));
            copies += 12;
        }
        let at = |va: u32, n: usize| {
            let (to, data) = memory.iter().find(|(to, data)| (*to..*to + data.len() as u32).contains(&va)).expect("in a piece");
            &data[(va - to) as usize..][..n]
        };
        let count = half(ovr, r) as usize;
        let spots = at(word(ovr, r + 4), count * 4).chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
        let mut turns = Vec::new();
        for k in 0..PIECES {
            let n = half(ovr, r + 8 + PIECES * 4 + k * 2) as usize;
            if n != 0 {
                turns.extend(at(word(ovr, r + 8 + k * 4), n * 2).chunks(2).map(|t| (t[0] as i8, t[1] as i8)));
            }
        }
        let stops = half(ovr, r + ROUTE_HEAD - 2) as usize;
        (spots, turns, (0..stops).map(|k| half(ovr, r + ROUTE_HEAD + k * 2)).collect())
    }

    #[test]
    fn a_route_goes_on_and_comes_off() {
        let plain = ovr01();
        assert_eq!(read(&plain), None);
        assert_eq!(set(&plain, None, None).unwrap().0, plain);
        let (on, stats) = set(&plain, None, Some(&route())).unwrap();
        assert_eq!(read(&on), Some(Found { spots: 4, stops: 3, show: 7, outdated: false }));
        assert_eq!((stats.spots, stats.stops, stats.max_stops, stats.smooth), (4, 3, 96, 0));
        assert_eq!(stats.bytes, 4 * 4 + stats.turns * 2);
        assert_eq!(measure(&route()).unwrap(), stats);
        // Only the two words of the head change in the game's own part.
        let at = (patch().head.va - OVR01_VADDR) as usize;
        assert!((0..end()).filter(|i| !(at..at + 8).contains(i)).all(|i| on[i] == plain[i]));
        let (spots, turns, flags) = written(&on);
        // A door, then three stops: a scene's flag, a landing place, a point to reach.
        assert_eq!(spots.iter().map(|w| w >> 26 & 1).collect::<Vec<_>>(), [0, 1, 1, 1]);
        assert_eq!(flags, [0x20, LAND, PASS]);
        // Map 78 at (768, -128): steps of 16 from -2048.
        assert_eq!((spots[0] & 0x3FF, spots[0] >> 10 & 0xFF, spots[0] >> 18 & 0xFF), (78, 176, 120));
        // Its walk's first point is where he comes in. Three bends are left, each as far from the
        // next in steps of 16: (416, -688) to (704, -208) to (736, -176) to the door, 80 units on.
        assert_eq!(spots[0] >> 27, 3);
        assert_eq!(turns[..3], [(-18, -30), (-2, -2), (-2, -3)]);
        // Nothing leads to a landing place, and a one-point walk is only where he comes in.
        assert_eq!((spots[1] >> 27, spots[2] >> 27, spots[3] >> 27), (0, 0, 1));
        assert_eq!(turns[3..], [(48, -3)]);
        assert_eq!(turns.len(), stats.turns);
        // Another route goes in its place, and the game's own code comes back exactly.
        let other = Route { waypoints: vec![way(Kind::Door, 1, 0, 0)], show: 1 };
        let (b, _) = set(&on, None, Some(&other)).unwrap();
        assert_eq!(b, set(&plain, None, Some(&other)).unwrap().0);
        assert_eq!(read(&b).unwrap().show, 1);
        assert_eq!(set(&b, None, None).unwrap().0, plain);
    }

    #[test]
    fn a_long_line_is_cut_and_thinned() {
        // A stretch of 3,990 units east after one bend: a turn is at most 127 steps of 16, so it
        // gets a point along it.
        let (t, within) = turns(&[[400, -2000, 0], [400, -1990, 1000]], [400, 2000, 1000], 0);
        assert_eq!((t, within), (vec![(-124, 0), (-125, 0)], 0));
        // A zigzag of 80 bends keeps 31, and says how far it strays.
        let zig: Vec<[i32; 3]> = (0..80).map(|i| [400, -1900 + i * 40, if i % 2 == 0 { 0 } else { 64 + i }]).collect();
        let (t, within) = turns(&zig, [400, 1500, 0], 0);
        assert!(t.len() <= MAX_TURNS && within > 0);
        let stats = measure(&Route { waypoints: vec![Waypoint { line: zig, ..way(Kind::Door, 400, 1500, 0) }], ..Default::default() }).unwrap();
        assert_eq!(stats.thinned, [Thinned { waypoint: 0, within }]);
        // Over the overworld's edge the line goes the short way round: map 34 is two columns west
        // of map 0, and map 35 is a row north of it besides.
        assert_eq!(step([0, -1000, 0], [34, 1000, 0]), Some((-2096, 0)));
        assert_eq!(step([0, 0, 0], [35, 0, 0]), Some((-2048, -4096)));
        assert_eq!(step([78, 0, 0], [324, 0, 0]), None);
        // A walk on another map can't be drawn: only its end on the spot's map counts.
        let (t, _) = turns(&[[78, 0, 0], [78, 500, 0], [324, 0, 0], [324, 400, 0]], [324, 400, 400], 0);
        assert_eq!(t, [(0, -25)]);
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let plain = ovr01();
        let try_ = |r: Route| set(&plain, None, Some(&r)).unwrap_err().code;
        let many = |kind, n: usize| Route { waypoints: (0..n).map(|i| way(kind, 78, (i % 100) as i16 * 16, 0)).collect(), ..Default::default() };
        assert_eq!(try_(many(Kind::Reach, 97)), "WAYPOINT_STOPS");
        assert!(set(&plain, None, Some(&many(Kind::Reach, 96))).is_ok());
        assert_eq!(try_(many(Kind::Door, 2000)), "WAYPOINT_SPOTS");
        assert_eq!(try_(Route { waypoints: vec![way(Kind::Door, 1328, 0, 0)], ..Default::default() }), "WAYPOINT_MAP");
        assert_eq!(try_(Route { waypoints: vec![way(Kind::Door, 78, 2048, 0)], ..Default::default() }), "WAYPOINT_SPOT");
        // Doors with lines that never straighten, back and forth over the map: more bends than
        // there is room for.
        let rows: Vec<[i32; 3]> = (0..15).flat_map(|r| [[78, if r % 2 == 0 { -800 } else { 800 }, -1800 + r * 240], [78, if r % 2 == 0 { 800 } else { -800 }, -1800 + r * 240]]).collect();
        let long = Route { waypoints: (0..200).map(|_| Waypoint { line: rows.clone(), ..way(Kind::Door, 78, 800, 1900) }).collect(), ..Default::default() };
        assert_eq!(try_(long), "WAYPOINT_ROOM");
        // Another add-on's jump at the head, a disc that isn't the USA one, a base that moved main.
        let mut other = plain.clone();
        put(&mut other, (patch().head.va - OVR01_VADDR) as usize, 0x0800_5603);
        other.extend_from_slice(b"LIVE....");
        assert_eq!(set(&other, None, Some(&route())).unwrap_err().code, "WAYPOINT_TAKEN");
        other.truncate(end());
        assert_eq!(set(&other, None, Some(&route())).unwrap_err().code, "WAYPOINT_CODE");
        assert_eq!(set(&[], None, None).unwrap_err().code, "WAYPOINT_CODE");
        assert_eq!(set(&plain, Some(&Layout::default()), Some(&route())).unwrap_err().code, "WAYPOINT_BASE");
        // Code from another build: known as ours, to be saved again.
        let mut old = set(&plain, None, Some(&route())).unwrap().0;
        old[end() + 4] = 1;
        assert!(read(&old).unwrap().outdated);
        assert_eq!(set(&old, None, None).unwrap().0, plain);
    }

    #[test]
    fn the_planners_route_reads() {
        let json = r#"[
          {"n":1,"place":"Orgo","line":"Good morning!","chunk":326,"x":508,"z":76,"done":null,"scratch":14,"trail":[]},
          {"n":2,"place":"Orgo","line":"Mayor: So, a man appeared","chunk":324,"x":-576,"z":656,"done":null,"scratch":32,
           "trail":[[0,[[78,-32,-880],[78,416,-688]]],[2,[[78,768,-128]]],[0,[[324,-784,-720]]],[1,[[324,-800,-304]]],[0,[[324,-816,432],[324,-640,592]]]]},
          {"n":3,"place":"Kerple","line":"","chunk":452,"x":0,"z":826,"done":189,"scratch":null,
           "trail":[[1,[[502,-48,-192]]],[4,[[223,-400,-1840]]],[0,[[223,-400,-1840],[223,-1520,-704]]],[1,[[223,-1552,-672]]]]}
        ]"#;
        let r = from_planner(json).unwrap();
        let kinds: Vec<Kind> = r.waypoints.iter().map(|w| w.kind).collect();
        assert_eq!(kinds, [Kind::Scene, Kind::Door, Kind::Door, Kind::Scene, Kind::Door, Kind::Land, Kind::Door, Kind::Scene]);
        assert_eq!(r.waypoints.iter().map(|w| w.flag).collect::<Vec<_>>(), [14, 0, 0, 32, 0, 0, 0, 189]);
        assert_eq!(r.waypoints[3].name, "Orgo: Mayor: So, a man appeared");
        assert_eq!(r.waypoints[3].line, [[324, -816, 432], [324, -640, 592]]);
        // The walk after a flight starts at the landing place, and leads to the door he flew for.
        assert_eq!((r.waypoints[5].line.len(), r.waypoints[6].line.len()), (0, 2));
        assert!(from_planner("{}").is_err());
    }
}
