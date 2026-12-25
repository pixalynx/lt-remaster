//! Authoring the story on screen 21 (phase 3, research 08 §6): new pages and the links between
//! them. A link is a flag one page sets and another waits for, so this module holds
//!
//! - the project's **flag bands** (`story.json`): the blocks of flags set aside for parts of the
//!   story. A starter writes its own; otherwise a base's extra flags are one band;
//! - the **free flags** in those bands: no page sets, clears, tests or starts on them, and the
//!   project's flag list doesn't name them;
//! - the two program changes a link makes: `set` the flag in the page it comes from
//!   ([`with_set`]), and in a walk-in scene that waits for it, `clear` it as the scene ends, the way
//!   retail scenes spend their cue ([`with_cue`]).
//!
//! `story.json` sits in the `.ltproj` folder beside `catalogue.json`. The build never reads it.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{Graph, Start, Step};
use crate::catalogue::{self, Catalogue};
use crate::edit::script::{Arg, Node};
use crate::edit::EditError;
use crate::error::Result;
use crate::project::{read_json, write_json, Project};
use crate::starter::{self, Band, Flag, Starter};

/// The file in the project folder.
pub const FILE: &str = "story.json";

/// Tier-2 END, SET and CLEAR.
const OP_END: u8 = 0x00;
const OP_SET: u8 = 0x04;
const OP_CLEAR: u8 = 0x05;
/// Scratch flags (each pack reuses them) and the engine's own band.
const SCRATCH_END: u16 = 0x40;
const ENGINE: std::ops::RangeInclusive<u16> = 0xF0..=0xFF;
/// Retail's flag count: a base's flags past it are its own.
const RETAIL_FLAGS: u16 = 0x200;

/// The starter a story began from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StarterRef {
    pub id: String,
    pub version: u32,
}

/// `story.json`: what the Story screen keeps about the project's story.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryFile {
    /// The starter the story began from (`starter_apply`).
    #[serde(default)]
    pub starter: Option<StarterRef>,
    /// Blocks of flags set aside for parts of the story; new links take theirs from these.
    #[serde(default)]
    pub bands: Vec<Band>,
}

fn path(root: &Path) -> std::path::PathBuf {
    root.join(FILE)
}

/// The project's `story.json` (empty when it has none).
pub fn load(project: &Project) -> StoryFile {
    let p = path(&project.root);
    if p.exists() {
        read_json(&p).unwrap_or_default()
    } else {
        StoryFile::default()
    }
}

/// Saves `s` and notes it in the project's history.
pub fn save(project: &Project, s: &StoryFile) -> Result<()> {
    write_json(&path(&project.root), s)?;
    let mut fields = serde_json::Map::new();
    if let Some(st) = &s.starter {
        fields.insert("starter".into(), st.id.clone().into());
    }
    fields.insert("bands".into(), s.bands.len().into());
    project.append_history("story", fields)
}

/// What a starter leaves in `story.json`.
pub fn from_starter(s: &Starter) -> StoryFile {
    StoryFile { starter: Some(StarterRef { id: s.id.clone(), version: s.version }), bands: s.bands.clone() }
}

/// The built-in starter a project began from when it has no `story.json` (applied before
/// `starter_apply` wrote one): every one of its states is named, at its flag, in the catalogue.
pub fn guess_starter(c: &Catalogue) -> Option<&'static Starter> {
    starter::builtin().iter().find(|s| {
        !s.states.is_empty() && s.states.iter().all(|st| c.flags.get(&catalogue::key(st.flag.0, None)).is_some_and(|e| e.name == st.name))
    })
}

/// The bands new links allocate from: the project's own, else a base's extra flags
/// (0x200 up to its flag count), else the story flags retail has (0x100–0x1FF, then 0x040–0x0EF).
pub fn bands_for(file: &StoryFile, flag_count: u16) -> Vec<Band> {
    if !file.bands.is_empty() {
        return file.bands.clone();
    }
    let band = |name: &str, from: u16, to: u16| Band { name: name.into(), from: Flag(from), to: Flag(to) };
    if flag_count > RETAIL_FLAGS {
        vec![band("The base's own flags", RETAIL_FLAGS, flag_count - 1)]
    } else {
        vec![band("Story flags", 0x100, RETAIL_FLAGS - 1), band("Early story flags", SCRATCH_END, *ENGINE.start() - 1)]
    }
}

/// A band and the flags in it that a new link can take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeBand {
    pub name: String,
    pub from: u16,
    pub to: u16,
    /// Lowest first.
    pub free: Vec<u16>,
}

/// The flags of each band that `taken` doesn't claim.
pub fn free(bands: &[Band], taken: impl Fn(u16) -> bool) -> Vec<FreeBand> {
    bands
        .iter()
        .map(|b| FreeBand { name: b.name.clone(), from: b.from.0, to: b.to.0, free: (b.from.0..=b.to.0).filter(|&f| !taken(f)).collect() })
        .collect()
}

/// Every flag the story already uses: a page sets, clears or tests it, starts on it (a scene's
/// cue, a placement rung, a step record), or reads it through a link.
pub fn used(graph: &Graph) -> BTreeSet<u16> {
    let mut out: BTreeSet<u16> = graph.unset.iter().copied().collect();
    out.extend(graph.links.iter().map(|l| l.flag));
    for p in &graph.pages {
        out.extend(p.sets.iter().chain(&p.clears).chain(&p.tests).copied());
        match &p.start {
            Start::WalkIn { flag, .. } => {
                out.insert(*flag);
            }
            Start::Talk { ladder } => out.extend(ladder.iter().map(|(c, _)| *c).filter(|&c| c > 0 && c < 1000)),
            Start::Step { flag, rung, .. } => {
                out.insert(*flag);
                out.insert(*rung);
            }
        }
    }
    out.remove(&0);
    out
}

/// `flag` can link pages: a game-wide story flag below the base's `flag_count`, not scratch
/// (each place reuses those) and not one the engine drives.
pub fn check_flag(flag: u16, flag_count: u16) -> std::result::Result<(), EditError> {
    if flag < SCRATCH_END || ENGINE.contains(&flag) || flag >= flag_count {
        return Err(EditError::new(
            "STORY_FLAG",
            format!("0x{flag:03X} can't link pages: use a story flag, 0x040–0x{:03X} but not 0x0F0–0x0FF (scratch and engine flags).", flag_count - 1),
        ));
    }
    Ok(())
}

/* ───────────────────────── Program changes ───────────────────────── */

fn flag_op(op: u8, flag: u16) -> Node {
    Node::Op { op, args: vec![Arg::Num { value: flag as i64 }], at: None }
}

fn is_op(n: &Node, op: u8, flag: Option<u16>) -> bool {
    match n {
        Node::Op { op: o, args, .. } if *o == op => match flag {
            None => true,
            Some(f) => matches!(args.first(), Some(Arg::Num { value }) if *value == f as i64),
        },
        _ => false,
    }
}

/// The node's address, if it came from the pack.
fn at_of(n: &Node) -> Option<u32> {
    match n {
        Node::Op { at, .. } | Node::If { at, .. } => *at,
        Node::Label { .. } => None,
    }
}

/// Anywhere in the tree, any lane.
fn any(tree: &[Node], f: &impl Fn(&Node) -> bool) -> bool {
    tree.iter().any(|n| f(n) || matches!(n, Node::If { then, els, .. } if any(then, f) || any(els, f)))
}

/// What [`insert_after`] did.
#[derive(PartialEq, Eq)]
enum Put {
    Missing,
    /// The same statement already stood there.
    There,
    Done,
}

/// The same op with the same operands, wherever it sits.
fn same(a: &Node, b: &Node) -> bool {
    matches!((a, b), (Node::Op { op: x, args: p, .. }, Node::Op { op: y, args: q, .. }) if x == y && p == q)
}

/// Where a `set` goes in a page: after the graph node that starts at `at`, which ends where the
/// next node of its lane starts (`next`; none: it is the lane's last). A graph node can span
/// several statements (a speech is its SPEAKER, its lines and the closing SPEAKER), so the set
/// goes before `next`, not after the first statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct After {
    pub at: u32,
    pub next: Option<u32>,
}

/// The graph node of `flow` (a page's) that starts at `at`, with where the next one in its lane
/// starts. None when no node starts there.
pub fn after_node(flow: &[Step], at: u32) -> Option<After> {
    for (i, s) in flow.iter().enumerate() {
        if s.at == at {
            return Some(After { at, next: flow.get(i + 1).map(|n| n.at) });
        }
        if let super::Node::Branch { then, els, .. } = &s.node {
            if let Some(a) = after_node(then, at).or_else(|| after_node(els, at)) {
                return Some(a);
            }
        }
    }
    None
}

/// Puts `node` after the graph node `after` in its lane: before the lane's next node, or at the
/// lane's end (before its END). After an END means before it: nothing runs after one.
fn insert_after(tree: &mut Vec<Node>, after: After, node: &Node) -> Put {
    if let Some(i) = tree.iter().position(|n| at_of(n) == Some(after.at)) {
        let at = if is_op(&tree[i], OP_END, None) {
            i
        } else {
            match after.next {
                // The next node is normally in this lane; if not, right after this one.
                Some(b) => tree[i + 1..].iter().position(|n| at_of(n) == Some(b)).map_or(i + 1, |j| i + 1 + j),
                None => tree.iter().rposition(|n| is_op(n, OP_END, None)).filter(|&e| e > i).unwrap_or(tree.len()),
            }
        };
        if tree.get(at).is_some_and(|n| same(n, node)) || (at > 0 && same(&tree[at - 1], node)) {
            return Put::There;
        }
        tree.insert(at, node.clone());
        return Put::Done;
    }
    for n in tree.iter_mut() {
        if let Node::If { then, els, .. } = n {
            for lane in [then, els] {
                match insert_after(lane, after, node) {
                    Put::Missing => {}
                    done => return done,
                }
            }
        }
    }
    Put::Missing
}

/// Before the program's last top-level END (the end of the page), or last.
fn insert_at_end(tree: &mut Vec<Node>, node: Node) {
    let i = tree.iter().rposition(|n| is_op(n, OP_END, None)).unwrap_or(tree.len());
    tree.insert(i, node);
}

/// `tree` with `set flag`: after the graph node `after` ([`after_node`]), or at the end of the
/// page. False (and the tree unchanged) when the page already sets it there: at the end,
/// anywhere in the main lane; after a node, right after it.
pub fn with_set(tree: &[Node], flag: u16, after: Option<After>) -> std::result::Result<(Vec<Node>, bool), EditError> {
    let mut out = tree.to_vec();
    let set = flag_op(OP_SET, flag);
    match after {
        None => {
            if out.iter().any(|n| is_op(n, OP_SET, Some(flag))) {
                return Ok((out, false));
            }
            insert_at_end(&mut out, set);
        }
        Some(a) => match insert_after(&mut out, a, &set) {
            Put::Missing => return Err(EditError::new("STORY_NO_NODE", format!("The page has no node at D+0x{:04X}: it may have moved. Read the page again.", a.at))),
            Put::There => return Ok((out, false)),
            Put::Done => {}
        },
    }
    Ok((out, true))
}

/// The main lane clears `flag`.
pub fn clears(tree: &[Node], flag: u16) -> bool {
    tree.iter().any(|n| is_op(n, OP_CLEAR, Some(flag)))
}

/// The program sets `flag` in any lane.
pub fn sets(tree: &[Node], flag: u16) -> bool {
    any(tree, &|n| is_op(n, OP_SET, Some(flag)))
}

/// A walk-in scene that waited for `old` (0: none) made to wait for `new`: it clears `new` as it
/// ends, so it plays once each time `new` is set. Its main lane's `clear old` becomes
/// `clear new`, or `clear new` goes before its last END. False (unchanged) when it already
/// clears `new`.
pub fn with_cue(tree: &[Node], old: u16, new: u16) -> (Vec<Node>, bool) {
    if new == 0 || clears(tree, new) {
        return (tree.to_vec(), false);
    }
    let mut out = tree.to_vec();
    match out.iter().position(|n| old != 0 && is_op(n, OP_CLEAR, Some(old))) {
        Some(i) => out[i] = flag_op(OP_CLEAR, new),
        None => insert_at_end(&mut out, flag_op(OP_CLEAR, new)),
    }
    (out, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(op: u8, flag: u16, at: u32) -> Node {
        Node::Op { op, args: vec![Arg::Num { value: flag as i64 }], at: Some(at) }
    }
    fn end(at: u32) -> Node {
        Node::Op { op: OP_END, args: vec![], at: Some(at) }
    }
    fn say(at: u32) -> Node {
        Node::Op { op: 0x01, args: vec![Arg::Text { markup: "Hi".into() }], at: Some(at) }
    }

    /// The last node of its lane.
    fn last(at: u32) -> Option<After> {
        Some(After { at, next: None })
    }

    /// wait; say; clear 0x200; set 0x201; END
    fn prologue() -> Vec<Node> {
        vec![op(0x27, 30, 0x10), say(0x13), op(OP_CLEAR, 0x200, 0x16), op(OP_SET, 0x201, 0x19), end(0x1C)]
    }

    #[test]
    fn set_goes_before_the_last_end() {
        let (t, added) = with_set(&prologue(), 0x210, None).unwrap();
        assert!(added);
        assert_eq!(t.len(), 6);
        assert!(is_op(&t[4], OP_SET, Some(0x210)));
        assert!(is_op(&t[5], OP_END, None));
        // Twice is once.
        let (again, added) = with_set(&t, 0x210, None).unwrap();
        assert!(!added);
        assert_eq!(again, t);
        // No END: last.
        let (t, _) = with_set(&[say(0)], 0x210, None).unwrap();
        assert!(is_op(&t[1], OP_SET, Some(0x210)));
    }

    #[test]
    fn set_after_a_node_in_a_lane() {
        let tree = vec![
            Node::If { op: 0x0B, arg: Some(Arg::Num { value: 0x201 }), then: vec![say(0x20), end(0x23)], els: vec![say(0x30)], at: Some(0x10), else_at: Some(0x2C) },
            end(0x40),
        ];
        let (t, added) = with_set(&tree, 0x220, last(0x30)).unwrap();
        assert!(added);
        let Node::If { els, then, .. } = &t[0] else { panic!() };
        assert!(is_op(&els[1], OP_SET, Some(0x220)));
        // After an END means before it.
        let (t, _) = with_set(&tree, 0x220, last(0x23)).unwrap();
        let Node::If { then: t2, .. } = &t[0] else { panic!() };
        assert!(is_op(&t2[1], OP_SET, Some(0x220)) && is_op(&t2[2], OP_END, None));
        assert_eq!(then.len(), 2);
        // After the IF: below the whole block.
        let (t, _) = with_set(&tree, 0x220, Some(After { at: 0x10, next: Some(0x40) })).unwrap();
        assert!(is_op(&t[1], OP_SET, Some(0x220)));
        assert_eq!(with_set(&tree, 0x220, last(0x99)).unwrap_err().code, "STORY_NO_NODE");
        let (once, _) = with_set(&tree, 0x220, last(0x30)).unwrap();
        assert!(sets(&once, 0x220));
        // Linking from the same node twice adds one statement.
        let (twice, added) = with_set(&once, 0x220, last(0x30)).unwrap();
        assert!(!added);
        assert_eq!(twice, once);
    }

    #[test]
    fn set_after_a_whole_speech() {
        use crate::story::Node as Card;
        let step = |at: u32, node: Card| Step { at, node };
        // SPEAKER; SAY; SPEAKER_END (one card) · wait (a staging card) · END
        let tree = vec![
            Node::Op { op: 0x1F, args: vec![Arg::Text { markup: "Ibkee".into() }], at: Some(0x10) },
            say(0x13),
            Node::Op { op: 0x20, args: vec![], at: Some(0x16) },
            op(0x27, 30, 0x18),
            end(0x1A),
        ];
        let flow = vec![
            step(0x10, Card::Say { speaker: Some("Ibkee".into()), lines: vec!["Hi".into()], texts: vec![] }),
            step(0x18, Card::Stage { ops: vec![], sfx: vec![], bgm: vec![] }),
            step(0x1A, Card::End),
        ];
        let after = after_node(&flow, 0x10).unwrap();
        assert_eq!(after, After { at: 0x10, next: Some(0x18) });
        let (t, _) = with_set(&tree, 0x220, Some(after)).unwrap();
        // After the closing SPEAKER, not inside the speech.
        assert!(is_op(&t[3], OP_SET, Some(0x220)) && is_op(&t[2], 0x20, None));
        // A node inside a lane, and one that isn't there.
        let branch = vec![step(0x30, Card::Branch { kind: "flag", value: 0x201, question: None, yes: None, no: None, then: vec![step(0x40, Card::End)], els: vec![] })];
        assert_eq!(after_node(&branch, 0x40), Some(After { at: 0x40, next: None }));
        assert_eq!(after_node(&branch, 0x44), None);
    }

    #[test]
    fn a_new_cue_replaces_the_old_ones_clear() {
        let (t, changed) = with_cue(&prologue(), 0x200, 0x210);
        assert!(changed);
        assert!(clears(&t, 0x210) && !clears(&t, 0x200));
        assert_eq!(t.len(), 5);
        // Already cleared: nothing to do.
        assert!(!with_cue(&t, 0x200, 0x210).1);
        // No cue before: the clear goes before the END.
        let (t, _) = with_cue(&[say(0), end(3)], 0, 0x210);
        assert!(is_op(&t[1], OP_CLEAR, Some(0x210)) && is_op(&t[2], OP_END, None));
    }

    #[test]
    fn bands_and_free_flags() {
        let s = starter::find("darkbeats-crusade").unwrap();
        let file = from_starter(s);
        assert_eq!(file.starter.as_ref().unwrap().id, "darkbeats-crusade");
        let bands = bands_for(&file, 0x2A0);
        assert_eq!(bands.len(), 6);
        assert_eq!(bands[1].name, "Prologue");
        // The states and the base's own flags are taken.
        let taken: BTreeSet<u16> = [0x200, 0x201, 0x210].into();
        let f = free(&bands, |x| taken.contains(&x));
        assert_eq!(f[0].free.first(), Some(&0x202));
        assert_eq!(f[1].free.first(), Some(&0x211));
        assert_eq!(f[2].free.len(), 32);

        // No story file: a base's extra flags, or retail's story bands.
        assert_eq!(bands_for(&StoryFile::default(), 0x2A0), vec![Band { name: "The base's own flags".into(), from: Flag(0x200), to: Flag(0x29F) }]);
        let retail = bands_for(&StoryFile::default(), 0x200);
        assert!(retail.iter().all(|b| b.to.0 < 0x200 && !(b.from.0..=b.to.0).contains(&0xF0)));

        // story.json round-trips, flags written 0x…
        let json = serde_json::to_string(&file).unwrap();
        assert!(json.contains("\"0x210\""));
        assert_eq!(serde_json::from_str::<StoryFile>(&json).unwrap(), file);
    }

    #[test]
    fn a_starter_is_known_by_its_names() {
        let s = starter::find("darkbeats-crusade").unwrap();
        let mut c = Catalogue::default();
        assert!(guess_starter(&c).is_none());
        for st in &s.states {
            c.flags.insert(catalogue::key(st.flag.0, None), catalogue::Entry { name: st.name.clone(), summary: String::new(), detail: String::new() });
        }
        assert_eq!(guess_starter(&c).map(|s| s.id.as_str()), Some("darkbeats-crusade"));
        c.flags.get_mut("0x201").unwrap().name = "renamed".into();
        assert!(guess_starter(&c).is_none());
    }

    #[test]
    fn link_flags() {
        assert!(check_flag(0x210, 0x2A0).is_ok());
        assert!(check_flag(0x080, 0x200).is_ok());
        for bad in [0x000, 0x03F, 0x0F0, 0x0FF, 0x2A0] {
            assert!(check_flag(bad, 0x2A0).is_err(), "0x{bad:03X}");
        }
        assert!(check_flag(0x200, 0x200).is_err(), "retail has no 0x200");
    }
}
