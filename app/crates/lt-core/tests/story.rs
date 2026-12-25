//! Story graph checks (screen 21, research 08) against the user's own retail image.
//! Opt in with `LT_TEST_DISC=/path/to/Guardian's Crusade.bin cargo test --release -p lt-core --test story`.

use std::collections::{BTreeMap, BTreeSet};

use lt_core::edit::scene::{self, NewScene};
use lt_core::edit::step::{self, NewStep};
use lt_core::npc::NpcPack;
use lt_core::story::{self, LinkKind, Node, PackIn, PageKind, Step};
use lt_core::tier2;
use lt_core::trigger::{fired, TriggerRecord};
use lt_core::worldmap::WorldDisc;
use lt_core::{DiscImage, FileTable, PsxExe};

/// `FileTable_NpcBin` entry 17 aliases entry 0.
const PACK_ALIAS: u16 = 17;

fn packs() -> Option<Vec<(u16, Vec<u8>)>> {
    let path = std::env::var_os("LT_TEST_DISC")?;
    let image = DiscImage::open(path).expect("LT_TEST_DISC must be a raw .bin");
    let exe = PsxExe::from_disc(&image).unwrap();
    let table = FileTable::parse(&exe, image.sectors()).unwrap();
    let wd = WorldDisc { image: &image, table: &table, exe: &exe };
    Some((0..50).filter(|&p| p != PACK_ALIAS).filter_map(|p| Some((p, wd.file(&format!("npc/{p}")).ok()?))).collect())
}

fn ats(flow: &[Step], out: &mut Vec<u32>) {
    for s in flow {
        match &s.node {
            Node::Label { .. } => {}
            Node::Branch { then, els, .. } => {
                out.push(s.at);
                ats(then, out);
                ats(els, out);
            }
            _ => out.push(s.at),
        }
    }
}

fn jumps(flow: &[Step], out: &mut Vec<String>) {
    for s in flow {
        match &s.node {
            Node::Jump { label, .. } => out.push(label.clone()),
            Node::Branch { then, els, .. } => {
                jumps(then, out);
                jumps(els, out);
            }
            _ => {}
        }
    }
}

/// The retail graph has the pages, links and loose ends research 08 measured;
/// every node sits on an instruction of its own program; no jump leaves its page.
#[test]
fn the_retail_story_graph() {
    let Some(bytes) = packs() else { return };
    let parsed: Vec<NpcPack> = bytes.iter().map(|(_, b)| NpcPack::parse(b).unwrap()).collect();
    let ins: Vec<PackIn> = bytes.iter().zip(&parsed).map(|((index, b), p)| PackIn { index: *index, bytes: b, retail_actors: p.actors.len(), retail: Some(b) }).collect();
    let g = story::build(&ins);

    let mut kinds: BTreeMap<PageKind, usize> = BTreeMap::new();
    for p in &g.pages {
        *kinds.entry(p.kind).or_default() += 1;
    }
    assert_eq!(g.pages.len(), 3535);
    assert_eq!(
        kinds,
        BTreeMap::from([(PageKind::Scene, 115), (PageKind::Talk, 411), (PageKind::Examine, 159), (PageKind::Silent, 288), (PageKind::Spot, 2421), (PageKind::Step, 141)])
    );
    assert!(g.pages.iter().all(|p| !p.added), "retail adds nothing");
    assert!(g.pages.iter().all(|p| !p.removed), "retail removes nothing");
    let programs = g.pages.iter().filter(|p| p.slot.is_some());
    assert!(programs.clone().all(|p| p.script > 0), "a program's page knows where it starts");
    for p in programs {
        let pack = &parsed[bytes.iter().position(|(i, _)| *i == p.pack).unwrap()];
        assert_eq!(p.script, pack.actors[p.slot.unwrap() as usize].script, "page {} starts where its record says", p.id);
    }
    let ids: BTreeSet<&str> = g.pages.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids.len(), g.pages.len(), "page ids are unique");

    let mut lk: BTreeMap<LinkKind, usize> = BTreeMap::new();
    for l in &g.links {
        *lk.entry(l.kind).or_default() += 1;
    }
    assert_eq!(g.links.len(), 2921);
    assert_eq!(
        lk,
        BTreeMap::from([(LinkKind::Unlocks, 547), (LinkKind::Removes, 339), (LinkKind::Changes, 1704), (LinkKind::Cues, 163), (LinkKind::Clears, 168)])
    );
    // Story flags read with no page setting them: five never set, three set in C (§3.4).
    let story_band: Vec<u16> = g.unset.iter().copied().filter(|f| *f >= 0x40).collect();
    assert_eq!(story_band, vec![0x054, 0x056, 0x05F, 0x061, 0x093, 0x0BA, 0x0BF, 0x0C2]);

    let (nodes, stages, branches) = g.pages.iter().fold((0, 0, 0), |a, p| (a.0 + p.nodes, a.1 + p.stages, a.2 + p.branches));
    assert_eq!((nodes, stages, branches), (13350, 1649, 1902));
    assert_eq!(g.pages.iter().map(|p| p.stmts).sum::<u32>(), 19247);
    assert_eq!(g.pages.iter().map(|p| p.layer).max(), Some(10));
    // Doors that leave their place (Orgo has none: its village is a world-map chunk, left on foot).
    assert_eq!(g.exits.len(), 53);
    assert!(g.exits.iter().all(|e| e.to_place.as_deref() != Some(e.place.as_str())));
    assert!(!g.exits.iter().any(|e| e.place == "Orgo"));

    let mut with_jumps = 0;
    for (p, (_, b)) in g.pages.iter().filter(|p| p.slot.is_some()).map(|p| (p, &bytes[ins.iter().position(|i| i.index == p.pack).unwrap()])) {
        let pack = NpcPack::parse(b).unwrap();
        let d = pack.d_block(b);
        let code = tier2::disassemble(d, pack.actors[p.slot.unwrap() as usize].script).unwrap();
        let starts: BTreeSet<u32> = code.iter().map(|i| i.at).collect();
        let mut at = Vec::new();
        ats(&p.flow, &mut at);
        assert!(at.iter().all(|a| starts.contains(a)), "{}: every node sits on an instruction", p.id);
        let mut j = Vec::new();
        jumps(&p.flow, &mut j);
        assert!(j.iter().all(|l| l.starts_with('L')), "{}: jumps stay in the page", p.id);
        with_jumps += usize::from(!j.is_empty());
    }
    assert_eq!(with_jumps, 23);
}

/// A step record added to any pack is one page of its own, whatever the ladder it joins, and the
/// game's own steps keep their pages. A scene on the same chunk that waits for its flag hangs off it.
#[test]
fn an_added_step_is_one_page_and_leads_on() {
    let Some(bytes) = packs() else { return };
    const A: u16 = 0x1E3;
    const B: u16 = 0x1E4;
    let mut tried = 0;
    for (index, retail) in &bytes {
        let r = NpcPack::parse(retail).unwrap();
        let graph = |b: &[u8]| story::build(&[PackIn { index: *index, bytes: b, retail_actors: r.actors.len(), retail: Some(retail) }]);
        let steps = |g: &story::Graph| g.pages.iter().filter(|p| p.kind == PageKind::Step && !p.added).map(|p| p.id.clone()).collect::<Vec<_>>();
        let before = graph(retail);
        // The chunk with the longest ladder, and a corner of it no record reaches.
        let groups = r.triggers(retail);
        let Some(g) = groups.iter().filter(|g| g.pass == 1 && g.chunk > 0).max_by_key(|g| g.rungs.len()) else { continue };
        let chunk = g.chunk as u16;
        let free = |x: i16, z: i16| groups.iter().filter(|g| g.chunk as u16 == chunk).flat_map(|g| &g.rungs).flat_map(|r| &r.records).all(|q| (q.spot().0 as i32 - x as i32).abs() > 0x80 || (q.spot().1 as i32 - z as i32).abs() > 0x80);
        let spots: Vec<(i16, i16)> = (-7..8).flat_map(|i| (-7..8).map(move |j| (i * 256, j * 256))).filter(|&(x, z)| free(x, z)).take(2).collect();
        let [(x, z), (sx, sz)] = spots[..] else { panic!("npc/{index}: chunk {chunk} is full") };

        let new = NewStep { chunk, x, z, flag: B, set: true, cue: A };
        let one = match step::put(retail, retail, None, &new) {
            Ok(p) => p,
            // Packs whose tables can't grow refuse doors as well (tests/doors.rs).
            Err(e) => {
                assert_ne!(e.code, "STEP_OVERLAP", "npc/{index}: {}", e.message);
                continue;
            }
        };
        let always = step::put(retail, &one.bytes, None, &NewStep { x, z: z + 0x80, cue: 0, set: false, ..new }).unwrap();
        let scene = NewScene { chunk, x: sx, h: 0, z: sz, cue: B };
        let (full, slot) = match scene::create(retail, &always.bytes, &scene, &[], &[]) {
            Ok(v) => v,
            Err(_) => continue,
        };
        tried += 1;

        let after = graph(&full);
        assert_eq!(steps(&after), steps(&before), "npc/{index}: the game's own steps");
        let added: Vec<_> = after.pages.iter().filter(|p| p.kind == PageKind::Step && p.added).map(|p| p.id.clone()).collect();
        assert_eq!(added.len(), 2, "npc/{index}: {added:?}");
        let at = |id: String| after.pages.iter().position(|p| p.id == id).unwrap_or_else(|| panic!("no page {id}")) as u32;
        let (from, to) = (at(format!("{index}.{}", one.key)), at(format!("{index}.{slot}")));
        assert!(after.links.iter().any(|l| (l.from, l.to, l.kind, l.flag) == (from, to, LinkKind::Unlocks, B)), "npc/{index}: the step leads to the scene");
        // In the game, with the step's own flag still set, the scene it leads to starts.
        let now = NpcPack::parse(&full).unwrap().triggers(&full);
        let runs = |x, z, on: &[u16]| fired(&now, chunk as u32, x, z, &|f| on.contains(&f)).into_iter().cloned().collect::<Vec<_>>();
        assert!(matches!(runs(x, z, &[A])[..], [.., TriggerRecord::Set { flag: B, .. }]), "npc/{index}");
        assert!(matches!(runs(sx, sz, &[A, B])[..], [.., TriggerRecord::Talk { .. }]), "npc/{index}");
        assert!(matches!(runs(x, z + 0x80, &[A, B])[..], [.., TriggerRecord::Clear { flag: B, .. }]), "npc/{index}");
    }
    assert!(tried > 30, "only {tried} packs took a step and a scene");
}
