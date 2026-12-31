//! The draw tape: while it runs, every random draw of a match is written down with its site (SITES), whose it is and its
//! number, and the draws of a site can be given numbers from outside. Off by default: then it costs a test of one flag a draw.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};

/// The places that draw a number play depends on: (the site's name, what it draws).
pub const SITES: [(&str, &str); 26] = [
    ("augment tiers", "the row of the three augment rounds' tiers, at the match's begin"),
    ("table pick", "the weighted pick from a data table: shop, carousel, loot, encounter, armory, augments, scripts"),
    ("shop tier", "the tier of a shop slot"),
    ("armory shuffle", "the order of an armory's choices"),
    ("armory timeout", "the choice of an armory whose time ran out"),
    ("carousel count", "how many champions the carousel holds"),
    ("carousel shuffle", "which champion of the carousel holds which item"),
    ("pairing shuffle", "the players' order as opponents are drawn"),
    ("pairing pick", "one of the equally good pairings"),
    ("loot per death", "the orbs of one monster's death"),
    ("round loot count", "one more of the stage's rewards in this round"),
    ("round loot pick", "which of the stage's rewards"),
    ("RandomFloatInRange", "a script's draw"),
    ("RandomBool", "a script's draw"),
    ("RandomBoolWithWeight", "a script's chance; the auto attack's crit"),
    ("RandomFloat", "a script's draw"),
    ("RandomInteger", "a script's draw"),
    ("RandomIntegerInRange", "a script's draw"),
    ("RandomUnitVector", "a script's direction: x, then y and z at the two sites below"),
    ("RandomUnitVector y", ""),
    ("RandomUnitVector z", ""),
    ("Array_Shuffle", "a script's (and an encounter's) shuffle"),
    ("Array_Random", "a script's pick from a list"),
    ("GetRandomPointOnBoxPerimeter", "Miss Fortune's ricochets"),
    ("ChanceToApply", "an effect's chance to apply"),
    ("damage", "the damage code: a hit's crit, a dodge, a heal's and a shield's crit, the removals of a target rule that keeps N at random"),
];

/// Draws that are never fed, and why.
pub const NOT_FED: [(&str, &str); 3] = [
    ("timeline group", "a random group of a timeline has a generator of its own"),
    ("timer", "K2_SetTimerDelegate: one draw a call, times a variance of 0"),
    ("steer", "a player's shop luck set from outside: off on a tape"),
];

/// One draw: which, whose (a player's number, 1 to 8, 0: nobody's; and the actor or script), its rand() value.
#[derive(Clone, Debug, PartialEq)]
pub struct Draw {
    pub site: String,
    pub player: u8,
    pub who: String,
    pub value: u32,
}

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    static PLAYER: Cell<u8> = const { Cell::new(0) };
    static BY: RefCell<String> = const { RefCell::new(String::new()) };
    static SAID: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
    static DRAWS: RefCell<Vec<Draw>> = const { RefCell::new(Vec::new()) };
    static FEED: RefCell<BTreeMap<String, VecDeque<u32>>> = const { RefCell::new(BTreeMap::new()) };
    static FLAT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The number every draw of a flat site gets: 7/8 of the way, so that no usual chance of a crit or a dodge comes true.
pub const FLAT_VALUE: u32 = 0x6fff_ffff;

/// These sites give every draw one number (FLAT_VALUE). The rolls of eight fights that run at once share a site's numbers, and
/// which board rolls first in a frame hangs on the slots the tacticians' idle timelines leave free in the world's list: with
/// one number for all it does not matter who takes which, and two matches can be compared by their rules alone.
pub fn flat(sites: &[&str]) {
    FLAT.with(|f| *f.borrow_mut() = sites.iter().map(|s| s.to_string()).collect());
}

/// The draws to come at each of the sites take these numbers in their order; a site without any left draws as it does.
pub fn feed(numbers: impl IntoIterator<Item = (String, u32)>) {
    FEED.with(|f| {
        let mut f = f.borrow_mut();
        f.clear();
        for (site, v) in numbers.into_iter().filter(|x| SITES.iter().any(|s| s.0 == x.0)) {
            f.entry(site).or_default().push_back(v);
        }
    });
}

/// One site's numbers to come are these from here on.
pub fn feed_site(site: &str, numbers: &[u32]) {
    FEED.with(|f| f.borrow_mut().insert(site.to_owned(), numbers.iter().copied().collect()));
}

/// The numbers no draw has taken yet, by site.
pub fn left() -> Vec<(String, usize)> {
    FEED.with(|f| f.borrow().iter().filter(|x| !x.1.is_empty()).map(|(s, l)| (s.clone(), l.len())).collect())
}

/// Is a tape running on this thread?
#[inline]
pub fn on() -> bool {
    ON.with(Cell::get)
}

/// A tape begins (what was on it goes).
pub fn begin() {
    ON.with(|x| x.set(true));
    DRAWS.with(|x| x.borrow_mut().clear());
}

pub fn end() {
    ON.with(|x| x.set(false));
}

/// The draws since the last call.
pub fn take() -> Vec<Draw> {
    DRAWS.with(|x| std::mem::take(&mut *x.borrow_mut()))
}

/// The next draw is made at that site, for `who`.
#[inline]
pub fn say(site: &str, who: impl FnOnce() -> String) {
    if on() {
        SAID.with(|x| *x.borrow_mut() = Some((site.to_owned(), who())));
    }
}

/// `say`, where nothing has been said yet (a place many functions draw through: the caller's word stands).
#[inline]
pub fn say_if_silent(site: impl FnOnce() -> String) {
    if on() {
        SAID.with(|x| {
            let mut x = x.borrow_mut();
            if x.is_none() {
                *x = Some((site(), String::new()));
            }
        });
    }
}

/// The draws that name nobody are that script's until the returned name is put back.
pub fn by(who: String) -> String {
    BY.with(|x| x.replace(who))
}

/// What follows is that player's (his number, 0: nobody's) until the returned number is put back.
#[inline]
pub fn player(p: u8) -> u8 {
    PLAYER.with(|x| x.replace(p))
}

/// The match's stream gave that number: the one the draw gets (another where it is fed).
#[inline]
pub fn drawn(mut value: u32) -> u32 {
    if on() {
        let (site, mut who) = SAID.with(|x| x.borrow_mut().take()).unwrap_or_else(|| ("?".into(), String::new()));
        // TAPE_TRACE=SITE, a diagnostic: where that site's draws come from; "?": a draw no site was named for.
        static TRACE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        if TRACE.get_or_init(|| std::env::var("TAPE_TRACE").ok()).as_deref() == Some(site.as_str()) {
            eprintln!("DRAW {site}\n{}", std::backtrace::Backtrace::force_capture());
        }
        if who.is_empty() {
            who = BY.with(|x| x.borrow().clone());
        }
        if let Some(v) = FEED.with(|f| f.borrow_mut().get_mut(&site).and_then(VecDeque::pop_front)) {
            value = v;
        }
        if FLAT.with(|f| f.borrow().iter().any(|s| *s == site)) {
            value = FLAT_VALUE;
        }
        DRAWS.with(|x| x.borrow_mut().push(Draw { site, player: PLAYER.with(Cell::get), who, value }));
    }
    value
}
