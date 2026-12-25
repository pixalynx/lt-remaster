//! A route recorded from a run of the game (screen 25): what the emulator shows, moment by moment,
//! becomes the [`Waypoint`]s the game's own waypoint code will tick off in that order.
//!
//! The rules are that code's own (`Way_Frame` in the decomp's `mods/waypoint/way.c`), so a recorded
//! spot is passed in the runner's game exactly when it was in this one:
//!
//! - he is suddenly somewhere else, another map or further than he can walk: a **door** where he was;
//! - a story flag is set: a **scene** where he stood when it began, waiting on that flag;
//! - he is on foot again after a flight: a **landing place** where he came down;
//! - the runner marks the spot ([`Recorder::mark`]): a **point to reach**.
//!
//! Between two of them, where he walked is the next one's line.

use std::collections::BTreeSet;

use super::waypoint::{kept, step, Kind, Waypoint};

/// The game at one moment.
#[derive(Debug, Clone, Default)]
pub struct Sample {
    /// The emulator's count of frames.
    pub frame: u64,
    /// The game's waypoint code would run: the field's screen with him free to walk or on the Baby's
    /// back, nothing loading, the Knight shown.
    pub live: bool,
    /// He is on the Baby's back.
    pub flying: bool,
    pub chunk: u16,
    pub x: i16,
    pub z: i16,
    /// The story flags that are set, in order.
    pub flags: Vec<u16>,
}

/// Further than he can go in a frame (`JUMP` in `way.c`), and what a frame more may add when the
/// emulator was asked less often than it drew.
const JUMP: i64 = 96;
const A_FRAME: i64 = 12;
/// One way through a door can show in two steps, his new spot a moment before the new map's number
/// (or after it): a second move this many frames after the first is the same door.
const A_DOOR: u64 = 30;
/// A walk is kept to within this far of where he went.
const TIDY: i64 = 8;
/// A walk this long before a take-off, or before the recording ends, gets a point of its own.
const A_WALK: i64 = 256;
/// More flags than a scene sets at once, or story flags that are no longer set: a save or a state
/// was loaded.
const A_LOAD: usize = 24;
const A_GONE: usize = 6;
/// A walk is tidied when it has this many points.
const LONG: usize = 1500;

/// What became of the last sample, for the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Seen {
    /// Nothing yet.
    #[default]
    Waiting,
    /// A scene, a menu, a battle, a fade: the game shows no waypoints, and nothing is recorded.
    Busy,
    Walking,
    Flying,
}

#[derive(Debug, Default)]
pub struct Recorder {
    out: Vec<Waypoint>,
    /// Where he last was, on foot and free, and the frame.
    last: Option<([i32; 3], u64)>,
    /// The sample before this one was live too.
    ran: bool,
    /// Where he walked since the last waypoint, the first point where he came in.
    walk: Vec<[i32; 3]>,
    flags: Option<BTreeSet<u16>>,
    /// Flags set since the last waypoint, and where he stood when the first was.
    pending: Vec<u16>,
    anchor: Option<[i32; 3]>,
    flying: bool,
    /// The frame he last went through a door.
    door: Option<u64>,
    pub seen: Seen,
    /// The game was loaded while recording: what came before stays, and the line starts again.
    pub loads: u32,
}

impl Recorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The waypoints so far.
    pub fn waypoints(&self) -> &[Waypoint] {
        &self.out
    }

    /// Where he is, when the game shows it.
    pub fn at(&self) -> Option<[i32; 3]> {
        self.last.map(|(p, _)| p)
    }

    /// How many points of a walk wait for the next waypoint.
    pub fn walked(&self) -> usize {
        self.walk.len()
    }

    fn emit(&mut self, kind: Kind, at: [i32; 3], flag: u16, line: bool) {
        let walk = std::mem::take(&mut self.walk);
        self.out.push(Waypoint {
            kind,
            chunk: at[0].clamp(0, u16::MAX as i32) as u16,
            x: at[1].clamp(-2048, 2047) as i16,
            z: at[2].clamp(-2048, 2047) as i16,
            flag,
            name: String::new(),
            line: if line { tidy(&walk, TIDY) } else { Vec::new() },
        });
    }

    /// The flag a scene waits on: a story flag (0x40 and up, which no other scene sets again) before
    /// one of the low ones that places share.
    fn flag(&mut self) -> u16 {
        let p = std::mem::take(&mut self.pending);
        self.anchor = None;
        p.iter().copied().filter(|&f| f >= 0x40).min().or_else(|| p.iter().copied().min()).unwrap_or(0)
    }

    fn reload(&mut self) {
        self.loads += 1;
        self.last = None;
        self.ran = false;
        self.walk.clear();
        self.pending.clear();
        self.anchor = None;
        self.flying = false;
        self.door = None;
    }

    /// The next moment of the game.
    pub fn sample(&mut self, s: &Sample) {
        let now: BTreeSet<u16> = s.flags.iter().copied().collect();
        let back = self.last.is_some_and(|(_, f)| s.frame < f);
        match self.flags.replace(now.clone()) {
            None => {}
            Some(was) => {
                let new: Vec<u16> = now.difference(&was).copied().filter(|&f| f != 0).collect();
                // A place's own flags (under 0x40) are all wiped on the way to the next place; story
                // flags going out by the handful are another game.
                if back || new.len() > A_LOAD || was.difference(&now).filter(|&&f| f >= 0x40).count() > A_GONE {
                    self.reload();
                } else if !new.is_empty() {
                    if self.pending.is_empty() {
                        self.anchor = self.at();
                    }
                    self.pending.extend(new);
                }
            }
        }
        if !s.live {
            self.seen = if self.last.is_some() || self.flying { Seen::Busy } else { Seen::Waiting };
            self.ran = false;
            return;
        }
        let pos = [s.chunk as i32, s.x as i32, s.z as i32];
        if s.flying {
            self.seen = Seen::Flying;
            if !self.flying {
                self.flying = true;
                // He walked some way to where he took off: that spot is worth a line to it.
                if let (Some(from), true) = (self.at(), length(&self.walk) > A_WALK) {
                    self.emit(Kind::Reach, from, 0, true);
                }
                self.walk.clear();
            }
            self.ran = false;
            return;
        }
        self.seen = Seen::Walking;
        if std::mem::take(&mut self.flying) {
            self.walk.clear();
            self.emit(Kind::Land, pos, 0, false);
            self.last = None;
        }
        let moved = self.last.is_some_and(|(was, frame)| {
            let frames = if self.ran { (s.frame.saturating_sub(frame) as i64).clamp(1, 60) } else { 1 };
            let far = JUMP + A_FRAME * (frames - 1);
            // As the game measures it: |x| + |z|.
            step(was, pos).is_none_or(|(dx, dz)| (dx.abs() + dz.abs()) as i64 > far)
        });
        let was = self.at();
        if !self.pending.is_empty() {
            // The scene is over: he stood where it began, or where he is if it began the recording.
            let at = self.anchor.or(was).unwrap_or(pos);
            let flag = self.flag();
            self.emit(Kind::Scene, at, flag, true);
            // He goes on from where he stood, unless the scene moved him.
            if !moved {
                self.walk.push(at);
            }
        } else if let (true, Some(was)) = (moved, was) {
            // The second step of the door he is already through only moves where he comes in.
            if !self.door.is_some_and(|f| s.frame >= f && s.frame - f <= A_DOOR) {
                self.emit(Kind::Door, was, 0, true);
            }
            self.door = Some(s.frame);
        }
        if moved {
            self.walk.clear();
        }
        // The line: where he comes in, then each step of the ground's grid.
        let on = self.walk.last().is_none_or(|&l| step(l, pos).is_none_or(|(dx, dz)| dx.abs() >= 16 || dz.abs() >= 16));
        if on {
            self.walk.push(pos);
            if self.walk.len() > LONG {
                self.walk = tidy(&self.walk, TIDY / 2);
            }
        }
        self.last = Some((pos, s.frame));
        self.ran = true;
    }

    /// A point to reach where he stands. False when the game doesn't show where that is.
    pub fn mark(&mut self) -> bool {
        let Some(at) = self.at().filter(|_| !self.flying) else { return false };
        self.emit(Kind::Reach, at, 0, true);
        self.walk.push(at);
        true
    }

    /// Takes the last waypoint back; its walk is the next one's again.
    pub fn undo(&mut self) -> bool {
        let Some(w) = self.out.pop() else { return false };
        let mut walk = w.line;
        walk.extend(std::mem::take(&mut self.walk));
        self.walk = walk;
        true
    }

    /// The recorded route. A walk after the last waypoint ends in a point to reach.
    pub fn finish(mut self) -> Vec<Waypoint> {
        if let (Some(at), true) = (self.at(), !self.flying && length(&self.walk) > A_WALK) {
            self.emit(Kind::Reach, at, 0, true);
        }
        self.out
    }
}

/// A walk as one line on the ground, each point from the first; `None` when it isn't one (two maps
/// with no way between them to draw).
fn flat(line: &[[i32; 3]]) -> Option<Vec<(i32, i32)>> {
    let (mut x, mut z) = (0, 0);
    let mut out = vec![(0, 0)];
    for w in line.windows(2) {
        let (dx, dz) = step(w[0], w[1])?;
        (x, z) = (x + dx, z + dz);
        out.push((x, z));
    }
    Some(out)
}

/// How far a walk goes.
fn length(line: &[[i32; 3]]) -> i64 {
    flat(line).map_or(0, |f| f.windows(2).map(|w| (((w[1].0 - w[0].0) as f64).hypot((w[1].1 - w[0].1) as f64)) as i64).sum())
}

/// A walk with only the points that keep it within `tol` of itself.
pub fn tidy(line: &[[i32; 3]], tol: i64) -> Vec<[i32; 3]> {
    match flat(line) {
        Some(f) if !line.is_empty() => kept(&f, tol).into_iter().map(|i| line[i]).collect(),
        _ => line.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Game {
        r: Recorder,
        s: Sample,
    }

    impl Game {
        fn at(chunk: u16, x: i16, z: i16) -> Self {
            let mut g = Game { r: Recorder::new(), s: Sample { live: true, chunk, x, z, flags: vec![0xFC], ..Default::default() } };
            g.tick();
            g
        }
        fn tick(&mut self) {
            self.s.frame += 2;
            self.r.sample(&self.s);
        }
        /// Walks straight to a spot of the map he is on, 12 units a sample.
        fn walk(&mut self, x: i16, z: i16) {
            self.s.live = true;
            while (self.s.x, self.s.z) != (x, z) {
                self.s.x += (x - self.s.x).clamp(-12, 12);
                self.s.z += (z - self.s.z).clamp(-12, 12);
                self.tick();
            }
        }
        /// A fade, a talk, a battle: `n` samples the game's waypoint code doesn't run in.
        fn busy(&mut self, n: usize) {
            self.s.live = false;
            (0..n).for_each(|_| self.tick());
            self.s.live = true;
        }
        fn put(&mut self, chunk: u16, x: i16, z: i16) {
            (self.s.chunk, self.s.x, self.s.z) = (chunk, x, z);
            self.tick();
        }
    }

    fn kinds(w: &[Waypoint]) -> Vec<Kind> {
        w.iter().map(|w| w.kind).collect()
    }

    #[test]
    fn doors_scenes_and_marks() {
        let mut g = Game::at(78, 0, -880);
        g.walk(400, -700);
        g.walk(736, -176);
        // Through a door: a fade, and he is on another map.
        g.busy(40);
        g.put(324, -768, -704);
        g.walk(-800, -336);
        g.walk(-640, 592);
        // A talk sets a flag of the place and a story flag; he hasn't moved.
        g.busy(10);
        g.s.flags.extend([0x0E, 0x45]);
        g.busy(200);
        g.tick();
        g.walk(-640, 400);
        assert!(g.r.mark());
        // A scene moves him across the map and sets nothing: a door by the game's rule.
        g.walk(-600, 300);
        g.busy(30);
        g.put(324, 900, 900);
        g.walk(900, 1000);
        assert_eq!(g.r.seen, Seen::Walking);
        let w = g.r.finish();
        assert_eq!(kinds(&w), [Kind::Door, Kind::Scene, Kind::Reach, Kind::Door]);
        // The door is where he was last, with the walk to it: the start, the bend, the door.
        assert_eq!((w[0].chunk, w[0].x, w[0].z, w[0].flag), (78, 736, -176, 0));
        assert_eq!((w[0].line.first(), w[0].line.last()), (Some(&[78, 0, -880]), Some(&[78, 736, -176])));
        assert!(w[0].line.len() <= 6, "{:?}", w[0].line);
        // The scene is where he stood, waits on the story flag, and its line starts where he came in.
        assert_eq!((w[1].chunk, w[1].x, w[1].z, w[1].flag), (324, -640, 592, 0x45));
        assert_eq!(w[1].line[0], [324, -768, -704]);
        assert_eq!((w[2].x, w[2].z, w[2].line[0]), (-640, 400, [324, -640, 592]));
        assert_eq!((w[3].x, w[3].z), (-600, 300));
        // The last hundred units end in nothing: too short for a point of their own.
    }

    #[test]
    fn the_overworld_and_a_flight() {
        // East over the edge of map 0 is map 2: a walk, not a door.
        let mut g = Game::at(0, 1900, 0);
        g.walk(2040, 0);
        g.put(2, -2044, 0);
        g.walk(-1700, 0);
        assert!(g.r.waypoints().is_empty());
        // Fly: the walk to the take-off gets a point, the landing its place, and nothing in between.
        g.busy(60);
        g.s.flying = true;
        g.put(2, -1700, 0);
        g.put(40, 500, 500);
        g.put(187, -1344, 1248);
        assert_eq!(g.r.seen, Seen::Flying);
        g.busy(100);
        g.s.flying = false;
        g.put(187, -1340, 1250);
        g.walk(-1000, 1250);
        // A battle on the way changes nothing; a flag while he walks is a scene right there.
        g.busy(300);
        g.tick();
        g.s.flags.push(0x1A0);
        g.walk(-900, 1250);
        g.walk(-500, 1250);
        let w = g.r.finish();
        assert_eq!(kinds(&w), [Kind::Reach, Kind::Land, Kind::Scene, Kind::Reach]);
        assert_eq!((w[0].chunk, w[0].x, w[0].line[0], w[0].line.len()), (2, -1700, [0, 1900, 0], 2));
        assert_eq!((w[1].chunk, w[1].x, w[1].z, w[1].line.len()), (187, -1340, 1250, 0));
        assert_eq!((w[2].x, w[2].flag, w[2].line[0]), (-1000, 0x1A0, [187, -1340, 1250]));
        assert_eq!((w[3].x, w[3].line[0]), (-500, [187, -1000, 1250]));
    }

    #[test]
    fn a_load_and_an_undo() {
        let mut g = Game::at(78, 0, 0);
        g.walk(300, 0);
        g.busy(20);
        g.put(324, 0, 0);
        g.walk(200, 0);
        assert_eq!(kinds(g.r.waypoints()), [Kind::Door]);
        // A state is loaded: he is elsewhere with another story behind him. No door, no scene.
        g.s.flags = (0x40..0x80).collect();
        g.put(400, -500, -500);
        g.walk(-300, -500);
        assert_eq!((g.r.loads, g.r.waypoints().len(), g.r.walked() > 0), (1, 1, true));
        // The emulator's clock going back is a load too.
        g.s.frame = 10;
        g.put(78, 0, 0);
        assert_eq!((g.r.loads, g.r.waypoints().len()), (2, 1));
        g.walk(120, 0);
        assert!(g.r.mark());
        g.walk(240, 0);
        // Taking the mark back gives its walk to what comes next.
        assert!(g.r.undo());
        g.busy(20);
        g.put(324, 0, 0);
        let w = g.r.finish();
        assert_eq!(kinds(&w), [Kind::Door, Kind::Door]);
        assert_eq!((w[1].x, w[1].line.first(), w[1].line.last()), (240, Some(&[78, 0, 0]), Some(&[78, 240, 0])));
        // Nothing shown yet: no mark.
        assert!(!Recorder::new().mark());
    }

    #[test]
    fn a_door_seen_in_two_steps_is_one_door() {
        // His spot changes a sample before the map's number does.
        let mut g = Game::at(78, 700, -104);
        g.walk(736, -104);
        g.busy(40);
        g.put(78, -784, -720);
        g.put(324, -784, -720);
        g.walk(-700, -720);
        // And the other way round at the next door: the number first.
        g.busy(40);
        g.put(77, -700, -720);
        g.put(77, 100, 100);
        g.walk(160, 100);
        let w = g.r.finish();
        let seen: Vec<(Kind, u16, i16, i16)> = w.iter().map(|w| (w.kind, w.chunk, w.x, w.z)).collect();
        assert_eq!(seen, [(Kind::Door, 78, 736, -104), (Kind::Door, 324, -700, -720)]);
        assert_eq!(w[1].line.first(), Some(&[324, -784, -720]));
    }

    #[test]
    fn a_walk_is_tidied() {
        let line: Vec<[i32; 3]> = (0..200).map(|i| [78, i * 16, if i < 100 { (i % 2) * 4 } else { (i - 100) * 16 }]).collect();
        let t = tidy(&line, 8);
        assert_eq!((t.first(), t.last(), t.len()), (line.first(), line.last(), 3));
        assert_eq!(t[1], [78, 100 * 16, 0]);
        assert_eq!(length(&[[78, 0, 0], [78, 300, 400]]), 500);
        // Two maps with no way between them stay as they are.
        assert_eq!(tidy(&[[78, 0, 0], [324, 0, 0], [324, 5, 0]], 8).len(), 3);
    }
}
