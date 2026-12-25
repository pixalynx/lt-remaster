//! How to start a walk-in scene from nothing, as the live title does: the flags to set and where
//! the Knight stands so that the game's trigger scan ([`crate::trigger::fired`]) picks this scene.

use super::SceneEntry;
use crate::edit::scene::record_of;
use crate::npc::ActorRecord;
use crate::trigger::{fired, TriggerGroup, TriggerRecord};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartAt {
    pub x: i16,
    pub z: i16,
    /// The flag its trigger waits for; 0 = none.
    pub flag: u16,
    /// Other flags to set.
    pub also: Vec<u16>,
}

/// What the game starts at a spot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Starts {
    /// The scene of this actor record.
    Scene(u32),
    /// A door to this chunk.
    Door(u16),
}

/// What starts when the Knight stands at (`x`, `z`), doors first.
pub fn starts(groups: &[TriggerGroup], actors: &[ActorRecord], chunk: u32, x: i16, z: i16, flag: &dyn Fn(u16) -> bool) -> Option<Starts> {
    let all: Vec<Starts> = fired(groups, chunk, x, z, flag)
        .into_iter()
        .filter_map(|r| match r {
            TriggerRecord::Door { to, .. } => Some(Starts::Door(*to)),
            TriggerRecord::Talk { actor, .. } => record_of(actors, *actor).map(|r| Starts::Scene(r as u32)),
            _ => None,
        })
        .collect();
    all.iter().find(|s| matches!(s, Starts::Door(_))).or(all.first()).copied()
}

/// How to start `e`. `needed` are flags the scene wants besides its own; one that would hide the
/// scene behind another part of its trigger list is left out. `always` are set in any case.
/// `fits` says whether a spot is on the ground and the chunk still loads the scene's pack.
pub fn start(groups: &[TriggerGroup], actors: &[ActorRecord], e: &SceneEntry, needed: &[u16], always: &[u16], fits: &dyn Fn(i16, i16, &[u16]) -> bool) -> Option<StartAt> {
    let wakes = |r: &TriggerRecord| matches!(r, TriggerRecord::Talk { actor, x, z, .. } if (*x, *z) == (e.x, e.z) && record_of(actors, *actor).map(|r| r as u32) == Some(e.slot));
    let mut entries: Vec<(&TriggerGroup, usize)> = groups
        .iter()
        .filter(|g| g.chunk as i32 == e.chunk as i32)
        .flat_map(|g| (0..g.rungs.len()).map(move |i| (g, i)))
        .filter(|(g, i)| g.rungs[*i].records.iter().any(wakes))
        .collect();
    entries.sort_by_key(|(g, i)| g.rungs[*i].flag != e.flag);
    // The spot itself, then the closest ones in its box: a door may share it.
    let mut steps: Vec<(i16, i16)> = (-4..=4).flat_map(|a| (-4..=4).map(move |b| (a * 8, b * 8))).collect();
    steps.sort_by_key(|(a, b)| (*a as i32).pow(2) + (*b as i32).pow(2));
    entries.into_iter().find_map(|(g, i)| {
        let flag = g.rungs[i].flag;
        let mut also: Vec<u16> = needed.iter().copied().filter(|f| *f != 0 && *f != flag && !always.contains(f) && !g.rungs[..i].iter().any(|r| r.flag == *f)).collect();
        also.sort_unstable();
        also.dedup();
        let set: Vec<u16> = always.iter().chain(&also).copied().chain((flag != 0).then_some(flag)).collect();
        steps.iter().map(|(a, b)| (e.x.saturating_add(*a), e.z.saturating_add(*b))).find_map(|(x, z)| {
            let ours = starts(groups, actors, e.chunk as u32, x, z, &|f| set.contains(&f)) == Some(Starts::Scene(e.slot));
            (ours && fits(x, z, &set)).then(|| StartAt { x, z, flag, also: also.clone() })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::SceneKind;
    use crate::trigger::Rung;

    fn talk(x: i16, z: i16, actor: u16) -> TriggerRecord {
        TriggerRecord::Talk { at: 0, x, z, actor }
    }

    fn door(x: i16, z: i16) -> TriggerRecord {
        TriggerRecord::Door { at: 0, x, z, facing: 0, to: 9, tx: 0, tz: 0, flags: 0, pack: 0, music: 0 }
    }

    fn group(pass: u8, rungs: Vec<(u16, Vec<TriggerRecord>)>) -> TriggerGroup {
        TriggerGroup { pass, at: 0, chunk: 5, rungs: rungs.into_iter().map(|(flag, records)| Rung { at: 0, flag, records }).collect() }
    }

    fn entry(slot: u32, flag: u16) -> SceneEntry {
        SceneEntry { kind: SceneKind::Trigger, slot, chunk: 5, flag, x: 100, z: 0, script: 0, speaker: None, line: None, lines: 0, tags: Vec::new(), added: false, removed: false }
    }

    /// Slots 0 and 1 are the party, so records and slots line up here.
    fn actors() -> Vec<ActorRecord> {
        (0..2).map(|slot| ActorRecord { slot, ..Default::default() }).collect()
    }

    const ANY: &dyn Fn(i16, i16, &[u16]) -> bool = &|_, _, _| true;

    #[test]
    fn only_the_first_set_part_of_the_list_counts() {
        let g = [group(1, vec![(7, vec![talk(500, 0, 0)]), (0, vec![talk(100, 0, 1)])])];
        assert_eq!(starts(&g, &actors(), 5, 100, 0, &|_| false), Some(Starts::Scene(1)));
        assert_eq!(starts(&g, &actors(), 5, 100, 0, &|f| f == 7), None);
        // So a flag the scene would like is left out when it hides the scene.
        assert_eq!(start(&g, &actors(), &entry(1, 0), &[7, 8], &[], ANY), Some(StartAt { x: 100, z: 0, flag: 0, also: vec![8] }));
        // One that is always set can't be.
        assert_eq!(start(&g, &actors(), &entry(1, 0), &[], &[7], ANY), None);
    }

    #[test]
    fn the_flag_comes_from_the_list() {
        // In every part of its list, so the catalogue says "always", but there's no part without a flag.
        let g = [group(1, vec![(3, vec![talk(100, 0, 1)])])];
        assert_eq!(start(&g, &actors(), &entry(1, 0), &[], &[], ANY).unwrap().flag, 3);
    }

    #[test]
    fn a_door_on_the_same_spot_is_kept_out_of_reach() {
        let g = [group(0, vec![(0, vec![door(100, -16)])]), group(1, vec![(0, vec![talk(100, 0, 1)])])];
        assert_eq!(starts(&g, &actors(), 5, 100, 0, &|_| false), Some(Starts::Door(9)));
        let at = start(&g, &actors(), &entry(1, 0), &[], &[], ANY).unwrap();
        assert_eq!((at.x, at.z), (100, 24));
        assert_eq!(start(&g, &actors(), &entry(1, 0), &[], &[], &|_, z, _| z <= 0), None);
    }
}
