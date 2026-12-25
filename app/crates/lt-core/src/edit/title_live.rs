//! A live scene behind the title menu (screen 24): a place in the game, and a cutscene there, in
//! place of the title picture.
//!
//! The title is OVR01, which the field overwrites, so the two can't run together. New game code
//! runs the menu on the field instead (the decomp's `mods/title_live/`, explained in its `live.h`):
//! when `Fmv_PlayerTask` reaches the menu it starts the field on a chunk of its own, and a small
//! part that stays in memory beside the field takes the pad and draws the menu. A pick goes back
//! through the title program, so New Game, Continue and Settings are the game's own code.
//!
//! `data/title_live.json` is that code, built by the decomp's `mods/title_live/title_live.py`. [`set`] appends
//! it to `ovr/1`, points the head of `Fmv_PlayerTask` at it, moves the addresses it names to where
//! this EXE has them ([`crate::layout`]), and fills in the settings ([`LiveScene`]). Nothing else in
//! `ovr/1` changes, so the picture, the words and the movies ([`super::title`]) stay as they are.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::{EditError, Result};
use crate::layout::Layout;
use crate::movie::OVR01_VADDR;

/// Letters the title line and each menu word can have.
pub const TITLE_LETTERS: usize = 33;
pub const WORD_LETTERS: usize = 17;
/// Flags a scene can have set besides its own.
pub const ALSO: usize = 12;

/// What the menu shows behind it, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveScene {
    pub chunk: u16,
    /// The spot the camera looks at, chunk-local, and the floor's height there. A walk-in scene
    /// starts when it is on the scene's own spot.
    pub x: i16,
    pub h: i16,
    pub z: i16,
    /// Which way the camera looks at first, and how far it turns each frame (0x1000 = a full turn).
    pub yaw: i16,
    pub spin: i16,
    /// The story flag the scene waits on; 0 = none.
    pub flag: u16,
    /// Flags the scene needs besides ([`ALSO`] at most).
    pub also: Vec<u16>,
    /// Frames after the scene is over before it plays again; 0 = it plays once.
    pub again: u16,
    /// Frames a page of dialogue stays before it moves on; 0 = it stays.
    pub pace: u16,
    /// The menu turns the camera; off, the scene has it.
    pub camera: bool,
    /// The Knight shows. A scene needs him shown: hidden, nothing moves him.
    pub knight: bool,
    /// Where the title line and the menu start, in lines of the screen.
    pub title_y: i16,
    pub menu_y: i16,
    /// A line above the menu; empty for none.
    pub title: String,
    pub words: [String; 3],
}

impl Default for LiveScene {
    fn default() -> Self {
        Self {
            chunk: 78,
            x: 0,
            h: 0,
            z: 0,
            yaw: 0,
            spin: 4,
            flag: 0,
            also: Vec::new(),
            again: 0,
            pace: 150,
            camera: true,
            knight: false,
            title_y: 40,
            menu_y: 164,
            title: String::new(),
            words: ["New Game", "Continue", "Settings"].map(String::from),
        }
    }
}

/// What [`read`] finds on a title program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Live {
    pub scene: LiveScene,
    /// Its code isn't what [`set`] writes for this EXE: it came from another version of Living Tool,
    /// or the project moved to another base. Setting it again brings it up to date.
    pub outdated: bool,
}

/// `data/title_live.json` (`mods/title_live/title_live.py` in the decomp).
#[derive(Deserialize)]
struct Patch {
    /// Where it goes: the end of the game's own OVR01.
    at: u32,
    head: Head,
    retail: Head,
    config: usize,
    run: u32,
    /// `(offset in the code, hi | lo | j, retail address)`.
    relocs: Vec<(usize, String, u32)>,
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
    P.get_or_init(|| serde_json::from_str(include_str!("../../data/title_live.json")).expect("data/title_live.json"))
}

const MAGIC: &[u8] = b"LIVE";
/// The settings' layout (`struct Config`), which newer code only adds to.
const VERSION: u32 = 1;
const NUMBERS: usize = 13;
const TITLE_AT: usize = NUMBERS * 2;
const WORDS_AT: usize = TITLE_AT + TITLE_LETTERS + 1;
const ALSO_AT: usize = WORDS_AT + 3 * (WORD_LETTERS + 1);
const CONFIG_SIZE: usize = ALSO_AT + ALSO * 2;
/// The last byte of main's own data on the USA disc: a base that moves it must still end before the
/// code that stays in memory.
const MAIN_END: u32 = 0x801D_E0D3;

fn bad(code: &'static str, m: impl Into<String>) -> EditError {
    EditError::new(code, m)
}

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |w| u32::from_le_bytes(w.try_into().expect("4 bytes")))
}

fn put(b: &mut [u8], at: usize, w: u32) {
    b[at..at + 4].copy_from_slice(&w.to_le_bytes());
}

/// The game's own OVR01 ends here.
fn end() -> usize {
    (patch().at - OVR01_VADDR) as usize
}

fn head(ovr01: &[u8]) -> [u32; 2] {
    let at = (patch().head.va - OVR01_VADDR) as usize;
    [word(ovr01, at), word(ovr01, at + 4)]
}

/// The code for an EXE with this layout, settings as built.
fn code(layout: Option<&Layout>) -> Vec<u8> {
    let p = patch();
    let mut out: Vec<u8> = p.code.as_bytes().chunks(2).map(|h| u8::from_str_radix(std::str::from_utf8(h).expect("hex"), 16).expect("hex")).collect();
    for (k, w) in p.retail.words.iter().enumerate() {
        put(&mut out, p.retail.at + k * 4, *w);
    }
    for (at, kind, va) in &p.relocs {
        let (w, to) = (word(&out, *at), layout.map_or(*va, |l| l.map(*va)));
        let w = match kind.as_str() {
            "hi" => w & 0xFFFF_0000 | (to.wrapping_add(0x8000) >> 16),
            "lo" => w & 0xFFFF_0000 | (to & 0xFFFF),
            _ => w & 0xFC00_0000 | (to >> 2 & 0x03FF_FFFF),
        };
        put(&mut out, *at, w);
    }
    out
}

fn text(b: &[u8]) -> String {
    b.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect()
}

fn scene_of(c: &[u8]) -> LiveScene {
    let u = |k: usize| u16::from_le_bytes([c[k * 2], c[k * 2 + 1]]);
    let i = |k: usize| u(k) as i16;
    let words = |k: usize| text(&c[WORDS_AT + k * (WORD_LETTERS + 1)..][..WORD_LETTERS]);
    LiveScene {
        chunk: u(0),
        x: i(1),
        h: i(2),
        z: i(3),
        yaw: i(4),
        spin: i(5),
        flag: u(6),
        again: u(7),
        pace: u(8),
        camera: u(9) != 0,
        knight: u(10) != 0,
        title_y: i(11),
        menu_y: i(12),
        title: text(&c[TITLE_AT..][..TITLE_LETTERS]),
        words: std::array::from_fn(words),
        also: (0..ALSO).map(|k| u(ALSO_AT / 2 + k)).filter(|&f| f != 0).collect(),
    }
}

fn settings(s: &LiveScene) -> Result<Vec<u8>> {
    let mut c = Vec::with_capacity(CONFIG_SIZE);
    // A scene that waits on no flag can't be told to play again.
    let again = if s.flag == 0 { 0 } else { s.again };
    let numbers = [s.chunk, s.x as u16, s.h as u16, s.z as u16, s.yaw as u16, s.spin as u16, s.flag, again, s.pace, s.camera as u16, s.knight as u16, s.title_y as u16, s.menu_y as u16];
    numbers.iter().for_each(|n| c.extend_from_slice(&n.to_le_bytes()));
    let mut line = |t: &str, letters: usize| {
        if !t.bytes().all(|b| (0x20..0x7F).contains(&b)) {
            return Err(bad("TITLE_LIVE_LETTERS", format!("“{t}” has a letter the game's font doesn't. Use A to Z, numbers and plain punctuation.")));
        }
        if t.len() > letters {
            return Err(bad("TITLE_LIVE_LONG", format!("“{t}” is {} letters; {letters} fit.", t.len())));
        }
        c.extend_from_slice(t.as_bytes());
        c.resize(c.len() + letters + 1 - t.len(), 0);
        Ok(())
    };
    line(&s.title, TITLE_LETTERS)?;
    for w in &s.words {
        line(w, WORD_LETTERS)?;
    }
    if s.also.len() > ALSO {
        return Err(bad("TITLE_LIVE_FLAGS", format!("This cutscene needs {} other story flags set, and the title can set {ALSO}. Pick another one.", s.also.len())));
    }
    for k in 0..ALSO {
        c.extend_from_slice(&s.also.get(k).copied().unwrap_or(0).to_le_bytes());
    }
    Ok(c)
}

/// The live scene `ovr01` shows behind the menu; `None` when it shows the title picture. `layout` is
/// the EXE's ([`crate::layout::for_exe`]).
pub fn read(ovr01: &[u8], layout: Option<&Layout>) -> Option<Live> {
    let p = patch();
    // Any version of the code is a jump into what follows the game's own.
    let [jump, _] = head(ovr01);
    let to = 0x8000_0000 | (jump & 0x03FF_FFFF) << 2;
    if jump >> 26 != 2 || to < p.at || ovr01.len() <= end() {
        return None;
    }
    let mine = &ovr01[end()..];
    let at = (word(mine, 8) as usize).checked_sub(end());
    let config = (mine.starts_with(MAGIC) && word(mine, 4) >= VERSION).then_some(at).flatten().and_then(|at| mine.get(at..at + CONFIG_SIZE));
    let Some(config) = config else { return Some(Live { scene: LiveScene::default(), outdated: true }) };
    let mut now = code(layout);
    now[p.config..p.config + CONFIG_SIZE].copy_from_slice(config);
    let outdated = head(ovr01) != p.head.words || !mine.starts_with(&now);
    Some(Live { scene: scene_of(config), outdated })
}

/// `ovr01` with `scene` behind its menu, or with the title picture again (`None`).
pub fn set(ovr01: &[u8], layout: Option<&Layout>, scene: Option<&LiveScene>) -> Result<Vec<u8>> {
    let p = patch();
    let on = read(ovr01, layout).is_some();
    if ovr01.len() < end() || !on && (head(ovr01) != p.retail.words || ovr01.len() != end()) {
        return Err(bad("TITLE_CODE", "This disc's title code (ovr/1) isn't laid out like the USA release's, so a live scene can't go behind its menu."));
    }
    let mut out = ovr01[..end()].to_vec();
    let at = (p.head.va - OVR01_VADDR) as usize;
    let Some(s) = scene else {
        p.retail.words.iter().enumerate().for_each(|(k, w)| put(&mut out, at + k * 4, *w));
        return Ok(out);
    };
    if layout.is_some_and(|l| l.map(MAIN_END) >= p.run) {
        return Err(bad("TITLE_LIVE_BASE", "This project's base uses the memory the live scene's menu runs in, so it can only show a picture."));
    }
    let mut live = code(layout);
    live[p.config..p.config + CONFIG_SIZE].copy_from_slice(&settings(s)?);
    p.head.words.iter().enumerate().for_each(|(k, w)| put(&mut out, at + k * 4, *w));
    out.extend_from_slice(&live);
    Ok(out)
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

    fn scene() -> LiveScene {
        LiveScene {
            chunk: 1330,
            x: -512,
            h: -33,
            z: 1024,
            yaw: 0x600,
            spin: -8,
            flag: 0x21F,
            also: vec![7, 0x110],
            again: 240,
            pace: 90,
            camera: false,
            knight: true,
            title: "DARKBEAT'S CRUSADE".into(),
            words: ["Start".into(), "Load".into(), "Options & more!".into()],
            ..Default::default()
        }
    }

    #[test]
    fn a_scene_goes_on_and_comes_off() {
        let plain = ovr01();
        assert_eq!(read(&plain, None), None);
        assert_eq!(set(&plain, None, None).unwrap(), plain);
        let on = set(&plain, None, Some(&scene())).unwrap();
        assert_eq!(read(&on, None), Some(Live { scene: scene(), outdated: false }));
        // Only the two words of the head change in the game's own part.
        let at = (patch().head.va - OVR01_VADDR) as usize;
        assert!((0..end()).filter(|i| !(at..at + 8).contains(i)).all(|i| on[i] == plain[i]));
        // Another scene goes in its place, and the picture comes back exactly.
        let other = set(&on, None, Some(&LiveScene::default())).unwrap();
        assert_eq!(other, set(&plain, None, Some(&LiveScene::default())).unwrap());
        assert_eq!(set(&other, None, None).unwrap(), plain);
        // Even with every letter used.
        let full = LiveScene { title: "T".repeat(TITLE_LETTERS), words: std::array::from_fn(|_| "W".repeat(WORD_LETTERS)), ..scene() };
        assert_eq!(read(&set(&plain, None, Some(&full)).unwrap(), None).unwrap().scene, full);
        // Nothing to wait on, nothing to play again.
        let place = LiveScene { flag: 0, ..scene() };
        assert_eq!(read(&set(&plain, None, Some(&place)).unwrap(), None).unwrap().scene.again, 0);
    }

    #[test]
    fn it_follows_a_base_that_moves_main() {
        let layout = Layout { ranges: vec![(0x8017_3000, 0x801C_0000, 0x1234), (0x801C_0000, 0x801D_F000, 0x800)], ..Default::default() };
        let on = set(&ovr01(), Some(&layout), Some(&scene())).unwrap();
        assert!(!read(&on, Some(&layout)).unwrap().outdated);
        // The same project on the plain disc: the scene still reads, and setting it again puts it right.
        let there = read(&on, None).unwrap();
        assert_eq!((there.outdated, &there.scene), (true, &scene()));
        assert_eq!(set(&on, None, Some(&there.scene)).unwrap(), set(&ovr01(), None, Some(&scene())).unwrap());
        // Every address the code names is main's, and lands where the layout says.
        let (a, b) = (code(None), code(Some(&layout)));
        for (at, kind, va) in &patch().relocs {
            let (w, m) = (word(&b, *at), layout.map(*va));
            match kind.as_str() {
                "j" => assert_eq!(w & 0x03FF_FFFF, m >> 2 & 0x03FF_FFFF),
                "lo" => assert_eq!(w & 0xFFFF, m & 0xFFFF),
                _ => assert_eq!(w & 0xFFFF, m.wrapping_add(0x8000) >> 16),
            }
        }
        assert!(a.len() == b.len() && a != b);
        // A base whose data reaches the menu's memory.
        let big = Layout { ranges: vec![(0x801C_0000, 0x801D_F000, 0x900)], ..Default::default() };
        assert_eq!(set(&ovr01(), Some(&big), Some(&scene())).unwrap_err().code, "TITLE_LIVE_BASE");
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let try_ = |s: LiveScene| set(&ovr01(), None, Some(&s)).unwrap_err().code;
        assert_eq!(try_(LiveScene { title: "T".repeat(TITLE_LETTERS + 1), ..scene() }), "TITLE_LIVE_LONG");
        assert_eq!(try_(LiveScene { words: ["Néw".into(), "a".into(), "b".into()], ..scene() }), "TITLE_LIVE_LETTERS");
        assert_eq!(try_(LiveScene { also: vec![1; ALSO + 1], ..scene() }), "TITLE_LIVE_FLAGS");
        let mut other = ovr01();
        other[(patch().head.va - OVR01_VADDR) as usize] ^= 1;
        assert_eq!(set(&other, None, Some(&scene())).unwrap_err().code, "TITLE_CODE");
        assert_eq!(set(&[], None, None).unwrap_err().code, "TITLE_CODE");
        // Code from before it named its settings: known as a live scene, to be set again.
        let mut old = set(&ovr01(), None, Some(&scene())).unwrap();
        old[end()] = 0;
        assert!(read(&old, None).unwrap().outdated);
        assert_eq!(set(&old, None, None).unwrap(), ovr01());
    }
}
