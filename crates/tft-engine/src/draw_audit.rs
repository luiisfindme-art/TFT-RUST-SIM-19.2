//! The draw audit of a fight whose random draws are given in advance (World::draw_strict): every random number it uses
//! must come from the given lists, and a draw they lack flags the fight, never a silent draw.
//! - a given queue (the damage code's draws: DrawScript; the script library's random functions: KrandScript) asked for
//!   one more than it holds: "draw missing";
//! - a draw from the world's own generator (World::rand and what calls it): "unrecorded-site draw", with its site;
//! - given draws left unused at the fight's end: "draw unused".
//!
//! The fight stops at the first missing or unrecorded-site draw, and that time is reported: what comes after it means
//! nothing. Every draw taken from a queue is logged with its DrawMeta.

use std::cell::RefCell;

use serde_json::{json, Value as J};

use crate::value::Name;
use crate::world::World;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Flag {
    DrawMissing,
    UnrecordedSite,
}

/// The audit of one fight.
#[derive(Default)]
pub struct DrawAudit {
    /// the first missing or unrecorded-site draw: (world time, kind, what)
    pub stop: RefCell<Option<(f64, Flag, String)>>,
    pub missing: std::cell::Cell<u64>,
    pub unrecorded: std::cell::Cell<u64>,
    /// world draws excused: the one stand-in draw a caller makes after its queue came up short (counted as missing)
    pub grace: std::cell::Cell<u32>,
    /// the draws taken from the given lists: [world time, queue, owner, kind, value, and the three numbers of DrawMeta]
    pub taken: RefCell<Vec<J>>,
    /// given queue calls whose numbers the fight's call did not all use: [world time, what, the call's numbers, used]
    pub left: RefCell<Vec<J>>,
    /// every flag, not only the first: (world time, kind, what) (the draw counters: counts)
    pub flags: RefCell<Vec<(f64, Flag, String)>>,
}

/// Three numbers kept with each given queue entry (its position, its caller, its frame), by the same (owner, kind) key
/// and index as DrawScript (queue "draw") and KrandScript (queue "krand").
#[derive(Default)]
pub struct DrawMeta(pub RefCell<crate::fx::HashMap<(&'static str, Name, u64), Vec<[u64; 3]>>>);

/// Is the world still before the fight's start: its setup making the planning state again (World::replay_setup:
/// augments', traits' and charms' activations, the numbers set with the fight phase's effects on) or Board::begin's
/// arrival frames? The given draws are the fight's, from its first frame, so none of them stands for a draw made before
/// it (Baron's Lair's tank item at the augment's activation, the reward table pick of GA_IonicSpark19_FanQuest_C): such
/// a draw is the world's own, takes nothing from the lists and flags nothing. The fight's start-of-combat draws come
/// after it, as Board::begin enters the fight phase (Qiyana's first roulette color), and take the given ones.
pub fn planning_rebuild(w: &World) -> bool {
    w.replay_setup.get() || w.phase.get() == crate::world::PHASE_ARRIVAL
}

/// A missing or unrecorded-site draw in a strict fight: counted; the first one stops the fight.
pub fn flag(w: &World, kind: Flag, what: String) {
    if planning_rebuild(w) {
        return;
    }
    let a = w.part::<DrawAudit>("draw audit");
    match kind {
        Flag::DrawMissing => a.missing.set(a.missing.get() + 1),
        Flag::UnrecordedSite => a.unrecorded.set(a.unrecorded.get() + 1),
    }
    a.flags.borrow_mut().push((w.now.get(), kind, what.clone()));
    let mut s = a.stop.borrow_mut();
    if s.is_none() {
        *s = Some((w.now.get(), kind, what));
    }
}

/// A draw from the world's own generator in a strict fight (World::rand): the stand-in after a short queue is excused,
/// any other is an unrecorded-site draw.
pub fn world_draw(w: &World, site: String) {
    let a = w.part::<DrawAudit>("draw audit");
    if a.grace.get() > 0 {
        a.grace.set(a.grace.get() - 1);
        return;
    }
    flag(w, Flag::UnrecordedSite, site);
}

/// Has the fight met a missing or unrecorded-site draw (it then stops)?
pub fn stopped(w: &World) -> bool {
    w.draw_strict.get() && w.part::<DrawAudit>("draw audit").stop.borrow().is_some()
}

/// A fight with given draws fought inside a match.
#[derive(Default)]
pub struct ArmiesDraw(pub std::cell::Cell<bool>);

/// The next value of a given queue (`queue` "draw" or "krand"; `list`, `used` its entries and how many are taken):
/// Some(value) logged as taken; None when the queue is empty or used up, which in a strict fight is a missing draw.
pub fn take(w: &World, queue: &'static str, key: (Name, u64), entry: Option<(&Vec<u64>, &mut usize)>) -> Option<u64> {
    if planning_rebuild(w) {
        return None;
    }
    match entry {
        Some((list, used)) if *used < list.len() => {
            let v = list[*used];
            *used += 1;
            if w.draw_strict.get() {
                let meta = w.part::<DrawMeta>("draw meta");
                let m = meta.0.borrow();
                let at = m.get(&(queue, key.0, key.1)).and_then(|l| l.get(*used - 1)).copied().unwrap_or([0; 3]);
                w.part::<DrawAudit>("draw audit").taken.borrow_mut().push(json!([w.now.get(), queue, key.0.as_str(), key.1, v, at[0], format!("{:#x}", at[1]), at[2]]));
            }
            Some(v)
        }
        // (inside a match the armies' and their augments' own scripts run too, whose draws are not given: the world's
        // own)
        None if w.draw_strict.get() && w.part::<ArmiesDraw>("armies draw").0.get() && (key.0.as_str().starts_with("DA_") || key.0.as_str().starts_with("Army_")) => {
            let a = w.part::<DrawAudit>("draw audit");
            a.grace.set(a.grace.get() + 1);
            None
        }
        _ => {
            if w.draw_strict.get() {
                flag(w, Flag::DrawMissing, format!("{queue} kind {} of {}", key.1, key.0.as_str()));
                let a = w.part::<DrawAudit>("draw audit");
                a.grace.set(a.grace.get() + 1);
            }
            None
        }
    }
}

/// The next given call of a queue bracket (natives_kismet QueueScript, key ("unit|script class", kind)): its random
/// values, logged as taken (the call's first value); None when the queue is empty or used up, which in a strict fight
/// is a missing draw.
pub fn take_call(w: &World, key: (Name, u64), entry: Option<(&Vec<Vec<u64>>, &mut usize)>) -> Option<Vec<u64>> {
    if planning_rebuild(w) {
        return None;
    }
    match entry {
        Some((list, used)) if *used < list.len() => {
            let v = list[*used].clone();
            *used += 1;
            if w.draw_strict.get() {
                let meta = w.part::<DrawMeta>("draw meta");
                let m = meta.0.borrow();
                let at = m.get(&("queue", key.0, key.1)).and_then(|l| l.get(*used - 1)).copied().unwrap_or([0; 3]);
                w.part::<DrawAudit>("draw audit").taken.borrow_mut().push(json!([w.now.get(), "queue", key.0.as_str(), key.1, v.first().copied().unwrap_or(0), at[0], format!("{:#x}", at[1]), at[2]]));
            }
            Some(v)
        }
        _ => {
            if w.draw_strict.get() {
                flag(w, Flag::DrawMissing, format!("queue kind {} of {}", key.1, key.0.as_str()));
            }
            None
        }
    }
}

/// A given queue call of `n` numbers of which the fight's call used only `used`: noted in a strict fight (reported with
/// the unused draws).
pub fn left_in_call(w: &World, what: &str, n: usize, used: usize) {
    if w.draw_strict.get() && used < n {
        w.part::<DrawAudit>("draw audit").left.borrow_mut().push(json!([w.now.get(), what, n, used]));
    }
}

/// Given draws left unused at the fight's end ("draw unused"): [queue, owner, kind, unused] per queue with leftovers.
pub fn unused(w: &World) -> Vec<J> {
    let mut out = Vec::new();
    let draws = w.part::<crate::natives_kismet::DrawScript>("draw script");
    for ((owner, kind), (list, used)) in draws.0.borrow().iter() {
        if *used < list.len() {
            out.push(json!(["draw", owner.as_str(), kind, list.len() - used]));
        }
    }
    let ks = w.part::<crate::natives_kismet::KrandScript>("krand script");
    for ((owner, kind), (list, used)) in ks.0.borrow().iter() {
        if *used < list.len() {
            out.push(json!(["krand", owner.as_str(), kind, list.len() - used]));
        }
    }
    // the given queue calls (QueueScript) never made, and calls whose numbers were not all used
    let qs = w.part::<crate::natives_kismet::QueueScript>("queue script");
    for ((owner, kind), (list, used)) in qs.0.borrow().iter() {
        if *used < list.len() {
            out.push(json!(["queue", owner.as_str(), kind, list.len() - used]));
        }
    }
    for l in w.part::<DrawAudit>("draw audit").left.borrow().iter() {
        out.push(json!(["queue numbers", l[1], 0, l[2].as_u64().unwrap_or(0) - l[3].as_u64().unwrap_or(0)]));
    }
    // the auto attacks' rolls (CritScript with the calls counted)
    let cs = w.part::<crate::natives_kismet::CritScript>("crit script");
    if let (Some(rolls), Some(calls)) = (cs.0.borrow().as_ref(), cs.1.borrow().as_ref()) {
        for (owner, list) in rolls {
            let used = calls.get(owner).copied().unwrap_or(0);
            if used < list.len() {
                out.push(json!(["roll", owner.as_str(), 0, list.len() - used]));
            }
        }
    }
    out
}

/// The audit's report for a fight: its state, the first flag, the counts, the unused draws and the draws taken.
pub fn report(w: &World, record: &str) -> J {
    let a = w.part::<DrawAudit>("draw audit");
    let stop = a.stop.borrow().clone();
    let unused = if w.draw_strict.get() { unused(w) } else { Vec::new() };
    let state = if !w.draw_strict.get() {
        record.to_string()
    } else if let Some((_, k, _)) = &stop {
        match k {
            Flag::DrawMissing => "draw-missing".into(),
            Flag::UnrecordedSite => "unrecorded-site".into(),
        }
    } else if !unused.is_empty() {
        "draw-unused".into()
    } else {
        "complete".into()
    };
    json!({
        "state": state,
        "stop": stop.map(|(t, k, what)| json!([t, format!("{k:?}"), what])),
        "missing": a.missing.get(),
        "unrecorded": a.unrecorded.get(),
        "unused": unused,
        "taken": a.taken.borrow().clone(),
    })
}

/// The kind of a flag's draw without its owner ("krand kind 1", "queue kind 0", "auto-attack roll"; "unrecorded site").
pub fn flag_label(kind: Flag, what: &str) -> String {
    if kind == Flag::UnrecordedSite {
        return "unrecorded site".into();
    }
    let head = what.split(" of ").next().unwrap_or(what);
    let head = head.split(':').next().unwrap_or(head);
    if head.starts_with("auto-attack roll") {
        return "auto-attack roll".into();
    }
    head.to_string()
}

/// The draw counters of one fight, by draw kind ("draw k": the damage code's, "krand k": the script library's, "queue
/// k": the queue brackets'; "roll": the auto attacks' rolls): the given draws, those in frames up to `upto_frame`, how
/// many the fight took, how many of those up to `upto_frame` it never took; and the flags (draws asked for that the
/// lists lack, or made at an unrecorded site) up to world time `upto_time`.
pub fn counts(w: &World, upto_frame: u64, upto_time: f64) -> J {
    let mut out: std::collections::BTreeMap<String, [u64; 4]> = Default::default();
    let meta = w.part::<DrawMeta>("draw meta");
    let meta = meta.0.borrow();
    let mut add = |queue: &'static str, owner: Name, kind: u64, n: usize, used: usize| {
        let e = out.entry(format!("{queue} kind {kind}")).or_default();
        e[0] += n as u64;
        e[2] += used.min(n) as u64;
        let frames = meta.get(&(queue, owner, kind));
        for i in 0..n {
            let f = frames.and_then(|l| l.get(i)).map_or(0, |m| m[2]);
            if f <= upto_frame {
                e[1] += 1;
                if i >= used {
                    e[3] += 1;
                }
            }
        }
    };
    let draws = w.part::<crate::natives_kismet::DrawScript>("draw script");
    for ((owner, kind), (list, used)) in draws.0.borrow().iter() {
        add("draw", *owner, *kind, list.len(), *used);
    }
    let ks = w.part::<crate::natives_kismet::KrandScript>("krand script");
    for ((owner, kind), (list, used)) in ks.0.borrow().iter() {
        add("krand", *owner, *kind, list.len(), *used);
    }
    let qs = w.part::<crate::natives_kismet::QueueScript>("queue script");
    for ((owner, kind), (list, used)) in qs.0.borrow().iter() {
        add("queue", *owner, *kind, list.len(), *used);
    }
    let cs = w.part::<crate::natives_kismet::CritScript>("crit script");
    if let (Some(rolls), Some(calls)) = (cs.0.borrow().as_ref(), cs.1.borrow().as_ref()) {
        let e = out.entry("roll".into()).or_default();
        for (owner, list) in rolls {
            let used = calls.get(owner).copied().unwrap_or(0);
            e[0] += list.len() as u64;
            e[2] += used.min(list.len()) as u64;
        }
    }
    let mut flags: std::collections::BTreeMap<String, u64> = Default::default();
    for (t, k, what) in w.part::<DrawAudit>("draw audit").flags.borrow().iter() {
        if *t <= upto_time + 1e-9 {
            *flags.entry(flag_label(*k, what)).or_default() += 1;
        }
    }
    json!({
        "kinds": out.iter().map(|(k, v)| (k.clone(), json!({"recorded": v[0], "recorded_upto": v[1], "taken": v[2], "never_taken_upto": v[3]}))).collect::<serde_json::Map<_, _>>(),
        "flags_upto": flags,
        "own_draws": w.own_draws.get(),
    })
}
