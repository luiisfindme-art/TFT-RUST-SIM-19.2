//! The damage ceremony, as far as it is play: it holds phase 10 (CombatCeremony) open. The phase is 0 s long in the round's
//! data, 1 s in an augment round.
//!
//! PlayerDamage ends, for each player with damage waiting from the fight that has just ended:
//!  - against monsters: the monsters' ceremony, PVECeremonyDuration long (BP_Config_Boom_C);
//!  - against a player with a live tactician: the boom of the player who DEALS the damage, its CeremonyDuration long: the one
//!    that player has equipped, else the set's DefaultBoom (BP_Config_Loadouts19_C). (A deadly hit plays the tactician's
//!    finisher in its place when the player owns one: cosmetics too; the default tactician has none.)
//!  - against a ghost army: none, the damage is paid at once.
//! The latest end of a ceremony is kept, and as phase 10 is entered the phase is made to last until then at least, before any
//! script that waits for the phase hears it.
//!
//! THE HITS. The boom's ability (GA_Boom_Main_C, GA_Boom_CutsceneCeremony_C) plays one timeline from the dealer's tactician
//! (MainCutscene) and one from each unit that deals damage (UnitCutscene). Each has a missile of a fixed speed that starts at the
//! source's root, flies to the target's tactician, 100 above its root, and pays its source's whole entry as it arrives
//! (TFTCutsceneMissileClip_C: ApplyBoomDamage, DamagePercent 1). Units without TacticianDamage have none. The timelines begin in
//! the frame after the fight's end. The monsters' ceremony (GA_Boom_CutsceneCeremony_C, CD_PVE_Unit) is the same without a
//! tactician. So a fight that ends early is paid while others still run, and a player whom that kills alone goes out then. What
//! has not landed by phase 12 is paid there. A player who wears another boom has other moments; every player of a match here
//! wears the set's.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tft_match::frame::Hit;

use crate::asc::actor_ext;
use crate::n;
use crate::value::*;
use crate::world::{World, DELEGATE_PHASE_ENTERED, PHASE_CEREMONY};

type Hears = Rc<dyn Fn(&World, i64, i64)>;

#[derive(Default)]
struct Ceremonies {
    /// the latest end of a ceremony, on the world's clock
    until: Cell<f64>,
    bound: RefCell<Option<Hears>>,
    flying: RefCell<Vec<Flying>>,
}

/// A hit on its way.
struct Flying {
    hit: Hit,
    /// the tactician or the unit it leaves from; none: it is paid as its timeline begins
    from: Option<ObjRef>,
    /// the target's tactician
    to: Option<ObjRef>,
    speed: f64,
    /// when it left and for how long it flies
    flight: Cell<Option<(f64, f64)>>,
}

impl Flying {
    fn seconds(&self) -> f64 {
        let place = |o: &ObjRef| {
            let e = actor_ext(o)?;
            let a = e.actor()?;
            let (x, y) = a.pos.get();
            let z = if crate::tactician::is_tactician(o) { crate::tactician::MARKER_Z } else { crate::natives_board::BOARD_Z + a.pos_z.get() };
            Some([x, y, z])
        };
        // (rounded half up; a monster that deals the base alone has no missile: its entry waits for phase 12)
        let deals = |u: &ObjRef| crate::asc::asc_of(u).map_or(0.0, |s| (s.value_or(n!("TacticianDamage"), 0.0) + 0.5).floor());
        if self.hit.from.is_some() && self.from.as_ref().map_or(0.0, deals) <= 0.0 {
            return f64::INFINITY;
        }
        let (Some(s), Some(t)) = (self.from.as_ref().and_then(place), self.to.as_ref().and_then(place)) else { return 0.0 };
        if self.speed <= 0.0 {
            return 0.0;
        }
        let d = [t[0] - s[0], t[1] - s[1], t[2] + ABOVE - s[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() / self.speed
    }
}

/// How far above the target's root the missiles aim (TargetPosition's OffsetVector Y of the missile clips: turned to Z).
const ABOVE: f64 = 100.0;

/// The match's world has a boom subsystem: its ceremonies hold phase 10 open. (A fight on its own has none.)
pub fn begin(w: &World) {
    let c = w.part::<Ceremonies>("damage ceremonies");
    if c.bound.borrow().is_some() {
        return;
    }
    let f: Hears = Rc::new(|w: &World, _, _| {
        let until = w.part::<Ceremonies>("damage ceremonies").until.get();
        w.phase_end.set(w.phase_end.get().max(until));
    });
    w.listen_phase(DELEGATE_PHASE_ENTERED + PHASE_CEREMONY, &f);
    *c.bound.borrow_mut() = Some(f);
}

/// A ceremony of this many seconds begins now.
pub fn plays(w: &World, seconds: f64) {
    let c = w.part::<Ceremonies>("damage ceremonies");
    c.until.set(c.until.get().max(w.now.get() + seconds));
}

/// How long the monsters' ceremony is.
pub fn of_monsters(w: &World) -> f64 {
    w.image.class_defaults(n!("BP_Config_Boom_C")).get(&n!("PVECeremonyDuration")).map_or(0.0, Value::f)
}

/// How long the ceremony of a player is who has equipped no boom.
pub fn of_the_default_boom(w: &World) -> f64 {
    default_boom(w).map_or(0.0, |d| d.get_n(n!("CeremonyDuration")).f())
}

/// The boom of a player who has equipped none.
fn default_boom(w: &World) -> Option<ObjRef> {
    let config = Name::new(tft_match::set_name("BP_Config_Loadouts18_C"));
    let boom = w.image.class_defaults(config).get(&n!("DefaultBoom")).cloned().unwrap_or(Value::None);
    crate::natives_tft::soft(w, &boom).as_obj().cloned()
}

/// The speed of the missile in this timeline of a ceremony's ability reference (MainCutscene: the tactician's, UnitCutscene: a
/// unit's); 0 without one.
fn missile_speed(w: &World, ability: &Value, timeline: Name) -> f64 {
    let cd = crate::natives_tft::soft(w, &ability.get(n!("Parameters")).get(timeline));
    let parts = cd.get(n!("Group")).get(n!("Modules")).items();
    let missile = parts.iter().filter_map(|p| p.as_obj()).find(|p| p.cls.as_str() == "TFTCutsceneFixedSpeedMissileClip_C");
    missile.map_or(0.0, |p| p.get_n(n!("MissileSpeed")).f())
}

/// The hits of a fight that has just ended leave in the next frame: each from the unit or the tactician it is from (`from`), to the
/// target's tactician. `monsters`: theirs.
pub fn hits_leave(w: &World, hits: &[Hit], from: &dyn Fn(&Hit) -> Option<ObjRef>, to: Option<ObjRef>, monsters: bool) {
    let ability = if monsters {
        w.image.class_defaults(n!("BP_Config_Boom_C")).get(&n!("PVECeremonyRef")).cloned().unwrap_or(Value::None)
    } else {
        default_boom(w).map_or(Value::None, |d| d.get_n(n!("CeremonyRef")))
    };
    let (main, unit) = (missile_speed(w, &ability, n!("MainCutscene")), missile_speed(w, &ability, n!("UnitCutscene")));
    let c = w.part::<Ceremonies>("damage ceremonies");
    let mut flying = c.flying.borrow_mut();
    for hit in hits {
        flying.push(Flying { hit: *hit, from: from(hit), to: to.clone(), speed: if hit.from.is_some() { unit } else { main }, flight: Cell::new(None) });
    }
}

/// The frame at `at`: who is to leave leaves, and the hits that arrive, in the order they left. Each says what still waits for its
/// target after it.
pub fn hits_land(w: &World, at: f64) -> Vec<Hit> {
    take(w, |f| {
        if f.flight.get().is_none() {
            f.flight.set(Some((at, f.seconds())));
        }
        f.flight.get().is_some_and(|(left, long)| at >= left + long)
    })
}

/// Every hit still on its way, paid now.
pub fn rest_of_the_hits(w: &World) -> Vec<Hit> {
    take(w, |_| true)
}

fn take(w: &World, lands: impl Fn(&Flying) -> bool) -> Vec<Hit> {
    let c = w.part::<Ceremonies>("damage ceremonies");
    let (landed, flying): (Vec<Flying>, Vec<Flying>) = std::mem::take(&mut *c.flying.borrow_mut()).into_iter().partition(|f| lands(f));
    let mut out: Vec<Hit> = landed.into_iter().map(|f| f.hit).collect();
    for i in 0..out.len() {
        let of = |h: &Hit| h.target == out[i].target;
        out[i].left = flying.iter().map(|f| &f.hit).filter(|h| of(h)).chain(out[i + 1..].iter().filter(|h| of(h))).map(|h| h.amount).sum();
    }
    *c.flying.borrow_mut() = flying;
    out
}

/// How many frames of `step` can pass from now before one in which a hit leaves or lands; None: none is on its way.
pub fn frames_free(w: &World, step: f64) -> Option<usize> {
    let c = w.part::<Ceremonies>("damage ceremonies");
    let list = c.flying.borrow();
    let next = |f: &Flying| f.flight.get().map_or(0.0, |(left, long)| ((left + long - w.now.get()) / step - 1e-6).ceil() - 1.0);
    list.iter().map(|f| next(f).max(0.0) as usize).min()
}
