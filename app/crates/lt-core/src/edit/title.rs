//! The title screen (screen 24): its picture, the menu's words and which movies play around it.
//!
//! - **The picture** is `sys/3`, a TIM at VRAM (640, 0): rows 0–447 are 512 × 448 texels at 8 bpp
//!   through CLUT row 0, which the game stretches to 640 × 448. Its header says 0x0A ("16bpp +
//!   CLUT"), so [`crate::tim`] names this one TIM apart.
//! - **The words** (New Game, Continue, Settings) are pictures in the same file: rows 448–479 are
//!   four 128 × 32 labels at 4 bpp through CLUT row 1. The menu shows slots 0–2; slot 3 is unused.
//! - **The colours are kept twice.** `Fmv_FadeClutBrightness` (OVR01) fades the title by uploading
//!   the palette at 0x80013560 over the TIM's, so a new picture writes `ovr/1` as well.
//! - **The movies** are steps of `Fmv_PlayerTask` (OVR01 0x800106F0), a switch over a jump table at
//!   0x80010000: a logo, a second logo, the intro, the title, and after a minute of nobody pressing
//!   anything the intro or the demo reel by turns. New Game plays one more. [`set_movies`] turns each
//!   on or off by sending a state to another state's code, or by changing a small constant. No code
//!   moves and nothing grows.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::teximport::{dist, oklab, opaque, rgb_of, to_555};
use super::{EditError, Result};
use crate::movie::OVR01_VADDR;

/// The picture, in texels (the game stretches it to 640 × 448).
pub const PICTURE: (usize, usize) = (512, 448);
/// One menu word.
pub const WORD: (usize, usize) = (128, 32);
/// The words the menu shows: New Game, Continue, Settings.
pub const WORDS: usize = 3;
const COLOURS: usize = 256;
const WORD_COLOURS: usize = 16;

/// OVR01's own copy of the palette: three rows of 256 colours, as the TIM's.
const PALETTE_VADDR: u32 = 0x8001_3560;

fn bad(code: &'static str, m: impl Into<String>) -> EditError {
    EditError::new(code, m)
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/* ───────────────────────── The file ───────────────────────── */

/// Where the TIM's palette and pixels start in the file.
struct Parts {
    clut: usize,
    pixels: usize,
}

const STRIDE: usize = PICTURE.0;

fn parts(file: &[u8]) -> Result<Parts> {
    let err = || bad("TITLE_LAYOUT", "sys/3 isn't the title screen's picture (a 256-colour TIM of 512 × 480 at (640, 0)).");
    if file.len() < 20 || u32_at(file, 0) != 0x10 || u32_at(file, 4) & 8 == 0 {
        return Err(err());
    }
    let block = 8 + u32_at(file, 8) as usize;
    let clut_ok = u16_at(file, 16) as usize == COLOURS && u16_at(file, 18) >= 2;
    if !clut_ok || file.len() < block + 12 {
        return Err(err());
    }
    let rect = [4, 6, 8, 10].map(|o| u16_at(file, block + o));
    let pixels = block + 12;
    if rect != [640, 0, 256, 480] || file.len() < pixels + STRIDE * 480 {
        return Err(err());
    }
    Ok(Parts { clut: 20, pixels })
}

/// The picture as the game colours it: 512 × 448 RGBA.
pub fn picture(file: &[u8]) -> Result<Vec<u8>> {
    let p = parts(file)?;
    let pal: Vec<[u8; 3]> = (0..COLOURS).map(|i| rgb_of(u16_at(file, p.clut + i * 2))).collect();
    let px = &file[p.pixels..p.pixels + PICTURE.0 * PICTURE.1];
    Ok(px.iter().flat_map(|&i| [pal[i as usize][0], pal[i as usize][1], pal[i as usize][2], 255]).collect())
}

fn slot_ok(slot: usize) -> Result<()> {
    if slot < WORDS {
        Ok(())
    } else {
        Err(bad("TITLE_WORD_SLOT", format!("The title menu has {WORDS} words; there's no word {}.", slot + 1)))
    }
}

/// The byte holding texel (x, y) of a word, and whether it's the high nibble.
fn word_texel(p: &Parts, slot: usize, x: usize, y: usize) -> (usize, bool) {
    (p.pixels + (PICTURE.1 + y) * STRIDE + slot * WORD.0 / 2 + x / 2, x % 2 == 1)
}

fn word_palette(file: &[u8], p: &Parts) -> [u16; WORD_COLOURS] {
    std::array::from_fn(|i| u16_at(file, p.clut + (COLOURS + i) * 2))
}

/// Menu word `slot` (0 New Game, 1 Continue, 2 Settings): 128 × 32 RGBA, clear around the letters.
pub fn word(file: &[u8], slot: usize) -> Result<Vec<u8>> {
    slot_ok(slot)?;
    let p = parts(file)?;
    let pal = word_palette(file, &p);
    let mut out = Vec::with_capacity(WORD.0 * WORD.1 * 4);
    for y in 0..WORD.1 {
        for x in 0..WORD.0 {
            let (at, high) = word_texel(&p, slot, x, y);
            let c = pal[if high { file[at] >> 4 } else { file[at] & 15 } as usize];
            let [r, g, b] = rgb_of(c);
            out.extend_from_slice(&[r, g, b, if c == 0 { 0 } else { 255 }]);
        }
    }
    Ok(out)
}

/// `file` with menu word `slot` drawn from 128 × 32 RGBA: each pixel takes the nearest of the
/// menu's 15 greys, and pixels under half opaque are clear.
pub fn set_word(file: &[u8], slot: usize, rgba: &[u8]) -> Result<Vec<u8>> {
    slot_ok(slot)?;
    if rgba.len() != WORD.0 * WORD.1 * 4 {
        return Err(bad("TITLE_WORD_SIZE", format!("A menu word is {} × {} pixels.", WORD.0, WORD.1)));
    }
    let p = parts(file)?;
    let pal = word_palette(file, &p);
    let colours: Vec<(u8, [i32; 3])> = (0..WORD_COLOURS).filter(|&i| pal[i] != 0).map(|i| (i as u8, rgb_of(pal[i]).map(i32::from))).collect();
    let clear = pal.iter().position(|&c| c == 0).ok_or_else(|| bad("TITLE_LAYOUT", "The menu words' palette has no clear colour."))? as u8;
    let mut out = file.to_vec();
    for y in 0..WORD.1 {
        for x in 0..WORD.0 {
            let px = &rgba[(y * WORD.0 + x) * 4..][..4];
            let v = if px[3] < 128 {
                clear
            } else {
                let d = |c: &[i32; 3]| (0..3).map(|k| (c[k] - px[k] as i32).pow(2)).sum::<i32>();
                colours.iter().min_by_key(|(_, c)| d(c)).map_or(clear, |c| c.0)
            };
            let (at, high) = word_texel(&p, slot, x, y);
            out[at] = if high { out[at] & 0x0F | v << 4 } else { out[at] & 0xF0 | v };
        }
    }
    Ok(out)
}

/// `file` with menu word `slot` of `base`, texel for texel.
pub fn restore_word(file: &[u8], base: &[u8], slot: usize) -> Result<Vec<u8>> {
    slot_ok(slot)?;
    let (p, q) = (parts(file)?, parts(base)?);
    let mut out = file.to_vec();
    for y in 0..WORD.1 {
        let (to, from) = (word_texel(&p, slot, 0, y).0, word_texel(&q, slot, 0, y).0);
        out[to..to + WORD.0 / 2].copy_from_slice(&base[from..from + WORD.0 / 2]);
    }
    Ok(out)
}

/// What a new picture became.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PictureReport {
    /// Colours used (256 at most).
    pub colours: u32,
    /// The picture had more colours than that, so near ones were merged and dithered.
    pub reduced: bool,
}

/// `file` and `ovr01` with a new title picture, from 512 × 448 RGBA (opaque). The menu words and
/// their palette stay as they are.
pub fn set_picture(file: &[u8], ovr01: &[u8], rgba: &[u8]) -> Result<(Vec<u8>, Vec<u8>, PictureReport)> {
    if rgba.len() != PICTURE.0 * PICTURE.1 * 4 {
        return Err(bad("TITLE_PICTURE_SIZE", format!("The title picture is {} × {} pixels.", PICTURE.0, PICTURE.1)));
    }
    let p = parts(file)?;
    known(ovr01)?;
    let (pal, idx, reduced) = quantise(rgba);
    let mut out = file.to_vec();
    let mut ovr = ovr01.to_vec();
    let copy = offset(PALETTE_VADDR);
    for i in 0..COLOURS {
        let w = pal.get(i).copied().unwrap_or(0x8000).to_le_bytes();
        out[p.clut + i * 2..][..2].copy_from_slice(&w);
        ovr[copy + i * 2..][..2].copy_from_slice(&w);
    }
    out[p.pixels..p.pixels + idx.len()].copy_from_slice(&idx);
    Ok((out, ovr, PictureReport { colours: pal.len() as u32, reduced }))
}

/// `file` and `ovr01` with the picture (not the words) of `base` and `base_ovr`.
pub fn restore_picture(file: &[u8], ovr01: &[u8], base: &[u8], base_ovr: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let (p, q) = (parts(file)?, parts(base)?);
    known(ovr01)?;
    known(base_ovr)?;
    let (mut out, mut ovr) = (file.to_vec(), ovr01.to_vec());
    let (pal, px, copy) = (COLOURS * 2, PICTURE.0 * PICTURE.1, offset(PALETTE_VADDR));
    out[p.clut..p.clut + pal].copy_from_slice(&base[q.clut..q.clut + pal]);
    out[p.pixels..p.pixels + px].copy_from_slice(&base[q.pixels..q.pixels + px]);
    ovr[copy..copy + pal].copy_from_slice(&base_ovr[copy..copy + pal]);
    Ok((out, ovr))
}

/// Up to 256 colours of the console's 15-bit ones for a picture, and each pixel's index: median cut
/// over the distinct colours, k-means in OKLab, then error diffusion if any had to be merged.
fn quantise(rgba: &[u8]) -> (Vec<u16>, Vec<u8>, bool) {
    let mut counts: HashMap<u16, u32> = HashMap::new();
    for p in rgba.chunks_exact(4) {
        *counts.entry(to_555([p[0], p[1], p[2]])).or_default() += 1;
    }
    let mut colours: Vec<(u16, u32)> = counts.into_iter().collect();
    colours.sort_unstable();
    let reduced = colours.len() > COLOURS;
    let mut pal: Vec<u16> = if reduced { reduce(&colours) } else { colours.iter().map(|c| c.0).collect() };
    pal.sort_unstable();
    pal.dedup();
    let labs: Vec<[f32; 3]> = pal.iter().map(|&c| oklab(rgb_of(c))).collect();
    let rgb: Vec<[f32; 3]> = pal.iter().map(|&c| rgb_of(c).map(f32::from)).collect();
    // The nearest palette entry of every 15-bit colour, found once each.
    let mut near = vec![u16::MAX; 1 << 15];
    let mut nearest = |c: u16| -> u8 {
        let n = &mut near[c as usize];
        if *n == u16::MAX {
            let lab = oklab(rgb_of(c));
            *n = (0..labs.len()).min_by(|&a, &b| dist(lab, labs[a]).total_cmp(&dist(lab, labs[b]))).unwrap_or(0) as u16;
        }
        *n as u8
    };
    let (w, h) = PICTURE;
    let mut idx = vec![0u8; w * h];
    // Floyd–Steinberg, a little under full strength so flat areas stay calm.
    let strength = if reduced { 0.75 } else { 0.0 };
    let mut rows = [vec![[0f32; 3]; w + 2], vec![[0f32; 3]; w + 2]];
    for y in 0..h {
        for x in 0..w {
            let px = &rgba[(y * w + x) * 4..];
            let want: [f32; 3] = std::array::from_fn(|k| (px[k] as f32 + rows[0][x + 1][k]).clamp(0.0, 255.0));
            let i = nearest(to_555(want.map(|v| v.round() as u8)));
            idx[y * w + x] = i;
            for k in 0..3 {
                let e = (want[k] - rgb[i as usize][k]) * strength / 16.0;
                rows[0][x + 2][k] += e * 7.0;
                rows[1][x][k] += e * 3.0;
                rows[1][x + 1][k] += e * 5.0;
                rows[1][x + 2][k] += e;
            }
        }
        rows.swap(0, 1);
        rows[1].fill([0.0; 3]);
    }
    (pal.into_iter().map(opaque).collect(), idx, reduced)
}

/// More than 256 distinct colours down to 256.
fn reduce(colours: &[(u16, u32)]) -> Vec<u16> {
    type Colour = ([u8; 3], u32);
    let all: Vec<Colour> = colours.iter().map(|&(c, n)| (rgb_of(c), n)).collect();
    // The widest channel of a box, and how much splitting it is worth.
    let score = |b: &[Colour]| -> (usize, u64) {
        let range = |k: usize| b.iter().map(|c| c.0[k]).max().unwrap_or(0) - b.iter().map(|c| c.0[k]).min().unwrap_or(0);
        let (axis, r) = (0..3).map(|k| (k, range(k))).max_by_key(|&(_, r)| r).unwrap_or((0, 0));
        (axis, r as u64 * b.iter().map(|c| c.1 as u64).sum::<u64>())
    };
    let first = score(&all);
    let mut boxes = vec![(all.clone(), first)];
    while boxes.len() < COLOURS {
        let Some(i) = (0..boxes.len()).filter(|&i| boxes[i].0.len() > 1).max_by_key(|&i| boxes[i].1 .1) else { break };
        let (mut b, (axis, _)) = boxes.swap_remove(i);
        b.sort_unstable_by_key(|c| c.0[axis]);
        // Half the pixels on each side, and at least one colour.
        let half = b.iter().map(|c| c.1 as u64).sum::<u64>() / 2;
        let mut seen = 0;
        let cut = b.iter().position(|c| { seen += c.1 as u64; seen > half }).unwrap_or(1).clamp(1, b.len() - 1);
        let rest = b.split_off(cut);
        for part in [b, rest] {
            let s = score(&part);
            boxes.push((part, s));
        }
    }
    let mean = |b: &[Colour]| -> [f64; 3] {
        let n = b.iter().map(|c| c.1 as f64).sum::<f64>().max(1.0);
        std::array::from_fn(|k| b.iter().map(|c| c.0[k] as f64 * c.1 as f64).sum::<f64>() / n)
    };
    let mut centres: Vec<[f64; 3]> = boxes.iter().map(|b| mean(&b.0)).collect();
    let labs: Vec<[f32; 3]> = all.iter().map(|c| oklab(c.0)).collect();
    for _ in 0..4 {
        let at: Vec<[f32; 3]> = centres.iter().map(|c| oklab(c.map(|v| v.round() as u8))).collect();
        let mut groups: Vec<Vec<Colour>> = vec![Vec::new(); centres.len()];
        for (c, lab) in all.iter().zip(&labs) {
            let i = (0..at.len()).min_by(|&a, &b| dist(*lab, at[a]).total_cmp(&dist(*lab, at[b]))).unwrap_or(0);
            groups[i].push(*c);
        }
        for (c, g) in centres.iter_mut().zip(&groups) {
            if !g.is_empty() {
                *c = mean(g);
            }
        }
    }
    centres.iter().map(|c| to_555(c.map(|v| v.round() as u8))).collect()
}

/* ───────────────────────── The movies ───────────────────────── */

/// Which movies play around the title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleMovies {
    /// The publisher's logo at power-on (`movie/11`).
    pub publisher: bool,
    /// The developer's logo after it (`movie/8`).
    pub developer: bool,
    /// The intro before the title, and again when nobody presses anything (`movie/5`).
    pub intro: bool,
    /// The demo reel when nobody presses anything, by turns with the intro (`movie/13`).
    pub demo: bool,
    /// The movie after New Game (`movie/0`).
    pub new_game: bool,
}

/// `Fmv_PlayerTask`'s jump table, one word per state.
const TABLE: u32 = 0x8001_0000;
/// The states' code: play the first logo; wait for it, then play the second; wait for that, then the
/// intro; fade the title in; play the intro or the demo; wait for that, then the title.
const FIRST_LOGO: u32 = 0x8001_07E4;
const SECOND_LOGO: u32 = 0x8001_081C;
const THEN_INTRO: u32 = 0x8001_0884;
const FADE_IN: u32 = 0x8001_09AC;
const MENU: u32 = 0x8001_0A50;
const INTRO: u32 = 0x8001_08EC;
const THEN_TITLE: u32 = 0x8001_0944;

/// `beq v0, zero`: on its first run the task goes on to the logos unless it was asked for the title.
/// As a no-op it always starts at the title.
const START: (u32, u32) = (0x8001_0784, 0x1040_000B);
/// `addiu a2, zero, n`: the movie each step plays.
const LOGO_1: u32 = 0x8001_0804;
const LOGO_2: u32 = 0x8001_0854;
const TURN_B: u32 = 0x8001_08FC;
const TURN_A: u32 = 0x8001_0918;
/// `addiu v0, zero, n`: the state after New Game is picked (7 plays its movie, 9 starts the game)
/// and after a minute on the title (0x10 plays the intro or the demo, 3 shows the title again).
const PICKED_NEW_GAME: u32 = 0x8001_0B88;
const IDLE: u32 = 0x8001_0BFC;
const LI_A2: u32 = 0x2406_0000;
const LI_V0: u32 = 0x2402_0000;

const PUBLISHER_MOVIE: u16 = 11;
const DEVELOPER_MOVIE: u16 = 8;
const INTRO_MOVIE: u16 = 5;
const DEMO_MOVIE: u16 = 13;

fn offset(vaddr: u32) -> usize {
    (vaddr - OVR01_VADDR) as usize
}

/// Checks `ovr01` is the title code this module knows, in place and untouched beyond what it sets.
fn known(ovr01: &[u8]) -> Result<()> {
    let err = || bad("TITLE_CODE", "This disc's title code (ovr/1) isn't laid out like the USA release's, so the title screen can't be changed.");
    if ovr01.len() < offset(PALETTE_VADDR) + 3 * COLOURS * 2 {
        return Err(err());
    }
    let w = |va: u32| u32_at(ovr01, offset(va));
    let state = |n: u32| w(TABLE + n * 4);
    let li = |va: u32, op: u32| w(va) & 0xFFFF_0000 == op;
    let ok = [(3, FADE_IN), (4, MENU), (0x10, INTRO), (0x11, THEN_TITLE)].iter().all(|&(n, a)| state(n) == a)
        && [FIRST_LOGO, INTRO].contains(&state(0))
        && [SECOND_LOGO, THEN_INTRO, THEN_TITLE].contains(&state(1))
        && [THEN_INTRO, THEN_TITLE].contains(&state(2))
        && [START.1, 0].contains(&w(START.0))
        && [LOGO_1, LOGO_2, TURN_A, TURN_B].iter().all(|&va| li(va, LI_A2))
        && [PICKED_NEW_GAME, IDLE].iter().all(|&va| li(va, LI_V0));
    if ok {
        Ok(())
    } else {
        Err(err())
    }
}

/// Which movies `ovr01` plays around the title.
pub fn movies(ovr01: &[u8]) -> Result<TitleMovies> {
    known(ovr01)?;
    let w = |va: u32| u32_at(ovr01, offset(va));
    let n = |va: u32| w(va) as u16;
    let (s0, s1, s2) = (w(TABLE), w(TABLE + 4), w(TABLE + 8));
    let (publisher, developer, intro) = if w(START.0) == 0 {
        (false, false, false)
    } else if s0 == INTRO {
        (false, false, true)
    } else if s1 == SECOND_LOGO {
        (true, true, s2 == THEN_INTRO)
    } else {
        let dev = n(LOGO_1) == DEVELOPER_MOVIE;
        (!dev, dev, s1 == THEN_INTRO)
    };
    let demo = n(IDLE) == 0x10 && n(TURN_B) == DEMO_MOVIE;
    Ok(TitleMovies { publisher, developer, intro, demo, new_game: n(PICKED_NEW_GAME) == 7 })
}

/// `ovr01` playing the movies `m` names. All on gives back the game's own code.
pub fn set_movies(ovr01: &[u8], m: &TitleMovies) -> Result<Vec<u8>> {
    known(ovr01)?;
    let mut out = ovr01.to_vec();
    let mut put = |va: u32, w: u32| out[offset(va)..][..4].copy_from_slice(&w.to_le_bytes());
    let logos = m.publisher as u8 + m.developer as u8;
    let after = if m.intro { THEN_INTRO } else { THEN_TITLE };
    put(START.0, if logos == 0 && !m.intro { 0 } else { START.1 });
    put(TABLE, if logos == 0 && m.intro { INTRO } else { FIRST_LOGO });
    put(TABLE + 4, if logos == 1 { after } else { SECOND_LOGO });
    put(TABLE + 8, if logos == 0 { THEN_INTRO } else { after });
    let first = if logos == 1 && m.developer { DEVELOPER_MOVIE } else { PUBLISHER_MOVIE };
    put(LOGO_1, LI_A2 | first as u32);
    put(LOGO_2, LI_A2 | DEVELOPER_MOVIE as u32);
    // The two that take turns; one alone takes both.
    let (a, b) = match (m.intro, m.demo) {
        (true, false) => (INTRO_MOVIE, INTRO_MOVIE),
        (false, true) => (DEMO_MOVIE, DEMO_MOVIE),
        _ => (INTRO_MOVIE, DEMO_MOVIE),
    };
    put(TURN_A, LI_A2 | a as u32);
    put(TURN_B, LI_A2 | b as u32);
    put(IDLE, LI_V0 | if m.intro || m.demo { 0x10 } else { 3 });
    put(PICKED_NEW_GAME, LI_V0 | if m.new_game { 7 } else { 9 });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty title TIM with a grey ramp for the words.
    fn tim() -> Vec<u8> {
        let mut b = Vec::new();
        let clut = 12 + COLOURS * 3 * 2;
        b.extend_from_slice(&0x10u32.to_le_bytes());
        b.extend_from_slice(&0x0Au32.to_le_bytes());
        b.extend_from_slice(&(clut as u32).to_le_bytes());
        for v in [640u16, 496, 256, 3] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for i in 0..COLOURS * 3 {
            let c = if (COLOURS + 1..COLOURS + 16).contains(&i) { ((i - COLOURS) as u16 * 2) * 0x421 | 0x8000 } else { 0 };
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.extend_from_slice(&((12 + STRIDE * 480) as u32).to_le_bytes());
        for v in [640u16, 0, 256, 480] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.resize(b.len() + STRIDE * 480, 0);
        b
    }

    fn code() -> Vec<u8> {
        let mut o = vec![0u8; offset(PALETTE_VADDR) + 3 * COLOURS * 2];
        let mut put = |va: u32, w: u32| o[offset(va)..][..4].copy_from_slice(&w.to_le_bytes());
        for (n, a) in [(0, FIRST_LOGO), (1, SECOND_LOGO), (2, THEN_INTRO), (3, FADE_IN), (4, MENU), (0x10, INTRO), (0x11, THEN_TITLE)] {
            put(TABLE + n * 4, a);
        }
        put(START.0, START.1);
        for (va, n) in [(LOGO_1, 11), (LOGO_2, 8), (TURN_A, 5), (TURN_B, 13)] {
            put(va, LI_A2 | n);
        }
        put(PICKED_NEW_GAME, LI_V0 | 7);
        put(IDLE, LI_V0 | 0x10);
        o
    }

    #[test]
    fn every_choice_of_movies_reads_back() {
        let retail = code();
        let all = TitleMovies { publisher: true, developer: true, intro: true, demo: true, new_game: true };
        assert_eq!(movies(&retail).unwrap(), all);
        let mut seen = std::collections::HashSet::new();
        for bits in 0..32u8 {
            let on = |b: u8| bits & 1 << b != 0;
            let m = TitleMovies { publisher: on(0), developer: on(1), intro: on(2), demo: on(3), new_game: on(4) };
            let set = set_movies(&retail, &m).unwrap();
            assert_eq!(movies(&set).unwrap(), m, "{m:?}");
            assert!(seen.insert(set.clone()), "{m:?} is the same code as another choice");
            // Back on from any choice is the game's own code.
            assert_eq!(set_movies(&set, &all).unwrap(), retail, "{m:?}");
        }
    }

    #[test]
    fn other_code_is_refused() {
        let mut o = code();
        o[offset(IDLE) + 3] = 0;
        assert_eq!(movies(&o).unwrap_err().code, "TITLE_CODE");
        assert_eq!(set_picture(&tim(), &o, &vec![0; 512 * 448 * 4]).unwrap_err().code, "TITLE_CODE");
        assert_eq!(movies(&[]).unwrap_err().code, "TITLE_CODE");
        assert_eq!(picture(&[0; 64]).unwrap_err().code, "TITLE_LAYOUT");
    }

    #[test]
    fn a_picture_of_few_colours_is_kept_exactly() {
        // Every channel a multiple of the console's steps.
        let level = |v: usize| { let v = (v % 32) as u8; v << 3 | v >> 2 };
        let rgba: Vec<u8> = (0..512 * 448).flat_map(|i| [level(i % 512 / 64), level(i / 512 / 32), level(3), 255]).collect();
        let (file, ovr, rep) = set_picture(&tim(), &code(), &rgba).unwrap();
        assert_eq!((rep.colours, rep.reduced), (8 * 14, false));
        assert_eq!(picture(&file).unwrap(), rgba);
        // The code's palette is the file's, and black is opaque in both.
        let p = parts(&file).unwrap();
        let at = offset(PALETTE_VADDR);
        assert_eq!(file[p.clut..p.clut + 512], ovr[at..at + 512]);
        assert!((0..COLOURS).all(|i| u16_at(&file, p.clut + i * 2) != 0));
        assert_eq!(movies(&ovr).unwrap(), movies(&code()).unwrap());
        // And back.
        let (f, o) = restore_picture(&file, &ovr, &tim(), &code()).unwrap();
        assert_eq!((f, o), (tim(), code()));
    }

    #[test]
    fn a_picture_of_many_colours_stays_close() {
        let rgba: Vec<u8> = (0..512 * 448).flat_map(|i| [(i % 512 / 2) as u8, (i / 512 / 2) as u8, 255 - (i % 512 / 2) as u8, 255]).collect();
        let (file, _, rep) = set_picture(&tim(), &code(), &rgba).unwrap();
        assert!(rep.reduced && rep.colours > 200 && rep.colours <= 256, "{rep:?}");
        let back = picture(&file).unwrap();
        // Averaged over 8 × 8 blocks, as the eye does with dither, no channel strays far.
        let mean = |b: &[u8], x: usize, y: usize, k: usize| (0..64).map(|i| b[((y + i / 8) * 512 + x + i % 8) * 4 + k] as f64).sum::<f64>() / 64.0;
        let (mut worst, mut sum, mut n) = (0f64, 0.0, 0.0);
        for y in (0..448).step_by(8) {
            for x in (0..512).step_by(8) {
                for k in 0..3 {
                    let d = (mean(&rgba, x, y, k) - mean(&back, x, y, k)).abs();
                    (worst, sum, n) = (worst.max(d), sum + d, n + 1.0);
                }
            }
        }
        // The far corners of the ramp are the worst: 256 colours can't reach every extreme.
        eprintln!("many colours: off by {:.2} on average, {worst:.1} at worst", sum / n);
        assert!(sum / n < 3.0 && worst < 24.0, "off by {:.2} on average, {worst:.1} at worst", sum / n);
    }

    #[test]
    fn words_are_drawn_in_their_own_slot() {
        let mut file = tim();
        // White on black letters, clear around them.
        let rgba: Vec<u8> = (0..128 * 32).flat_map(|i| match i % 5 { 0 => [255, 255, 255, 255], 1 => [10, 10, 10, 255], _ => [200, 0, 0, 40] }).collect();
        let p = parts(&file).unwrap().pixels;
        file[p] = 7; // a texel of the picture
        let set = set_word(&file, 1, &rgba).unwrap();
        let back = word(&set, 1).unwrap();
        assert!(back.chunks(4).enumerate().all(|(i, c)| match i % 5 { 0 => c[0] > 230 && c[3] == 255, 1 => c[0] < 30 && c[3] == 255, _ => c[3] == 0 }));
        assert_eq!(word(&set, 0).unwrap(), word(&file, 0).unwrap());
        assert_eq!(word(&set, 2).unwrap(), word(&file, 2).unwrap());
        assert_eq!(set[..p + STRIDE * 448], file[..p + STRIDE * 448], "the picture and the palettes stay");
        assert_eq!(set_word(&file, 1, &back).unwrap(), set);
        assert_eq!(restore_word(&set, &file, 1).unwrap(), file);
        assert_eq!(restore_word(&set, &file, 0).unwrap(), set, "only the word asked for");
        assert_eq!(set_word(&file, 3, &rgba).unwrap_err().code, "TITLE_WORD_SLOT");
        assert_eq!(set_word(&file, 0, &rgba[4..]).unwrap_err().code, "TITLE_WORD_SIZE");
    }
}
