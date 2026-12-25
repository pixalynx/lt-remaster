//! Step records the project adds (screen 21 §5.3): a spot that sets or clears
//! one flag while the hero stands on it, with no program.
//!
//! A step is a Tier-1 record of type 8 (set) or 9 (clear) among a pack's added
//! records ([`super::door`]), so it is laid out, read back and removed with the
//! doors and scene triggers. What its author has to know comes from
//! `ScanFieldEventTriggers` (0x8018FFF8), which scans every frame:
//!
//! - in the rung that counts, only the *first* record whose box holds the hero
//!   runs. A step whose box overlaps another record's in the same rung hides it
//!   or is hidden by it, and a step under the scene it leads to starts that
//!   scene again as soon as it ends. [`put`] refuses both ([`overlaps`]);
//! - a step doesn't spend the flag it waits for, as a scene does: while that
//!   flag is set, its rung hides the chunk's rungs below it ([`Put::hides`]).
//!   [`super::door`] puts the rung of the flag it sets above it, so the scene a
//!   step leads to still starts.
//!
//! A step has no actor record to name it by, and its offset moves whenever the
//! pack is laid out again. Its [`Step::key`] is its spot, which stays.

use std::collections::BTreeMap;

use crate::npc::NpcPack;
use crate::trigger::TriggerRecord;

use super::door::{self, Added};
use super::trigger::is_off;
use super::{EditError, Result};

/// Two records' boxes (±0x20 around each) share a spot when they are this near on both axes.
pub const OVERLAP: i32 = 0x40;

/// What a step does, where and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewStep {
    pub chunk: u16,
    pub x: i16,
    pub z: i16,
    /// The flag it sets, or clears.
    pub flag: u16,
    pub set: bool,
    /// The flag it waits for; 0 = in every story state.
    pub cue: u16,
}

impl NewStep {
    fn record(&self) -> TriggerRecord {
        let (x, z, flag) = (self.x, self.z, self.flag);
        if self.set {
            TriggerRecord::Set { at: 0, x, z, flag }
        } else {
            TriggerRecord::Clear { at: 0, x, z, flag }
        }
    }

    fn added(&self) -> Added {
        Added { chunk: self.chunk as i16, record: self.record(), cue: self.cue }
    }

    fn of(a: &Added) -> Option<Self> {
        let (x, z, flag, set) = match a.record {
            TriggerRecord::Set { x, z, flag, .. } => (x, z, flag, true),
            TriggerRecord::Clear { x, z, flag, .. } => (x, z, flag, false),
            _ => return None,
        };
        Some(Self { chunk: a.chunk as u16, x, z, flag, set, cue: a.cue })
    }
}

/// A step the project added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// `s<chunk>.<x>.<z>`, with `.2`, `.3` … for more steps on the same spot (each waits for a flag of its own).
    pub key: String,
    /// Its index in [`door::recover`]'s list.
    pub index: usize,
    pub step: NewStep,
}

/// A step record of a pack, the game's own or the project's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// D-relative. A retail record keeps its retail offset.
    pub at: u32,
    /// The project's: how to name it ([`Step::key`]).
    pub key: Option<String>,
    pub step: NewStep,
}

/// What [`put`] made.
#[derive(Debug, Clone)]
pub struct Put {
    pub bytes: Vec<u8>,
    pub key: String,
    /// The flags whose rungs on its chunk don't count while the step's cue is set, for as long as it stays set:
    /// those with a record on the map that the step's rung hasn't.
    pub hides: Vec<u16>,
}

fn keyed(added: &[Added]) -> Vec<Step> {
    let mut seen: BTreeMap<(u16, i16, i16), usize> = BTreeMap::new();
    added
        .iter()
        .enumerate()
        .filter_map(|(index, a)| Some((index, NewStep::of(a)?)))
        .map(|(index, step)| {
            let n = seen.entry((step.chunk, step.x, step.z)).or_default();
            *n += 1;
            let nth = if *n > 1 { format!(".{n}") } else { String::new() };
            Step { key: format!("s{}.{}.{}{nth}", step.chunk, step.x, step.z), index, step }
        })
        .collect()
}

/// The steps `current` adds.
pub fn list(retail: &[u8], current: &[u8]) -> Result<Vec<Step>> {
    Ok(keyed(&door::recover(retail, current)?))
}

/// Every step record of a pack, each once, whatever the rungs it is copied into.
pub fn all(retail: &[u8], current: &[u8]) -> Result<Vec<Seen>> {
    let (groups, marks) = door::view(retail, current)?;
    let mut ours: BTreeMap<usize, Step> = list(retail, current)?.into_iter().map(|s| (s.index, s)).collect();
    let marks: BTreeMap<u32, usize> = marks.into_iter().collect();
    let theirs = door::locate(retail, current)?;
    let mut out = Vec::new();
    for g in groups.iter().filter(|g| g.chunk >= 0) {
        for r in &g.rungs {
            for rec in &r.records {
                let Some(step) = NewStep::of(&Added { chunk: g.chunk, record: rec.clone(), cue: r.flag }) else { continue };
                let at = super::trigger::record_pos(rec).0;
                match marks.get(&at) {
                    // Its copies in other rungs find it taken.
                    Some(k) => out.extend(ours.remove(k).map(|s| Seen { at, key: Some(s.key), step: s.step })),
                    None if theirs.contains_key(&at) => out.push(Seen { at, key: None, step }),
                    None => {}
                }
            }
        }
    }
    Ok(out)
}

/// The step records of a pack on its own, as its tables list them.
pub fn plain(pack: &NpcPack, bytes: &[u8]) -> Vec<Seen> {
    let mut out = Vec::new();
    for g in pack.triggers(bytes).iter().filter(|g| g.chunk >= 0) {
        for r in &g.rungs {
            for rec in &r.records {
                if let Some(step) = NewStep::of(&Added { chunk: g.chunk, record: rec.clone(), cue: r.flag }) {
                    out.push(Seen { at: super::trigger::record_pos(rec).0, key: None, step });
                }
            }
        }
    }
    out
}

/// The records whose box shares a spot with `record`'s in a rung that has both (table 2, where added
/// records go: the game scans each table on its own). `record` counts once per rung, so a second one
/// just like it overlaps.
pub fn overlaps(current: &[u8], chunk: u16, record: &TriggerRecord) -> Vec<TriggerRecord> {
    let Some(pack) = NpcPack::parse(current) else { return Vec::new() };
    let words = door::words(record);
    let (x, z) = record.spot();
    let near = |r: &TriggerRecord| {
        let (rx, rz) = r.spot();
        (rx as i32 - x as i32).abs() <= OVERLAP && (rz as i32 - z as i32).abs() <= OVERLAP
    };
    let mut out: Vec<TriggerRecord> = Vec::new();
    for g in pack.triggers(current).iter().filter(|g| g.pass == 1 && g.chunk as u16 == chunk) {
        for r in &g.rungs {
            let Some(me) = r.records.iter().position(|q| door::words(q) == words) else { continue };
            for q in r.records.iter().enumerate().filter(|(k, q)| *k != me && near(q)).map(|(_, q)| q) {
                if !out.iter().any(|o| door::words(o) == door::words(q)) {
                    out.push(q.clone());
                }
            }
        }
    }
    out
}

fn what(r: &TriggerRecord) -> &'static str {
    match r {
        TriggerRecord::Door { .. } => "A door",
        TriggerRecord::Talk { .. } => "A scene's spot",
        TriggerRecord::Set { .. } | TriggerRecord::Clear { .. } => "Another step",
        TriggerRecord::Other { .. } => "Another record",
    }
}

/// `other` is in the way of a record at (`x`, `z`).
fn apart((x, z): (i16, i16), other: &TriggerRecord, what: &str) -> EditError {
    let (ox, oz) = other.spot();
    EditError::new(
        "STEP_OVERLAP",
        format!("{what} at ({ox}, {oz}) is too near ({x}, {z}): where the hero stands in both, the game runs only one. Keep them more than {OVERLAP} units apart, along x or z."),
    )
}

/// The rungs below the step's own on its chunk that something is held back in, by flag. A rung whose
/// records are all off the map (a blank base's retail ones) or in the step's rung too loses nothing.
fn hidden(current: &[u8], s: &NewStep) -> Vec<u16> {
    let Some(pack) = NpcPack::parse(current).filter(|_| s.cue != 0) else { return Vec::new() };
    let groups = pack.triggers(current);
    let Some(g) = groups.iter().find(|g| g.pass == 1 && g.chunk as u16 == s.chunk) else { return Vec::new() };
    let Some(own) = g.rungs.iter().position(|r| r.flag == s.cue) else { return Vec::new() };
    let here: Vec<_> = g.rungs[own].records.iter().map(door::words).collect();
    let held = |r: &TriggerRecord| {
        let (x, z) = r.spot();
        !is_off(x, z) && !here.contains(&door::words(r))
    };
    let mut out: Vec<u16> = Vec::new();
    for r in g.rungs[own + 1..].iter().filter(|r| r.flag != 0 && r.flag != s.cue && r.records.iter().any(held)) {
        if !out.contains(&r.flag) {
            out.push(r.flag);
        }
    }
    out
}

/// The flag that keeps the record at (`x`, `z`) from running with the flags `on` tells: the game scans
/// only the first rung on the chunk whose flag is set, and that one has no record there. None when the
/// record runs, or when no rung holds at all.
pub fn held_by(current: &[u8], chunk: u16, x: i16, z: i16, on: impl Fn(u16) -> bool) -> Option<u16> {
    let pack = NpcPack::parse(current)?;
    let groups = pack.triggers(current);
    let live = groups.iter().find(|g| g.pass == 1 && g.chunk as u16 == chunk)?.rungs.iter().find(|r| r.flag == 0 || on(r.flag))?;
    (live.flag != 0 && !live.records.iter().any(|r| r.spot() == (x, z))).then_some(live.flag)
}

fn unknown(key: &str) -> EditError {
    EditError::new("STEP_UNKNOWN", format!("This pack has no added step {key}: it may have been moved or removed. Read the story again."))
}

/// `current` with step `s`, in place of the one called `old` when given.
pub fn put(retail: &[u8], current: &[u8], old: Option<&str>, s: &NewStep) -> Result<Put> {
    if s.flag == 0 {
        return Err(EditError::new("STEP_FLAG", "Flag 0 means \"always\" to the game: a step needs a flag of its own."));
    }
    if s.set && s.cue == s.flag {
        return Err(EditError::new("STEP_NOTHING", format!("0x{:03X} is already set when the step works, so setting it does nothing. Pick another flag, or clear it instead.", s.flag)));
    }
    door::check(&s.record())?;
    let mut added = door::recover(retail, current)?;
    match old {
        Some(key) => {
            let k = keyed(&added).into_iter().find(|o| o.key == key).ok_or_else(|| unknown(key))?.index;
            added[k] = s.added();
        }
        None => added.push(s.added()),
    }
    let (bytes, _) = door::apply(retail, current, &added)?;
    if let Some(other) = overlaps(&bytes, s.chunk, &s.record()).first() {
        return Err(apart((s.x, s.z), other, what(other)));
    }
    let key = list(retail, &bytes)?.into_iter().find(|o| o.step == *s).ok_or_else(|| unknown("yet"))?.key;
    let hides = hidden(&bytes, s);
    Ok(Put { bytes, key, hides })
}

/// `current` without the step called `key`, and what it was.
pub fn remove(retail: &[u8], current: &[u8], key: &str) -> Result<(Vec<u8>, NewStep)> {
    let mut added = door::recover(retail, current)?;
    let s = keyed(&added).into_iter().find(|o| o.key == key).ok_or_else(|| unknown(key))?;
    added.remove(s.index);
    Ok((door::apply(retail, current, &added)?.0, s.step))
}

/// Refuses a scene trigger at (`x`, `z`) that shares a spot with a step: the scene would hide it, or
/// the step would set its flag again under the hero's feet as the scene ends.
pub fn clear_of_steps(current: &[u8], chunk: u16, x: i16, z: i16) -> Result<()> {
    let Some(pack) = NpcPack::parse(current) else { return Ok(()) };
    let groups = pack.triggers(current);
    let talks = groups.iter().filter(|g| g.pass == 1 && g.chunk as u16 == chunk).flat_map(|g| &g.rungs).flat_map(|r| &r.records);
    for t in talks.filter(|r| matches!(r, TriggerRecord::Talk { .. }) && r.spot() == (x, z)) {
        if let Some(s) = overlaps(current, chunk, t).iter().find(|r| matches!(r, TriggerRecord::Set { .. } | TriggerRecord::Clear { .. })) {
            return Err(apart((x, z), s, "A step"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trigger::fired;

    const A: u16 = 0x205;
    const B: u16 = 0x206;

    /// Two actors, table 1 empty, table 2 with chunk 78: a rung on flag 30 (a talk record), then an
    /// always-rung (a door and a step that sets flag 0x20).
    fn pack() -> Vec<u8> {
        let mut b = vec![0u8; 0x20];
        b[0..4].copy_from_slice(&0x10u32.to_le_bytes());
        b[4..8].copy_from_slice(&0x20u32.to_le_bytes());
        let mut d: Vec<u8> = Vec::new();
        d.extend_from_slice(&2u32.to_le_bytes());
        d.extend(std::iter::repeat_n(0u8, 32));
        let pass1 = d.len() as i16 + 4;
        for v in [pass1, 0] {
            d.extend_from_slice(&i16::to_le_bytes(v));
        }
        let rungs: [i16; 6] = [30, -1170, -800, 10, 4, 0x7FFF];
        let always: [i16; 14] = [0, 100, 200, 2, 79, 10, 20, 0, 0x0102, 400, 400, 8, 0x20, 0x7FFF];
        for v in [1, 78, 2].iter().chain(&rungs).chain(&always) {
            d.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&d);
        b.resize(0x800, 0);
        b
    }

    fn step(x: i16, z: i16, flag: u16, cue: u16) -> NewStep {
        NewStep { chunk: 78, x, z, flag, set: true, cue }
    }

    /// The step records that run with the hero at (x, z) and `flags` set.
    fn runs(b: &[u8], x: i16, z: i16, flags: &[u16]) -> Vec<Vec<i16>> {
        let groups = NpcPack::parse(b).unwrap().triggers(b);
        fired(&groups, 78, x, z, &|f| flags.contains(&f)).into_iter().map(door::words).collect()
    }

    #[test]
    fn a_step_works_in_every_story_state_and_goes_away() {
        let retail = pack();
        let s = step(-300, 96, A, 0);
        let p = put(&retail, &retail, None, &s).unwrap();
        assert_eq!((p.key.as_str(), p.hides.as_slice()), ("s78.-300.96", &[][..]));
        for flags in [&[][..], &[30][..]] {
            assert_eq!(runs(&p.bytes, -290, 100, flags), vec![vec![-300, 96, 8, A as i16]], "with {flags:?}");
        }
        assert!(runs(&p.bytes, -300, 96 + 0x21, &[]).is_empty(), "a step past its box");
        assert_eq!(list(&retail, &p.bytes).unwrap(), vec![Step { key: p.key.clone(), index: 0, step: s }]);
        let (clean, was) = remove(&retail, &p.bytes, &p.key).unwrap();
        assert_eq!((clean, was), (retail.clone(), s));
        assert_eq!(remove(&retail, &retail, &p.key).unwrap_err().code, "STEP_UNKNOWN");
    }

    #[test]
    fn every_step_is_seen_once() {
        let retail = pack();
        assert_eq!(all(&retail, &retail).unwrap(), plain(&NpcPack::parse(&retail).unwrap(), &retail));
        let one = put(&retail, &retail, None, &step(-300, 96, A, 0)).unwrap().bytes;
        let two = put(&retail, &one, None, &step(-600, 96, B, A)).unwrap().bytes;
        // The tables hold the first in three rungs (its own copy per rung), and the retail one in two.
        assert!(plain(&NpcPack::parse(&two).unwrap(), &two).len() > 3);
        let seen = all(&retail, &two).unwrap();
        let mut keys: Vec<Option<&str>> = seen.iter().map(|s| s.key.as_deref()).collect();
        keys.sort();
        assert_eq!(keys, vec![None, Some("s78.-300.96"), Some("s78.-600.96")]);
        let cue = |k: Option<&str>| seen.iter().find(|s| s.key.as_deref() == k).unwrap().step.cue;
        assert_eq!((cue(Some("s78.-300.96")), cue(Some("s78.-600.96")), cue(None)), (0, A, 0));
        let theirs = all(&retail, &retail).unwrap()[0].at;
        assert_eq!(seen.iter().find(|s| s.key.is_none()).unwrap().at, theirs, "a retail step keeps its offset");
    }

    #[test]
    fn a_step_can_change_and_keeps_the_others() {
        let retail = pack();
        let one = put(&retail, &retail, None, &step(-300, 96, A, 0)).unwrap();
        let two = put(&retail, &one.bytes, None, &step(-600, 96, B, 0)).unwrap();
        let clear = NewStep { set: false, x: -900, cue: B, ..step(0, 96, A, 0) };
        let moved = put(&retail, &two.bytes, Some(&one.key), &clear).unwrap();
        assert_eq!(moved.key, "s78.-900.96");
        assert_eq!(list(&retail, &moved.bytes).unwrap().iter().map(|s| s.step).collect::<Vec<_>>(), vec![clear, step(-600, 96, B, 0)]);
        assert_eq!(put(&retail, &moved.bytes, Some(&one.key), &clear).unwrap_err().code, "STEP_UNKNOWN");
        assert_eq!(runs(&moved.bytes, -900, 96, &[B]), vec![vec![-900, 96, 9, A as i16]]);
        assert!(runs(&moved.bytes, -900, 96, &[]).is_empty(), "its flag isn't set");
    }

    /// A step that waits for A and sets B doesn't spend A: whichever was added first, what waits for B
    /// has to start with both set.
    #[test]
    fn what_a_step_leads_to_goes_above_it() {
        let retail = pack();
        let first = step(-300, 96, B, A);
        let then = step(-600, 96, 0x207, B);
        for order in [[first, then], [then, first]] {
            let mut b = retail.clone();
            for s in &order {
                b = put(&retail, &b, None, s).unwrap().bytes;
            }
            assert_eq!(runs(&b, -300, 96, &[A]).len(), 1);
            assert_eq!(runs(&b, -600, 96, &[A, B]).len(), 1, "added {order:?}");
            let again = door::apply(&retail, &b, &door::recover(&retail, &b).unwrap()).unwrap().0;
            assert_eq!(again, b, "laying it out again keeps the order");
        }
        // Two steps that set each other's flag have no order to keep: both still lay out.
        let b = put(&retail, &put(&retail, &retail, None, &first).unwrap().bytes, None, &step(-600, 96, A, B)).unwrap().bytes;
        assert_eq!(door::apply(&retail, &b, &door::recover(&retail, &b).unwrap()).unwrap().0, b);
    }

    #[test]
    fn a_waiting_step_tells_what_it_hides() {
        let retail = pack();
        let p = put(&retail, &retail, None, &step(-300, 96, B, A)).unwrap();
        assert_eq!(p.hides, vec![30], "the chunk's own rung on flag 30");
        assert!(runs(&p.bytes, -1170, -800, &[30, A]).is_empty());
        assert_eq!(runs(&p.bytes, -1170, -800, &[30]).len(), 1);
        assert_eq!(runs(&p.bytes, 100, 200, &[A]).len(), 1, "doors keep working");
        // On a blank base the game's own records are off the map: nothing there is held back.
        let mut blank = retail.clone();
        let at = blank.windows(4).position(|w| w == [&(-1170i16).to_le_bytes()[..], &(-800i16).to_le_bytes()].concat()).unwrap();
        blank[at..at + 4].copy_from_slice(&[0x00, 0x70, 0x00, 0x70]);
        assert_eq!(put(&retail, &blank, None, &step(-300, 96, B, A)).unwrap().hides, Vec::<u16>::new());
    }

    #[test]
    fn a_flag_above_holds_a_waiting_step_back() {
        let retail = pack();
        let one = put(&retail, &retail, None, &step(-300, 96, 0x210, A)).unwrap().bytes;
        let two = put(&retail, &one, None, &step(-600, 96, 0x211, B)).unwrap().bytes;
        let held = |x: i16, flags: &[u16]| held_by(&two, 78, x, 96, |f| flags.contains(&f));
        assert_eq!((held(-300, &[A]), held(-600, &[B])), (None, None));
        // With both set, one rung comes first and the other step waits.
        let both = (held(-300, &[A, B]), held(-600, &[A, B]));
        assert!(both == (None, Some(A)) || both == (Some(B), None), "{both:?}");
        // The chunk's own rung on 30 is below both.
        assert_eq!(held(-300, &[A, 30]), None);
        assert_eq!(held(-300, &[30]), Some(30));
        // A step that works on every visit is in every rung.
        let always = put(&retail, &two, None, &step(-900, 96, 0x212, 0)).unwrap().bytes;
        assert_eq!(held_by(&always, 78, -900, 96, |f| [A, B, 30].contains(&f)), None);
    }

    #[test]
    fn records_that_share_a_spot_are_refused() {
        let retail = pack();
        let at = |x: i16, z: i16| put(&retail, &retail, None, &step(x, z, A, 0)).map(|p| p.key).map_err(|e| (e.code, e.message));
        let (code, message) = at(100 + 0x40, 200).unwrap_err();
        assert_eq!(code, "STEP_OVERLAP");
        assert!(message.starts_with("A door at (100, 200)"), "{message}");
        assert!(at(100 + 0x41, 200).is_ok());
        assert!(at(-1170, -800).unwrap_err().1.starts_with("A scene's spot"));
        // Waiting for a flag, it isn't in the rung on 30, so nothing is in its way there.
        assert!(put(&retail, &retail, None, &step(-1170, -800, B, A)).is_ok());
        // Two steps can share a spot when they wait for different flags.
        let one = put(&retail, &retail, None, &step(-300, 96, B, A)).unwrap().bytes;
        let two = put(&retail, &one, None, &step(-300, 96, A, 0x207)).unwrap();
        assert_eq!(two.key, "s78.-300.96.2");
        assert_eq!(put(&retail, &one, None, &step(-300, 96, B, A)).unwrap_err().code, "STEP_OVERLAP");
        // And a scene on a step.
        let p = put(&retail, &retail, None, &step(-1170 + 0x40, -800, B, 0x207)).unwrap().bytes;
        assert!(clear_of_steps(&p, 78, -1170, -800).is_ok(), "never in one rung");
        let mut added = door::recover(&retail, &p).unwrap();
        added.push(Added { chunk: 78, record: TriggerRecord::Talk { at: 0, x: -1170, z: -800, actor: 1 }, cue: 0x207 });
        let p = door::apply(&retail, &p, &added).unwrap().0;
        assert_eq!(clear_of_steps(&p, 78, -1170, -800).unwrap_err().code, "STEP_OVERLAP");
    }

    #[test]
    fn a_step_that_does_nothing_is_refused() {
        let retail = pack();
        assert_eq!(put(&retail, &retail, None, &step(-300, 96, A, A)).unwrap_err().code, "STEP_NOTHING");
        assert_eq!(put(&retail, &retail, None, &step(-300, 96, 0, 0)).unwrap_err().code, "STEP_FLAG");
        assert_eq!(put(&retail, &retail, None, &step(-3000, 96, A, 0)).unwrap_err().code, "DOOR_OUTSIDE");
        // Spending the flag it waits for is a step that works once.
        let once = NewStep { set: false, ..step(-300, 96, A, A) };
        assert!(put(&retail, &retail, None, &once).is_ok());
    }
}
