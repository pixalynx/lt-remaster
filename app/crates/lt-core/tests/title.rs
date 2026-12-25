//! The title screen (screen 24) against the user's own retail image. Opt in with
//! `LT_TEST_DISC=/path/to/Guardian's Crusade.bin cargo test -p lt-core --test title`.

use lt_core::edit::title::{self, TitleMovies};
use lt_core::edit::title_live::{self, LiveScene};
use lt_core::npc::NpcPack;
use lt_core::scene::{self, SceneKind};
use lt_core::{tim::Tim, DiscImage, FileTable, PsxExe};

const ALL: TitleMovies = TitleMovies { publisher: true, developer: true, intro: true, demo: true, new_game: true };

/// `sys/3` and `ovr/1`.
fn files() -> Option<(Vec<u8>, Vec<u8>)> {
    let image = DiscImage::open(std::env::var_os("LT_TEST_DISC")?).unwrap();
    let table = FileTable::parse(&PsxExe::from_disc(&image).unwrap(), image.sectors()).unwrap();
    let read = |id: &str| {
        let e = table.by_id(id).unwrap();
        image.read_sectors(e.extent.lba, e.extent.sectors).unwrap()
    };
    Some((read("sys/3"), read("ovr/1")))
}

#[test]
fn the_retail_title_is_known() {
    let Some((art, code)) = files() else { return };
    assert_eq!(title::movies(&code).unwrap(), ALL);
    assert_eq!(title::set_movies(&code, &ALL).unwrap(), code);
    // The texture viewer reads it at 8 bits a pixel, though its header doesn't say so.
    let t = Tim::parse(&art).unwrap().info;
    assert_eq!((t.bpp, t.image.w, t.image.h), (8, 256, 480));
    // Sky at the top, and words with clear corners.
    let picture = title::picture(&art).unwrap();
    let sky = &picture[(20 * 512 + 40) * 4..][..3];
    assert!(sky[2] > sky[0], "{sky:?}");
    for i in 0..title::WORDS {
        let w = title::word(&art, i).unwrap();
        assert_eq!(w[3], 0);
        assert!(w.chunks(4).filter(|p| p[3] == 255 && p[0] > 240).count() > 300, "word {i}");
    }
}

#[test]
fn a_new_title_goes_in_and_comes_back_out() {
    let Some((art, code)) = files() else { return };
    // The picture upside down has the same colours, so it goes in unchanged.
    let flipped: Vec<u8> = title::picture(&art).unwrap().chunks(512 * 4).rev().flatten().copied().collect();
    let (a, c, rep) = title::set_picture(&art, &code, &flipped).unwrap();
    assert!(!rep.reduced);
    assert_eq!(title::picture(&a).unwrap(), flipped);
    assert_eq!((a.len(), c.len()), (art.len(), code.len()));
    let mut b = a.clone();
    for i in 0..title::WORDS {
        assert_eq!(title::word(&a, i).unwrap(), title::word(&art, i).unwrap());
        b = title::set_word(&b, i, &vec![255; 128 * 32 * 4]).unwrap();
    }
    assert_eq!(title::picture(&b).unwrap(), flipped);
    for i in 0..title::WORDS {
        b = title::restore_word(&b, &art, i).unwrap();
    }
    assert_eq!(title::restore_picture(&b, &c, &art, &code).unwrap(), (art, code));
}

#[test]
fn a_live_scene_goes_on_and_comes_off() {
    let Some((_, code)) = files() else { return };
    assert_eq!(title_live::read(&code, None), None);
    let scene = LiveScene { chunk: 78, title: "TEST".into(), ..LiveScene::default() };
    let live = title_live::set(&code, None, Some(&scene)).unwrap();
    let back = title_live::read(&live, None).unwrap();
    assert_eq!((back.scene, back.outdated), (scene, false));
    // The movies are still the page's to switch, and the picture's code comes back whole.
    let quiet = title::set_movies(&live, &TitleMovies { publisher: false, developer: false, intro: false, ..ALL }).unwrap();
    assert!(title_live::read(&quiet, None).is_some());
    assert_eq!(title_live::set(&title::set_movies(&quiet, &ALL).unwrap(), None, None).unwrap(), code);
}

/// Every walk-in scene of the game can be started from nothing, the way the live menu does. Each one that
/// stays on the field was also run in the emulator (docs/screens/24-title-screen.md §8).
#[test]
fn every_walk_in_scene_can_start() {
    let Some(path) = std::env::var_os("LT_TEST_DISC") else { return };
    let image = DiscImage::open(path).unwrap();
    let table = FileTable::parse(&PsxExe::from_disc(&image).unwrap(), image.sectors()).unwrap();
    let (mut all, mut moved, mut left) = (0, 0, 0);
    for n in 0..64 {
        let Some(e) = table.by_id(&format!("npc/{n}")) else { continue };
        let b = image.read_sectors(e.extent.lba, e.extent.sectors).unwrap();
        let Some(pack) = NpcPack::parse(&b) else { continue };
        let groups = pack.triggers(&b);
        for s in scene::catalog(&pack, &b).into_iter().filter(|s| s.kind == SceneKind::Trigger && !s.removed) {
            all += 1;
            left += s.tags.iter().any(|t| ["battle", "flight"].contains(t)) as u32;
            let at = scene::start(&groups, &pack.actors, &s, &[], &[0xFE, 0xEE], &|_, _, _| true).unwrap_or_else(|| panic!("npc/{n} actor {}", s.slot));
            moved += ((at.x, at.z) != (s.x, s.z)) as u32;
        }
    }
    assert_eq!((all, left), (115, 20));
    assert!(moved > 0 && moved < 12, "{moved}");
}
