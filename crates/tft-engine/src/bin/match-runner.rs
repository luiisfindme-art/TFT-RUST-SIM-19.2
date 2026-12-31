//! Many whole matches at once: every thread loads its own image (the engine's objects are not shared between threads) and plays
//! matches on the engine with charms on (driver.rs), one after another. Prints what was played and how
//! fast: the simulator's throughput.
//!
//!     match-runner [MATCHES=8] [THREADS=2] [PLAYERS=8] [SEED=1]

use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use tft_engine::image::Image;
use tft_match::frame::{Rules, Match};
use tft_match::shop::ShopData;

#[derive(Default, Debug, Clone)]
struct Played {
    matches: usize,
    rounds: usize,
    fights: u64,
    frames: u64,
    charms: f64,
    seconds: f64,
    load: f64,
}

fn arg(i: usize, default: u64) -> u64 {
    std::env::args().nth(i).and_then(|a| a.parse().ok()).unwrap_or(default)
}

fn main() {
    let matches = arg(1, 8) as usize;
    let threads = arg(2, 2) as usize;
    let players = arg(3, 8) as usize;
    let seed = arg(4, 1);
    let missing = tft_match::missing_files();
    if !missing.is_empty() {
        let dir = tft_match::data_dir();
        let shown = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone()).display().to_string();
        eprintln!("The game data is not here yet. These files are missing in the folder {}:", shown.trim_start_matches(r"\\?\"));
        for p in &missing {
            eprintln!("  {}", p.strip_prefix(&dir).unwrap_or(p).display());
        }
        eprintln!("The data belongs to Riot Games, so it does not come with this program. Open GUIDE.md and do step 4.");
        std::process::exit(2);
    }
    let rules = Arc::new(Rules::load_default());
    let data = Arc::new(ShopData::load_default());
    let next = AtomicUsize::new(0);
    let t0 = Instant::now();
    let results: Vec<Played> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let (rules, data, next) = (rules.clone(), data.clone(), &next);
                s.spawn(move || {
                    let t = Instant::now();
                    let image = Rc::new(Image::load_default());
                    let mut out = Played { load: t.elapsed().as_secs_f64(), ..Default::default() };
                    let t = Instant::now();
                    loop {
                        let k = next.fetch_add(1, Ordering::Relaxed);
                        if k >= matches {
                            break;
                        }
                        let (mut m, mut d, shared): (Match, _, _) = tft_engine::driver::new_match(&image, &rules, &data, seed.wrapping_mul(1_000_003).wrapping_add(k as u64), players);
                        while !m.over {
                            m.play_round(&mut d);
                            out.rounds += 1;
                        }
                        out.matches += 1;
                        out.fights += d.fights.stats.fights;
                        out.frames += d.fights.stats.frames;
                        out.charms += shared.stats.borrow().get("charms bought").copied().unwrap_or(0.0);
                    }
                    out.seconds = t.elapsed().as_secs_f64();
                    out
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let wall = t0.elapsed().as_secs_f64();
    let total = results.iter().fold(Played::default(), |a, b| Played {
        matches: a.matches + b.matches,
        rounds: a.rounds + b.rounds,
        fights: a.fights + b.fights,
        frames: a.frames + b.frames,
        charms: a.charms + b.charms,
        seconds: a.seconds.max(b.seconds),
        load: a.load.max(b.load),
    });
    println!(
        "{} matches of {players} players on {threads} threads: {} rounds, {} fights ({} frames), {} charms bought",
        total.matches, total.rounds, total.fights, total.frames, total.charms
    );
    println!(
        "wall {wall:.1} s (image load {:.1} s a thread); {:.2} matches a minute, {:.1} fights a second",
        total.load,
        total.matches as f64 * 60.0 / total.seconds.max(1e-9),
        total.fights as f64 / total.seconds.max(1e-9)
    );
}
