//! The other players online, drawn as Knights (docs/research/15-multiplayer.md, mode A).
//!
//! Living Tool hands Remastered where each player in the room stands, already put in the local
//! Knight's chunk frame and smoothed (`lt_emu_protocol::Request::Puppets`; `lt_online::World::placed`).
//! Each is drawn with the local Knight's own model and texture, turned and moved to the player's
//! place: no character record is lent, nothing is written to the machine, and the game's five-NPC
//! draw limit doesn't apply.
//!
//! **Poses.** A player's animation comes as a number (the Knight's +0x14). What each looks like is
//! learned from the local Knight: while he plays an animation, his posed vertices are kept tick by
//! tick until the last of them repeat the ones before, which is one loop of it, exactly as the game
//! blends it (the village's walk: 24 ticks; the first few, out of standing, aren't in it). A player is then
//! drawn through that loop a tick at a time. One whose animation the local Knight hasn't played
//! yet is drawn in his pose of the moment.
//!
//! **Parts.** Each of the Knight's parts is placed as it is relative to him: his part's world
//! matrix taken back through his own (`turn_y(0x800 − dir)`, moved to his position, as the game
//! builds an NPC's), then out through the player's.

use std::collections::HashMap;

use lt_assets::{CharacterUse, PartUse};
use lt_scene::{Matrix, CHARACTER_BYTES};

use crate::crowd::{compose, turn_y, Actor};
use crate::play::Tick;

/// Character indices puppets are drawn with, past every record's: a player keeps theirs
/// (`FIRST_INDEX + id`), so the views between two ticks (LT-113) blend each from where it was.
pub const FIRST_INDEX: u16 = 0x1000;
/// The ticks of a loop kept when the poses never repeat (4 s): it's then played as it is.
pub const LONGEST_LOOP: usize = 120;
/// The fewest ticks a repeat must run for before it's taken as a loop: two poses the same at the
/// top of a breath aren't a loop of one.
pub const SURE: usize = 8;

/// Another player, as Living Tool places them: in the local Knight's chunk frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Other {
    pub id: u32,
    pub x: i32,
    pub h: i16,
    pub z: i32,
    pub yaw: u16,
    pub anim: u8,
}

/// The Knight's vertices for one tick, part by part.
type Pose = Vec<Vec<[i16; 3]>>;

/// An animation of the local Knight's, and how many parts he was drawn with.
type Key = (u8, usize);

/// What the native view keeps between ticks to draw the others.
#[derive(Default)]
pub struct Puppets {
    /// One loop per animation the local Knight has played; `false` while it's only as far as he
    /// got (he stopped before it repeated), which stands in until a whole one is learned.
    loops: HashMap<Key, (Vec<Pose>, bool)>,
    /// The animation being learned, and its poses so far.
    learning: Option<(Key, Vec<Pose>)>,
    /// Where each player is in their loop: their animation and the tick in it.
    at: HashMap<u32, (u8, usize)>,
}

impl Puppets {
    pub fn new() -> Puppets {
        Puppets::default()
    }

    /// The animations learned, with each loop's length and whether it's whole.
    pub fn learned(&self) -> Vec<(u8, usize, bool)> {
        let mut v: Vec<(u8, usize, bool)> = self.loops.iter().map(|(k, (l, whole))| (k.0, l.len(), *whole)).collect();
        v.sort();
        v
    }

    /// Keeps one tick of the local Knight playing `anim`.
    fn learn(&mut self, anim: u8, pose: Pose) {
        let key = (anim, pose.len());
        // Another animation: what was seen of the last stands in until a whole loop is.
        if self.learning.as_ref().is_some_and(|(k, _)| *k != key) {
            if let Some((k, poses)) = self.learning.take() {
                self.stand_in(k, poses);
            }
        }
        if self.loops.get(&key).is_some_and(|l| l.1) {
            return;
        }
        let poses = &mut self.learning.get_or_insert_with(|| (key, Vec::new())).1;
        poses.push(pose);
        let n = poses.len();
        // The last L poses are the L before them again, for long enough to be sure: one loop.
        let repeats = |l: usize| n >= l + l.max(SURE) && (0..l.max(SURE)).all(|i| poses[n - 1 - i] == poses[n - 1 - l - i]);
        if let Some(l) = (1..=n / 2).find(|&l| repeats(l)) {
            let whole = poses.split_off(n - l);
            self.loops.insert(key, (whole, true));
            self.learning = None;
        } else if n >= 2 * LONGEST_LOOP {
            let some = poses.split_off(n - LONGEST_LOOP);
            self.learning = None;
            self.stand_in(key, some);
        }
    }

    /// Keeps `poses`, the part of an animation seen, until a whole loop of it is: unless a whole
    /// one or a longer part is kept already.
    fn stand_in(&mut self, key: Key, poses: Vec<Pose>) {
        let kept = self.loops.get(&key).is_some_and(|(l, whole)| *whole || l.len() >= poses.len());
        if !poses.is_empty() && !kept {
            self.loops.insert(key, (poses, false));
        }
    }

    /// The next pose of `o`'s loop, a tick on from the last; `None` if their animation isn't known.
    fn pose_of(&mut self, o: &Other, parts: usize) -> Option<Pose> {
        let (poses, _) = self.loops.get(&(o.anim, parts))?;
        let i = match self.at.get_mut(&o.id) {
            Some(at) if at.0 == o.anim => {
                at.1 += 1;
                at.1
            }
            _ => {
                self.at.insert(o.id, (o.anim, 0));
                0
            }
        };
        poses.get(i % poses.len()).cloned()
    }

    /// Learns from this tick's local Knight, then adds `others` to the tick's characters, each a
    /// Knight where they stand. Draws nothing when the Knight isn't drawn (a battle, a scene
    /// without him). The number drawn.
    pub fn show(&mut self, tick: &mut Tick, others: &[Other]) -> usize {
        let Some(cam) = tick.record.camera.clone() else { return 0 };
        let Some(knight) = tick.frame.characters.iter().find(|c| c.index == 0).cloned() else { return 0 };
        if tick.record.actors.len() < CHARACTER_BYTES || knight.parts.is_empty() {
            return 0;
        }
        let me = Actor(&tick.record.actors[..CHARACTER_BYTES]);
        let now: Pose = knight.parts.iter().map(|p| p.vertices.clone()).collect();
        self.learn(me.anim(), now.clone());
        let home = placed_at(me.position(), me.dir());
        let rel: Vec<Option<Matrix>> = knight.parts.iter().map(|p| relative(&home, &p.world)).collect();
        for o in others {
            let them = placed_at([o.x, i32::from(o.h), o.z], o.yaw as i16);
            let posed = self.pose_of(o, knight.parts.len()).unwrap_or_else(|| now.clone());
            let parts = knight
                .parts
                .iter()
                .zip(&rel)
                .zip(posed)
                .map(|((p, r), vertices)| {
                    let world = r.as_ref().map_or(them, |r| then(&them, r));
                    PartUse { object: p.object, world, model_view: compose(&cam.view, &world), vertices, entry: p.entry, light: p.light, arena_light: p.arena_light }
                })
                .collect();
            tick.frame.characters.push(CharacterUse { index: FIRST_INDEX.wrapping_add(o.id as u16), mesh: knight.mesh, texture: knight.texture, source: knight.source.clone(), parts });
        }
        self.at.retain(|id, _| others.iter().any(|o| o.id == *id));
        others.len()
    }
}

/// The world matrix the game builds for a character at `position` facing `dir`.
pub fn placed_at(position: [i32; 3], dir: i16) -> Matrix {
    Matrix { m: turn_y(0x800 - i32::from(dir)), t: position }
}

/// `part` as seen from `home` (`home⁻¹ · part`); `None` when it's `home` itself, near enough (the
/// fixed point's rounding), so the player's own matrix is used exactly.
pub fn relative(home: &Matrix, part: &Matrix) -> Option<Matrix> {
    let mut m = [[0i16; 3]; 3];
    for (r, row) in m.iter_mut().enumerate() {
        for (k, v) in row.iter_mut().enumerate() {
            // A turn's inverse is its transpose.
            *v = ((0..3).map(|j| i64::from(home.m[j][r]) * i64::from(part.m[j][k])).sum::<i64>() >> 12) as i16;
        }
    }
    let d = [0, 1, 2].map(|j| part.t[j] - home.t[j]);
    let t = [0, 1, 2].map(|r| ((0..3).map(|j| i64::from(home.m[j][r]) * i64::from(d[j])).sum::<i64>() >> 12) as i32);
    let same = (0..3).all(|r| (0..3).all(|k| (i32::from(m[r][k]) - if r == k { 4096 } else { 0 }).abs() <= 2)) && t.iter().all(|v| v.abs() <= 1);
    (!same).then_some(Matrix { m, t })
}

/// `a · b`.
pub fn then(a: &Matrix, b: &Matrix) -> Matrix {
    let mut m = [[0i16; 3]; 3];
    for (r, row) in m.iter_mut().enumerate() {
        for (k, v) in row.iter_mut().enumerate() {
            *v = ((0..3).map(|j| i64::from(a.m[r][j]) * i64::from(b.m[j][k])).sum::<i64>() >> 12) as i16;
        }
    }
    Matrix { m, t: a.place(b.t) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(v: i16) -> Pose {
        vec![vec![[v, 0, 0]]]
    }

    #[test]
    fn a_loop_is_learned_once_it_repeats() {
        let mut p = Puppets::new();
        // Out of standing (two poses that aren't in it), then a walk of 5 poses round and round:
        // whole once its last 8 ticks are the 8 before them, 5 on.
        p.learn(2, pose(-2));
        p.learn(2, pose(-1));
        for k in 0..12 {
            p.learn(2, pose(k % 5));
        }
        assert_eq!(p.learned(), []);
        p.learn(2, pose(12 % 5));
        assert_eq!(p.learned(), [(2, 5, true)]);
        // Standing still: a loop of one once 9 ticks are the same, not at 2.
        p.learn(0, pose(9));
        p.learn(0, pose(9));
        assert_eq!(p.learned(), [(2, 5, true)]);
        for _ in 0..7 {
            p.learn(0, pose(9));
        }
        assert_eq!(p.learned(), [(0, 1, true), (2, 5, true)]);
        // A loop cut short stands in, as far as it went; a longer part of it later replaces it.
        p.learn(3, pose(20));
        p.learn(3, pose(21));
        p.learn(0, pose(9));
        assert_eq!(p.learned(), [(0, 1, true), (2, 5, true), (3, 2, false)]);
        for k in 0..3 {
            p.learn(3, pose(30 + k));
        }
        p.learn(0, pose(9));
        assert_eq!(p.learned(), [(0, 1, true), (2, 5, true), (3, 3, false)]);
        p.learn(3, pose(40));
        p.learn(0, pose(9));
        assert_eq!(p.learned(), [(0, 1, true), (2, 5, true), (3, 3, false)]);
    }

    #[test]
    fn a_player_walks_through_the_loop_a_tick_at_a_time() {
        let mut p = Puppets::new();
        for k in 0..11 {
            p.learn(2, pose(k % 3));
        }
        assert_eq!(p.learned(), [(2, 3, true)]);
        let o = Other { id: 7, x: 0, h: 0, z: 0, yaw: 0, anim: 2 };
        let seen: Vec<i16> = (0..5).map(|_| p.pose_of(&o, 1).unwrap()[0][0][0]).collect();
        // From where the loop was cut, on round it.
        assert!((0..4).all(|i| seen[i + 1] == (seen[i] + 1) % 3), "{seen:?}");
        // Another animation starts from its first pose; one not learned isn't known.
        assert_eq!(p.pose_of(&Other { anim: 5, ..o }, 1), None);
    }

    #[test]
    fn parts_follow_the_player_as_they_follow_the_knight() {
        let home = placed_at([100, -40, 200], 0x400);
        // The body: his own matrix. The player's is used exactly.
        assert_eq!(relative(&home, &home), None);
        // A part 30 up and 50 ahead of him, turned with him.
        let ahead = Matrix { m: home.m, t: home.place([0, -30, 50]) };
        let rel = relative(&home, &ahead).expect("not his own");
        let them = placed_at([-500, -10, 900], 0xC00);
        let part = then(&them, &rel);
        let want = them.place([0, -30, 50]);
        assert!((0..3).all(|i| (part.t[i] - want[i]).abs() <= 1), "{:?} against {want:?}", part.t);
        assert!((0..3).all(|r| (0..3).all(|k| (part.m[r][k] - them.m[r][k]).abs() <= 2)));
    }
}
