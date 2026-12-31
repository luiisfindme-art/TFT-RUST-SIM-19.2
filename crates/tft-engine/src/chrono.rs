//! Timelines ("chrono"): a ChronoDef of the image, played.

use std::cell::{Cell, RefCell};
use crate::fx::{HashMap, HashSet};
use std::rc::Rc;

use crate::fx::IndexMap;

use crate::n;
use crate::tags as T;
use crate::value::*;
use crate::world::{Ticker, World};

/// Timeline updates after the first, those whose step from the clock differs from the pass's dt, and of those the ones
/// differing by more than 1e-6 s (a missed update caught up, not float rounding) (all threads).
pub static CHRONO_STEPS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Parts tested at a go-to's scrub (Player::scrub); the second number stays 0.
pub static SCRUB_CHECKS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Parts timed by their duration (StopPoint AnchorType 0) that started.
pub static FIXED_PARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Timelines stopped by their maximum duration.
pub static MAX_STOPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct Module {
    pub obj: ObjRef,
    pub cls: Name,
    pub event: Option<Name>,
    pub phase: i64,
    pub play: f64,
    pub stop: f64,
    pub anim: bool,
    /// an animation part's EndTime - StartTime, its PlayRateScalingThreshold (when bUseRateScalingThreshold) and its
    /// EventsToFire (name, EventStartTime)
    pub length: f32,
    pub threshold: Option<f32>,
    pub events: Vec<(Name, f32)>,
    pub loop_: bool,
    /// the sequencer sort's tie-break after the rank: the index of the module's Track in its ChronoDef's GroupTracks,
    /// -1 when it is not there (not its EvaluationOrder)
    pub order: i64,
    /// EvaluationOrder: the Active list's order (Player::start_part), equal ones in the order they started
    pub eval_order: i64,
    /// ReentryBehavior is 1: a scrub leaves it playing when its window holds the new age (Player::scrub)
    pub reentry: bool,
    pub server: bool,
    pub kind: Option<&'static str>,
    pub stop_phase: i64,
    /// a StopPoint of AnchorType 0: StopTime = PlayTime + the module's duration (its FixedDuration)
    pub fixed: Option<f64>,
    /// a StopPoint of AnchorType 2: it stops as the sequence ends
    pub stops_last: bool,
    /// its own Conditions ((condition, bDesiredResult)), asked when it starts
    pub conds: Vec<(ObjRef, bool)>,
    /// CheckConditionOnTick: asked again every update while it plays, a failure stops it
    pub tick_check: bool,
    /// bPlayPrePhaseEnd: its start (and a zero-length stop) ranks before the phase change at the same time
    pub prephase: bool,
    /// the module's place in the sequencer's last tie-break (table_rank): a fixed order, so that a fight gives the same
    /// result in every run
    pub rank: usize,
    /// its Track (the group's ChronoTrack it sits on; a TFTRandomGroupCondition picks tracks)
    pub track: Option<Name>,
    /// a TFTChronoModuleMultiTriggerEvent: (MultiTriggerEventName, NumTriggers); see Player::multi_fire
    pub multi: Option<(Name, i32)>,
}

/// A group's TFTRandomGroupCondition: its Tracks and their weights (Probabilities, by the Tracks' index), the result
/// it must give (bDesiredResult).
pub struct RandomGroup {
    pub tracks: Vec<Option<Name>>,
    pub weights: Vec<f64>,
    pub want: bool,
}

/// FC_CHRONO=NAME: this timeline is traced (Player::start_part, Player::stop)
pub fn chrono_traced(cd: &ObjRef) -> bool {
    static T: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    T.get_or_init(|| std::env::var("FC_CHRONO").ok()).as_ref().is_some_and(|k| cd.name.as_str().contains(k.as_str()))
}

/// FC_CHRONO_UNIT=KEY narrows FC_CHRONO to the timelines whose source unit's key holds KEY
pub fn chrono_unit_ok(src: &Value) -> bool {
    static U: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    U.get_or_init(|| std::env::var("FC_CHRONO_UNIT").ok()).as_ref().is_none_or(|k| src.as_obj().map(|o| crate::asc::asc_of(o).map_or(o.name, |s| s.owner_key())).is_some_and(|n| n.as_str().contains(k.as_str())))
}

/// The track a TFTRandomGroupCondition plays for a draw `u` in [0, 1) (Player::random_pick), in floats: u x the sum of
/// the weights, then each track in order takes its weight off and the first that brings it to 0 or below is the pick
/// (every weight 0: the first track); none when the group has no track.
pub fn draw_track(weights: &[f64], u: f32) -> Option<usize> {
    let mut rest = u * weights.iter().fold(0.0f32, |s, w| s + *w as f32);
    for (i, w) in weights.iter().enumerate() {
        rest -= *w as f32;
        if rest <= 0.0 {
            return Some(i);
        }
    }
    weights.len().checked_sub(1)
}

/// The track taken where no draw is given: the largest weight, the first on a tie.
pub fn pick_track(weights: &[f64]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, w) in weights.iter().enumerate() {
        if best.is_none_or(|b| *w > weights[b]) {
            best = Some(i);
        }
    }
    best
}

/// Where a Play's start lands in the flow, in floats: flow entry `flow`, loop count `loops`, elapsed time `elapsed`.
/// While the entry's length (its PhaseDurations entry, at least 0.01; 0.2 when missing) is at most the elapsed time:
/// - an endless entry (LoopCount < 0) takes elapsed modulo length (0 when |length| <= 1e-8) and adds floor(that /
///   length) to the loop count (always 0);
/// - an entry with no loops left (LoopCount - count <= 0) takes one length off and goes to the next entry with the
///   count 0;
/// - otherwise n = min(floor(elapsed / length), loops left) loops are taken off at once (count += n, elapsed -= length
///   x n) and when the count reaches LoopCount it goes to the next entry with the count 0, the elapsed time kept (that
///   entry's last play is skipped).
///
/// Past the last entry the player is finished and stops.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeekAt {
    pub flow: usize,
    pub loops: i64,
    pub elapsed: f32,
    pub finished: bool,
}

/// The walk over the flow (see SeekAt): `entries` are the flow's (length, LoopCount), `flow` the entry the
/// Play names, `start` its start offset, `loops` its loop count.
pub fn seek_position(entries: &[(f32, i64)], flow: usize, start: f32, loops: i64) -> SeekAt {
    let mut at = SeekAt { flow, loops, elapsed: start, finished: false };
    let Some(&(mut len, _)) = entries.get(flow) else {
        at.finished = true;
        return at;
    };
    let floor_i = |q: f32| -> i64 {
        // floor: truncated, then minus 1 when that is above
        let t = q as i32;
        (t - i32::from(q < t as f32)) as i64
    };
    while len <= at.elapsed {
        let count = entries[at.flow].1;
        if count < 0 {
            at.elapsed = if len.abs() <= 1e-8 { 0.0 } else { at.elapsed % len };
            at.loops += floor_i(at.elapsed / len);
        } else {
            let left = count - at.loops;
            if left <= 0 {
                at.elapsed -= len;
                at.flow += 1;
                at.loops = 0;
            } else {
                let n = floor_i(at.elapsed / len).min(left);
                at.loops += n;
                at.elapsed -= len * n as f32;
                if count <= at.loops {
                    at.flow += 1;
                    at.loops = 0;
                }
            }
        }
        if at.flow >= entries.len() {
            at.finished = true;
            break;
        }
        len = entries[at.flow].0;
    }
    at
}

/// Is a part whose whole window lies at or before a scrub's Age started and stopped by the scrub (true), or left out
/// (false)? A projectile part is started and stopped, a movement part with bPersistLocation and a facing part with
/// bPersist too; every other kind is left out.
pub fn should_play_and_stop(m: &Module) -> bool {
    match m.kind {
        Some("projectile") => true,
        Some("movement") => m.obj.get_n(crate::n!("bPersistLocation")).truthy(),
        Some("facing") => m.obj.get_n(crate::n!("bPersist")).truthy(),
        _ => false,
    }
}

/// The parameters a timeline declares, with their defaults (its ChronoDefComponents' ChronoParameterDefComponent
/// Parameters), by type: 0 Scalar: DefaultScalar; 1 Vector: DefaultVector; 3 Bool: bDefaultBool as 0 / 1. The defaults
/// fill in what the script has not set and every binding is applied. Colors and textures are looks.
#[derive(Default)]
struct Declared {
    scalars: HashMap<Name, f64>,
    vectors: HashMap<Name, (f64, f64, f64)>,
}

impl Declared {
    fn new(cd: &ObjRef) -> Declared {
        let mut out = Declared::default();
        for c in cd.get_n(crate::n!("ChronoDefComponents")).items() {
            let Some(c) = c.as_obj() else { continue };
            for p in c.get_n(crate::n!("Parameters")).items() {
                let Value::Str(name) = p.get(crate::n!("ParameterName")) else { continue };
                match p.get(crate::n!("Type")).i() {
                    0 => {
                        out.scalars.insert(name, p.get(crate::n!("DefaultScalar")).f());
                    }
                    1 => {
                        let v = p.get(crate::n!("DefaultVector"));
                        out.vectors.insert(name, (num(&v, "X", 0.0), num(&v, "Y", 0.0), num(&v, "Z", 0.0)));
                    }
                    3 => {
                        out.scalars.insert(name, p.get(crate::n!("bDefaultBool")).truthy() as i64 as f64);
                    }
                    _ => {}
                }
            }
        }
        out
    }
}

/// A module's rank: its place in the default image's object order, backwards; none: last.
fn table_rank(o: &ObjRef) -> usize {
    static R: std::sync::OnceLock<HashMap<Name, usize>> = std::sync::OnceLock::new();
    let r = R.get_or_init(|| crate::image::ImageData::shared_default().raw_order.iter().enumerate().map(|(i, p)| (*p, i)).collect());
    o.path.and_then(|p| r.get(&p).copied()).map_or(usize::MAX, |i| usize::MAX - 1 - i)
}

pub struct Group {
    pub obj: ObjRef,
    pub conditions: Vec<(ObjRef, bool)>,
    pub children: Vec<Rc<Group>>,
    pub modules: Vec<Rc<Module>>,
    /// its projectile parts, those the server does not play too (Program::shots)
    pub shots: Vec<Rc<Module>>,
    pub first_active: bool,
    pub sequence: bool,
    /// bIsMuted: its modules never start
    pub muted: bool,
    /// its Filter's TFTRandomGroupCondition: one of its Tracks plays, picked by weight
    pub random: Option<RandomGroup>,
    /// the Track of each child group (its Children entry), in the order of `children`
    pub child_tracks: Vec<Option<Name>>,
}

/// A ChronoDef worked out once: phase lengths, the flow, the group tree with its server-side modules.
pub struct Program {
    pub name: Name,
    pub phases: Vec<Name>,
    pub durations: IndexMap<Name, f64>,
    pub flow: Vec<(Name, i64)>,
    pub root: Option<Rc<Group>>,
    /// the phases' markers (Program::markers)
    pub anchors: Vec<f32>,
    /// every server part, in tree order, and the sequencer's event list over them (Program::sequence)
    pub parts: Vec<Part>,
    /// every projectile part, the server's or not, with its groups from the root down, in tree order: what
    /// FireChronoProjectiles fires (flight_task.rs)
    pub shots: Vec<(Rc<Module>, Rc<[Rc<Group>]>)>,
    pub events: Vec<SeqEvent>,
    /// its length with its loops, and with every phase once (Program::lengths)
    pub length: f32,
    pub length_once: f32,
    declared: Declared,
}
crate::ext_obj!(Program, "chrono program");

/// A server part of a timeline as its sequencer holds it: the module, the groups above it, root first (their filters
/// are asked when it starts: Player::may_play), and its PlayTime / StopTime on the sequencer's axis (floats).
#[derive(Clone)]
pub struct Part {
    pub m: Rc<Module>,
    pub chain: Rc<[Rc<Group>]>,
    pub play: f32,
    pub stop: f32,
}

/// What an event of the sequencer's list is (stop, gate, phase start, start): the part, or the phase, by its place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    Stop(usize),
    Gate(usize),
    Phase(usize),
    Play(usize),
}

/// One event of the sequencer's list, at the time it is walked at. The events are sorted, then each event's time is
/// made at most the next one's, from the list's end. The walk goes down that list with a cursor while an event's time
/// is at or before its target and sets the sequencer's age to it; the scrub walks it from the start up to that age. So
/// an event that sorts before a slightly earlier one (within 1e-4, a lower rank or Track index) fires together with it.
#[derive(Clone, Copy, Debug)]
pub struct SeqEvent {
    pub time: f32,
    pub what: What,
    /// its time was lowered to the next one's
    pub lowered: bool,
}

/// The event list's times by part and phase (Player::list_times: for checks).
pub struct ListTimes {
    /// (the part's Module, its stop) -> that event's list time
    pub module: HashMap<(usize, bool), f32>,
    /// each phase's gate (its end, at the next marker), by phase index
    pub gate: Vec<f32>,
    /// how many events the fix-up lowered
    pub lowered: usize,
}

fn vname(v: &Value) -> Name {
    match v {
        Value::Str(s) => *s,
        _ => n!("None"),
    }
}

fn num(v: &Value, key: &str, default: f64) -> f64 {
    match v.get(Name::new(key)) {
        Value::None => default,
        x => x.f(),
    }
}

impl Program {
    fn new(cd: &ObjRef) -> Program {
        let phases: Vec<Name> = cd.get_n(crate::n!("Phases")).items().iter().map(vname).collect();
        let flow_v = cd.get_n(crate::n!("DefaultPhaseFlow"));
        let mut durations = IndexMap::default();
        if let Value::Map(m) = flow_v.get(crate::n!("PhaseDurations")) {
            for (k, v) in m.borrow().iter() {
                durations.insert(vname(&thaw(k)), v.f());
            }
        }
        let defs = flow_v.get(crate::n!("PhaseFlowDefinitions")).items();
        let mut flow: Vec<(Name, i64)> = match defs.first() {
            Some(d) => d.get(crate::n!("PhaseFlow")).items().iter().map(|p| (vname(&p.get(crate::n!("Phase"))), num(p, "LoopCount", 0.0) as i64)).collect(),
            // a definition without a flow plays every phase of its list but the last, once
            None => phases.iter().take(phases.len().saturating_sub(1)).map(|p| (*p, 0)).collect(),
        };
        // ... and a phase its list does not hold is taken out of a flow
        flow.retain(|p| phases.contains(&p.0));
        // the def's GroupTracks: the sort's tie-break is a module's Track's place in it (Module::order)
        let tracks: Vec<Option<Name>> = cd
            .get_n(crate::n!("GroupTracks"))
            .items()
            .into_iter()
            .map(|v| match v {
                Value::Obj(o) => o.path,
                _ => None,
            })
            .collect();
        let root = match cd.get_n(crate::n!("Group")) {
            Value::Obj(g) => {
                let mut solo = HashSet::default();
                Program::solo_classes(&g, &mut solo);
                Some(Rc::new(Program::group(&g, &tracks, &solo)))
            }
            _ => None,
        };
        let mut p = Program { name: cd.name, phases, durations, flow, root, anchors: Vec::new(), parts: Vec::new(), shots: Vec::new(), events: Vec::new(), length: 0.0, length_once: 0.0, declared: Declared::new(cd) };
        (p.length, p.length_once) = p.lengths(&defs);
        p.anchors = p.markers();
        p.parts = p.all_parts();
        p.shots = p.all_shots();
        p.events = p.sequence();
        p
    }

    /// The timeline's two durations, in floats: over every phase flow of the def its phases' lengths, each (LoopCount +
    /// 1) times (a flow with an endless phase: the greatest float); with IgnoreLoopingForDuration every entry of
    /// PhaseDurations once.
    fn lengths(&self, flows: &[Value]) -> (f32, f32) {
        let one = |flow: &Value| {
            let mut sum = 0.0f32;
            for p in flow.get(crate::n!("PhaseFlow")).items() {
                let loops = num(&p, "LoopCount", 0.0) as i32;
                if loops < 0 {
                    return f32::MAX;
                }
                sum += self.phase_len(&vname(&p.get(crate::n!("Phase")))) as f32 * (loops + 1) as f32;
            }
            sum
        };
        (flows.iter().fold(0.0, |t, f| t + one(f)), self.durations.keys().fold(0.0, |t, k| t + self.phase_len(k) as f32))
    }

    /// The markers' times on the sequencer's axis: a float running sum of the phases' lengths in definition order,
    /// marker k at the sum of the lengths before it (the def's last marker adds no length).
    fn markers(&self) -> Vec<f32> {
        let mut t = 0.0f32;
        self.phases
            .iter()
            .map(|p| {
                let at = t;
                t += self.phase_len(p) as f32;
                at
            })
            .collect()
    }

    /// A point on that axis for a module's PlayPoint / StopPoint of AnchorType 1: marker k's time plus RelativeOffset x
    /// (marker k+1's time - marker k's), in floats, k at most the second last.
    fn at(&self, k: i64, offset: f64) -> f32 {
        let n = self.anchors.len() as i64;
        if n < 2 {
            return self.anchors.first().copied().unwrap_or(0.0);
        }
        let k = k.clamp(0, n - 2) as usize;
        let (a, b) = (self.anchors[k], self.anchors[k + 1]);
        a + (offset as f32) * (b - a)
    }

    fn all_shots(&self) -> Vec<(Rc<Module>, Rc<[Rc<Group>]>)> {
        fn walk(g: &Rc<Group>, above: &[Rc<Group>], out: &mut Vec<(Rc<Module>, Rc<[Rc<Group>]>)>) {
            let chain: Rc<[Rc<Group>]> = above.iter().chain(std::iter::once(g)).cloned().collect();
            out.extend(g.shots.iter().map(|m| (m.clone(), chain.clone())));
            for c in &g.children {
                walk(c, &chain, out);
            }
        }
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            walk(root, &[], &mut out);
        }
        out
    }

    fn all_parts(&self) -> Vec<Part> {
        fn walk(p: &Program, g: &Rc<Group>, above: &[Rc<Group>], out: &mut Vec<Part>) {
            let chain: Rc<[Rc<Group>]> = above.iter().chain(std::iter::once(g)).cloned().collect();
            for m in &g.modules {
                let play = p.at(m.phase, m.play);
                // AnchorType 0: PlayTime + the duration, in floats. AnchorType 2: the sequence's own Duration; a stop
                // before the play point: the two are exchanged
                let stop = match m.fixed {
                    Some(d) => play + d as f32,
                    None if m.stops_last => p.anchors.last().copied().unwrap_or(0.0),
                    None => p.at(m.stop_phase, m.stop),
                };
                let (play, stop) = if stop < play { (stop, play) } else { (play, stop) };
                out.push(Part { m: m.clone(), chain: chain.clone(), play, stop });
            }
            for c in &g.children {
                walk(p, c, &chain, out);
            }
        }
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            walk(self, root, &[], &mut out);
        }
        out
    }

    /// The sequencer's event list (SeqEvent). For each phase but the def's last marker a phase start (rank 4) at its
    /// marker and a gate (rank 3) at the next marker; for each part a start at its PlayTime (rank 1 with
    /// bPlayPrePhaseEnd, else 6) and a stop at its StopTime (rank 0 when StopTime - PlayTime > 1e-4 in floats, else 2
    /// with bPlayPrePhaseEnd, else 6). Sorted: times more than 1e-4 apart by time, else by rank, two phase events by
    /// their phase index, two part events by Module::order (the Track's index in GroupTracks), then the module
    /// (Module::rank), its start before its stop. Every part is listed: no condition is asked here.
    fn sequence(&self) -> Vec<SeqEvent> {
        let mut evs: Vec<(f32, i32, What)> = Vec::new();
        for i in 0..self.anchors.len().saturating_sub(1) {
            evs.push((self.anchors[i], 4, What::Phase(i)));
            evs.push((self.anchors[i + 1], 3, What::Gate(i)));
        }
        for (i, p) in self.parts.iter().enumerate() {
            evs.push((p.play, if p.m.prephase { 1 } else { 6 }, What::Play(i)));
            let rank = if p.stop - p.play > 1e-4 {
                0
            } else if p.m.prephase {
                2
            } else {
                6
            };
            evs.push((p.stop, rank, What::Stop(i)));
        }
        let part = |w: &What| match *w {
            What::Play(i) => Some((i, false)),
            What::Stop(i) => Some((i, true)),
            _ => None,
        };
        let phase = |w: &What| match *w {
            What::Phase(i) | What::Gate(i) => i as i64,
            _ => -1,
        };
        let less = |a: &(f32, i32, What), b: &(f32, i32, What)| -> bool {
            if (a.0 - b.0).abs() > 1e-4f32 {
                return a.0 < b.0;
            }
            if a.1 != b.1 {
                return a.1 < b.1;
            }
            match (part(&a.2), part(&b.2)) {
                (Some((x, _)), Some((y, _))) if x != y => {
                    let (x, y) = (&self.parts[x].m, &self.parts[y].m);
                    (x.order, x.rank) < (y.order, y.rank)
                }
                (Some((_, x)), Some((_, y))) => !x && y,
                _ => phase(&a.2) < phase(&b.2),
            }
        };
        let mut sorted: Vec<(f32, i32, What)> = Vec::with_capacity(evs.len());
        for e in evs {
            let mut j = sorted.len();
            while j > 0 && less(&e, &sorted[j - 1]) {
                j -= 1;
            }
            sorted.insert(j, e);
        }
        let mut out: Vec<SeqEvent> = sorted.iter().map(|e| SeqEvent { time: e.0, what: e.2, lowered: false }).collect();
        for k in (0..out.len().saturating_sub(1)).rev() {
            if out[k + 1].time < out[k].time {
                out[k].time = out[k + 1].time;
                out[k].lowered = true;
            }
        }
        out
    }

    /// A phase's length: its PhaseDurations entry, at least 0.01 s; a phase not in the map lasts 0.2 s.
    pub fn phase_len(&self, name: &Name) -> f64 {
        static OLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OLD.get_or_init(|| std::env::var("BISECT_PHASE_LEN").is_ok()) {
            return self.durations.get(name).copied().unwrap_or(0.0);
        }
        match self.durations.get(name) {
            Some(d) => {
                if *d <= 0.01 {
                    0.01
                } else {
                    *d
                }
            }
            None => 0.2,
        }
    }

    /// The classes of the parts with bSolo on, over all the parts of all groups, muted ones and those for clients too.
    fn solo_classes(g: &ObjRef, out: &mut HashSet<Name>) {
        for c in g.get_n(crate::n!("Children")).items() {
            if let Value::Obj(gi) = c.get(crate::n!("GroupInstance")) {
                Program::solo_classes(&gi, out);
            }
        }
        out.extend(g.get_n(crate::n!("Modules")).items().iter().filter_map(Value::as_obj).filter(|o| o.get_n(crate::n!("bSolo")).truthy()).map(|o| o.cls));
    }

    fn group(g: &ObjRef, tracks: &[Option<Name>], solo: &HashSet<Name>) -> Group {
        let mut out = Group { obj: g.clone(), conditions: Vec::new(), children: Vec::new(), modules: Vec::new(), shots: Vec::new(), first_active: false, sequence: false, muted: g.get_n(crate::n!("bIsMuted")).truthy(), random: None, child_tracks: Vec::new() };
        let path_of = |v: Value| match v {
            Value::Obj(o) => o.path,
            _ => None,
        };
        for bnd in g.get_n(crate::n!("Filter")).get(crate::n!("Bindings")).items() {
            let Value::Obj(cond) = bnd.get(crate::n!("Condition")) else { continue };
            if cond.cls == n!("TFTFirstActiveGroupCondition") {
                out.first_active = true;
            } else if cond.cls == n!("TFTSequenceCondition") {
                out.sequence = true;
            } else if cond.cls == n!("TFTRandomGroupCondition") {
                // the condition's group's Tracks, weighted by Probabilities (by index; a missing one 1)
                let tracks: Vec<Option<Name>> = g.get_n(crate::n!("Tracks")).items().into_iter().map(path_of).collect();
                // (the weights are filled up with 1.0 to the number of tracks, a longer list is cut)
                let mut weights: Vec<f64> = cond.get_n(crate::n!("Probabilities")).items().iter().map(|p| p.f()).collect();
                weights.resize(tracks.len(), 1.0);
                out.random = Some(RandomGroup { tracks, weights, want: bnd.get(crate::n!("bDesiredResult")).truthy() });
            } else {
                out.conditions.push((cond, bnd.get(crate::n!("bDesiredResult")).truthy()));
            }
        }
        for c in g.get_n(crate::n!("Children")).items() {
            if let Value::Obj(gi) = c.get(crate::n!("GroupInstance")) {
                out.children.push(Rc::new(Program::group(&gi, tracks, solo)));
                out.child_tracks.push(path_of(c.get(crate::n!("Track"))));
            }
        }
        for o in g.get_n(crate::n!("Modules")).items() {
            if let Value::Obj(o) = o {
                // a part whose Mute is set never plays, nor does a CommentChronoModule
                if o.get_n(crate::n!("Mute")).truthy() || o.cls == n!("CommentChronoModule") {
                    continue;
                }
                // beside a solo part of its class a part without bSolo is refused
                if solo.contains(&o.cls) && !o.get_n(crate::n!("bSolo")).truthy() {
                    continue;
                }
                if o.cls != n!("TFTChronoModuleProjectile") && !o.get_n(crate::n!("bShouldPlayOnServer")).truthy() {
                    continue;
                }
                let m = Rc::new(Program::module(&o, tracks));
                if m.kind == Some("projectile") {
                    out.shots.push(m.clone());
                }
                // (what the server does not play, or what does nothing here, is no part of the sequence)
                // (nor one whose points are of an unknown kind)
                let known = |point: Name, kinds: std::ops::RangeInclusive<i64>| kinds.contains(&(num(&o.get_n(point), "AnchorType", 1.0) as i64));
                if m.server && known(crate::n!("PlayPoint"), 1..=1) && known(crate::n!("StopPoint"), 0..=2) && (m.event.is_some() || !m.events.is_empty() || m.kind.is_some() || m.multi.is_some()) {
                    out.modules.push(m);
                }
            }
        }
        out
    }

    fn module(o: &ObjRef, tracks: &[Option<Name>]) -> Module {
        let server = o.get_n(crate::n!("bShouldPlayOnServer")).truthy();
        let en = o.get_n(crate::n!("EventName"));
        let event = if o.get_n(crate::n!("bFireEvent")).truthy() && !matches!(en, Value::None) && vname(&en) != n!("None") { Some(vname(&en)) } else { None };
        let (play, stop) = (o.get_n(crate::n!("PlayPoint")), o.get_n(crate::n!("StopPoint")));
        let phase = num(&play, "MarkerIndex", 0.0) as i64;
        // AnchorType 0: timed from the PlayPoint by the module's duration, not from a marker
        let fixed = if num(&stop, "AnchorType", 1.0) as i64 == 0 { Some(num(&Value::Obj(o.clone()), "FixedDuration", 0.0)) } else { None };
        let stop_phase = if fixed.is_some() { phase } else { num(&stop, "MarkerIndex", phase as f64) as i64 };
        let kind = if o.cls == n!("TFTChronoModuleProjectile") {
            Some("projectile")
        } else if o.cls == n!("TFTChronoModuleMovement") {
            Some("movement")
        } else if o.cls == n!("TFTChronoModuleFacing") {
            Some("facing")
        } else if o.cls == n!("TFTChronoModuleGameplayTag") {
            Some("tag")
        } else if o.cls == n!("TFTChronoModuleSeekToPhase") {
            Some("seek")
        } else if o.cls == n!("TFTChronoModulePhaseGate") {
            Some("gate")
        } else if o.cls == n!("TFTChronoModuleSpawnActor") {
            Some("spawn")
        } else if o.cls == n!("TFTChronoModulePlayChrono") {
            Some("child")
        } else {
            // (animations, events; every other part kind plays on clients only. TFTChronoModuleScale decides nothing:
            // it scales only what is drawn, and a unit's capsule is 55 at every star level and after every growth.)
            None
        };
        let anim = o.cls == n!("TFTChronoModuleAnimation");
        let mut m = Module {
            obj: o.clone(),
            cls: o.cls,
            event,
            phase,
            play: num(&play, "RelativeOffset", 0.0),
            // (an AnchorType 0 stop is no marker point: its phase-relative offset is the play point's: Program::all_parts)
            stop: if fixed.is_some() { num(&play, "RelativeOffset", 0.0) } else { num(&stop, "RelativeOffset", 0.0) },
            anim,
            length: 0.0,
            threshold: None,
            events: Vec::new(),
            loop_: false,
            order: match o.get_n(crate::n!("Track")) {
                Value::Obj(t) if t.path.is_some() => tracks.iter().position(|x| *x == t.path).map_or(-1, |i| i as i64),
                _ => -1,
            },
            eval_order: num(&Value::Obj(o.clone()), "EvaluationOrder", 0.0) as i64,
            reentry: num(&Value::Obj(o.clone()), "ReentryBehavior", 0.0) as i64 == 1,
            server,
            kind,
            stop_phase,
            fixed,
            stops_last: num(&stop, "AnchorType", 1.0) as i64 == 2,
            conds: o
                .get_n(crate::n!("Conditions"))
                .get(crate::n!("Bindings"))
                .items()
                .iter()
                .filter_map(|b| match b.get(crate::n!("Condition")) {
                    Value::Obj(c) => Some((c, b.get(crate::n!("bDesiredResult")).truthy())),
                    _ => None,
                })
                .collect(),
            tick_check: o.get_n(crate::n!("CheckConditionOnTick")).truthy(),
            prephase: o.get_n(crate::n!("bPlayPrePhaseEnd")).truthy(),
            rank: table_rank(o),
            track: match o.get_n(crate::n!("Track")) {
                Value::Obj(t) => t.path,
                _ => None,
            },
            // a TFTChronoModuleMultiTriggerEvent fires its MultiTriggerEventName NumTriggers times over its window as
            // part event begins (Player::multi_fire); its own EventName is None (Nidalee's 3-star ally missiles: 3 x
            // "LaunchFlower")
            multi: if o.cls == n!("TFTChronoModuleMultiTriggerEvent") {
                Some((vname(&o.get_n(crate::n!("MultiTriggerEventName"))), num(&Value::Obj(o.clone()), "NumTriggers", 0.0) as i32))
            } else {
                None
            },
        };
        if anim {
            let ov = Value::Obj(o.clone());
            m.length = num(&ov, "EndTime", 0.0) as f32 - num(&ov, "StartTime", 0.0) as f32;
            m.threshold = if o.get_n(crate::n!("bUseRateScalingThreshold")).truthy() { Some(num(&ov, "PlayRateScalingThreshold", 0.0) as f32) } else { None };
            m.loop_ = o.get_n(crate::n!("DefaultData")).get(crate::n!("Loop")).truthy();
            m.events = o.get_n(crate::n!("EventsToFire")).items().iter().map(|e| (vname(&e.get(crate::n!("EventName"))), num(e, "EventStartTime", 0.0) as f32)).collect();
        }
        m
    }
}

/// The program of a ChronoDef (kept on the image's object).
pub fn program(cd: &ObjRef) -> Rc<Program> {
    if let Some(p) = cd.n.borrow().as_ext().and_then(ext_as::<Program>) {
        return p;
    }
    let p = Rc::new(Program::new(cd));
    *cd.n.borrow_mut() = Value::Ext(p.clone());
    p
}

/// A part of one playing timeline: what its module object keeps from its first start to the timeline's end. Whether it
/// plays or waits is the player's lists' (Player::active, Player::waiting).
pub struct ModState {
    pub m: Rc<Module>,
    pub chain: Rc<[Rc<Group>]>,
    /// its PlayTime / StopTime (Part)
    pub play: f32,
    pub stop: f32,
    /// an animation part's own clock (a float): Player::anim_clock_at, Player::tick_anim
    pub clock: Cell<f32>,
    /// a GameplayTag part: the actor its tags went on
    pub applied: RefCell<Option<ObjRef>>,
    /// a PhaseGate part: its gate on the phase that played it (released at its stop)
    pub gate: RefCell<Option<Rc<Cell<bool>>>>,
    /// a multi-trigger part: the triggers fired so far
    pub triggers: Cell<i32>,
}

/// A Play the player was asked for: its flow entry, start offset, loop count and whether a seek asked for it.
#[derive(Clone, Copy, Debug)]
pub struct AskedPlay {
    flow: i64,
    start: f32,
    loops: i64,
    from_seek: bool,
}

pub type ChronoListener =Rc<dyn Fn(&World, &'static str, Name, &ObjRef)>;
pub type NameCb = Box<dyn Fn(&World, Name)>;

/// How long, in seconds, after its stop time a stopping instance waits for its finishing parts.
pub const CHRONO_MAX_STOPPED: f32 = 10.0;

/// Is a stopping instance past its cap: a stop time written (> 0) and now > it + CHRONO_MAX_STOPPED. An instance with
/// no stop time written waits for its parts alone.
pub fn stop_capped(stop_time: Option<f64>, now: f64) -> bool {
    stop_time.is_some_and(|t| t > 0.0 && now > t + CHRONO_MAX_STOPPED as f64)
}

/// One playing timeline.
pub struct Player {
    /// an id never reused in the process: what a facing part's move is keyed by (natives_tft face / release_facing),
    /// where the player's address could be a dead player's
    pub uid: usize,
    pub cd: ObjRef,
    pub prog: Rc<Program>,
    pub source: Value,
    pub target: RefCell<Value>,
    /// the player's play rate: what the step multiplies the clock's dt by and what an animation part divides its used
    /// time by. Set from `speed` only when the player is made and at the start of each playing step, never in the
    /// middle of a step.
    pub rate: Cell<f64>,
    /// the instance's Speed: what SetSpeed / SetDuration write; the player takes it at its next update (Player::step)
    pub speed: Cell<f64>,
    pub on_begin: Option<NameCb>,
    pub on_end: Option<NameCb>,
    pub on_stopped: Option<Box<dyn Fn(&World)>>,
    /// the instance's tags: what AddTags, RemoveTags and the mirror task write
    pub tags: RefCell<Vec<Name>>,
    /// the player's own copy of them, which the tag conditions read: made anew only at the start of each step, never
    /// inside one
    pub seen_tags: RefCell<Vec<Name>>,
    pub playing: Cell<bool>,
    pub ticking: Cell<bool>,
    pub late_born: Cell<i64>,
    /// the frame it was started in during the timeline pass, else -1 (Ticker::pass_born)
    pub pass_born: Cell<i64>,
    pub flow_at: Cell<usize>,
    pub loops_here: Cell<i64>,
    /// how many times the player was asked to play: once at the set-up, once more for each seek
    pub plays: Cell<i64>,
    /// when each group's condition was last asked for a pick (Player::asked_anew), by the group
    asked: RefCell<HashMap<usize, (i64, i64)>>,
    /// the pick a group's condition keeps: a TFTRandomGroupCondition's Tracks index, a TFTFirstActiveGroupCondition's child
    picks: RefCell<HashMap<usize, usize>>,
    pub loop_count: Cell<i64>,
    pub age: Cell<f64>,
    /// its parts, by their place in Program::parts
    pub parts: Vec<Rc<ModState>>,
    /// the sequencer's Active list: the parts playing, by EvaluationOrder, equal ones in the order they started
    pub active: RefCell<Vec<Rc<ModState>>>,
    /// its waiting list: CheckConditionOnTick parts whose conditions fail; each is started again after every walk
    pub waiting: RefCell<Vec<Rc<ModState>>>,
    /// the sequencer's place in its event list
    cursor: Cell<usize>,
    /// the phase it is in and the phase whose end was told, by index in the def's Phases; -1 none
    cur: Cell<i64>,
    told: Cell<i64>,
    /// the phase it paused at behind a passed gate (-1 none), and that a gate passed: it walks nothing more until a
    /// go-to
    pause: Cell<i64>,
    gate_passed: Cell<bool>,
    /// it is inside its own tick or scrub: a Play asked now waits for its end, and asks the walk to stop
    atomic: Cell<bool>,
    interrupt: Cell<bool>,
    /// a held stop's mode: no part starts or is stopped by the walk any more
    stopping: Cell<bool>,
    /// the player went past its last flow entry
    finished: Cell<bool>,
    /// the phases held by a gate as the player sees them: the gates taken over at the start of each step, so one added
    /// or opened inside a step changes nothing in that step
    seen_gates: RefCell<Vec<Name>>,
    /// a stop held at the flow's natural end: the instance stays in its playing state meanwhile
    held_at_end: Cell<bool>,
    pub location: Cell<Option<(f64, f64)>>,
    /// SetTargetLocation's place: the timeline's place (its TFTChronoActor) takes it at the instance's next update
    /// (Player::tell_location)
    pub new_location: Cell<Option<[f64; 3]>>,
    /// SeekPhase(Phase, Offset) of its task: (the phase, the offset, the clock's time of the request). A later request
    /// before the update overwrites it. Taken by the instance update (Player::tick).
    pub pending_seek: RefCell<Option<(Name, f32, f64)>>,
    /// A Play the player was asked for (Player::play): run at once, or, asked while its sequencer walks its events (by
    /// a SeekToPhase part), only stored, with an interrupt asked: the walk still runs the events within 1e-4 of its
    /// position, stops at the first later one, and the stored Play runs after the tick.
    asked_play: Cell<Option<AskedPlay>>,
    /// its parts are being told that its TFTChronoActor moved (Player::tell_location)
    pub relocating: Cell<bool>,
    /// the place a timeline started at a place throws from (natives_tft module_projectile)
    pub source_location: Cell<Option<(f64, f64)>>,
    /// its places stand (PlaceActors): from its set-up to its end
    placed: Cell<bool>,
    /// ... and that place's rotation (its TFTChronoActor's yaw and pitch, degrees: SourceRotation)
    pub source_yaw: Cell<f64>,
    pub source_pitch: Cell<f64>,
    /// the TargetRotation's yaw of a play at a place, in degrees (its TFTChronoActor's: PlaceActors)
    pub location_yaw: Cell<f64>,
    /// the heights of SourceLocation and TargetLocation when given (a flight's drop: module_projectile)
    pub source_z: Cell<Option<f64>>,
    pub location_z: Cell<Option<f64>>,
    pub listeners: RefCell<Vec<ChronoListener>>,
    pub stopped_told: Cell<bool>,
    /// its instance's stop time was set (e.g. by its ability's dormant step): it stops at its next update
    pub stop_requested: Cell<bool>,
    /// the instance's stop time, written by a requested stop (StopChrono): a lingering instance is finished
    /// CHRONO_MAX_STOPPED after it
    pub stop_time: Cell<Option<f64>>,
    /// its instance's destroy time was set (when its TFTAbilityTask_PlayChrono is destroyed): at its next update, after
    /// the step, the instance is destroyed at once, with every flight, persisting ones too
    pub destroy_requested: Cell<bool>,
    /// the clock time of its last update: each update steps by max(0, now - last)
    pub last: Cell<f64>,
    /// the sequencer's age (a float): its position on the axis of all phases end to end; the phase's elapsed time is
    /// kept apart (age)
    pub seq: Cell<f64>,
    /// its maximum duration (set by an effect component's executed and stack-change plays) and the time of its first
    /// update
    pub max_duration: Cell<Option<f32>>,
    pub started_at: Cell<f64>,
    pub begun: Cell<bool>,
    /// what each projectile part has made (by the part): its flights, which it keeps through its own stops, its phases
    /// and its loops
    pub made: RefCell<HashMap<usize, Vec<ObjRef>>>,
    /// every flight its projectile parts have made that may still live, with its part's bPersist
    pub flights: RefCell<Vec<(bool, ObjRef)>>,
    /// stopped but held by a persisting projectile part's flights
    pub lingering: Cell<bool>,
    /// told when a lingering instance is destroyed (the PlayChrono task's end)
    pub on_finished: RefCell<Option<Box<dyn Fn(&World)>>>,
    /// inside the stop's reset, telling the stop: the instance is destroyed (the task's end) only after the reset's
    /// cancels, so the task still hears what they tell
    pub in_reset: Cell<bool>,
    /// an area fixed to a unit, per part (natives_tft module_projectile)
    pub kept: RefCell<HashMap<usize, ObjRef>>,
    /// (phase name, its body has arrived): a phase held open by a moving body (see `held`)
    pub gates: RefCell<Vec<(Name, Rc<Cell<bool>>)>>,
    /// the loop count each projectile part last threw at, by the part's address
    pub last_spawned: RefCell<HashMap<usize, i64>>,
    /// each part's target-changed handler by its part: a movement part's move (natives_tft.rs module_movement), a
    /// projectile part's missiles in flight (module_projectile). SetTargetActor only writes the target; the timeline's
    /// next update, before its tick, compares it with `ref_target` and, when they differ, tells the parts in its Active
    /// list only: a part already stopped is not told (Player::tell_target)
    pub retarget: RefCell<Vec<(Rc<Module>, Rc<dyn Fn(&World, &Value)>)>>,
    /// the sequencer's reference 2 (the target its parts last took)
    pub ref_target: RefCell<Value>,
    /// each movement part's move cancel by its part (natives_tft.rs module_movement), run at the part's stop (the move
    /// cancelled unless bPersistLocation) and at the timeline's stop (every part's move cancelled); the bool says the
    /// whole timeline stopped
    pub moves: RefCell<Vec<(Rc<Module>, Rc<dyn Fn(&World, bool)>)>>,
    /// each movement part's move by its part: the moved actor and the request's id. Set by the part's request, cleared
    /// only by the part's cancel (its stop when it does not persist, and the timeline's stop). While it holds a live
    /// actor the part's play does nothing
    pub move_handles: RefCell<HashMap<usize, (ObjRef, u64)>>,
    /// the timeline's parameters (scalars; a bool as 0 / 1): its ChronoParameterDefComponent's defaults, then the
    /// script's Set*Parameter (TFTAbilityTask_PlayChrono); read by its parts' ParameterBindings (bound below)
    pub params: RefCell<HashMap<Name, f64>>,
    /// the timelines its parts have playing, by their handles
    pub children: RefCell<Vec<(Rc<Module>, i64)>>,
    /// the StartTime it was played with, where one was given
    pub given_start: Cell<Option<f64>>,
    /// told at its set-up
    pub on_set_up: RefCell<Option<Box<dyn Fn()>>>,
    /// the actors its spawn parts have made, by the reference each fills
    pub spawned: RefCell<Vec<(i64, ObjRef)>>,
    /// vector parameters (SetVectorParameter): (X, Y, Z)
    pub vparams: RefCell<HashMap<Name, (f64, f64, f64)>>,
}

/// Unreal's SetActorLocationAndRotation: the actor moves by the way from where it stands to the place asked for, so it
/// can come to stand a last bit beside it.
pub fn moved_by_difference(from: [f64; 3], to: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| from[i] + (to[i] - from[i]))
}

/// The TFTChronoActors at rest, each where it stood last: a play at a place takes the one given back last and moves it
/// by the difference, unless it stands there already, no axis more than 1e-4 off and turned the same way; with none at
/// rest a new one is made at the very place. One list for all boards: what stood last in a far arena leaves its last
/// bits on the next place, and a unit that leaps there comes to rest beside its hex's centre by them, nearer or farther
/// than another at the same hex distance.
#[derive(Default)]
pub struct PlaceActors(RefCell<Vec<([f64; 3], f64)>>);

/// It keeps no more
const PLACES_KEPT: usize = 64;

impl PlaceActors {
    fn take(&self, to: [f64; 3], yaw: f64) -> [f64; 3] {
        let Some((from, turn)) = self.0.borrow_mut().pop() else { return to };
        let at = moved_by_difference(from, to);
        let step = 1e-4f32 as f64;
        let stands = [0, 1, 2].iter().all(|&i| (at[i] - from[i]).abs() <= step) && crate::world::same_turn(yaw, turn, step);
        if stands { from } else { at }
    }

    fn give_back(&self, at: [f64; 3], yaw: f64) {
        let mut l = self.0.borrow_mut();
        if l.len() < PLACES_KEPT {
            l.push((at, yaw));
        }
    }
}

impl Player {
    /// FC_CHRONO (and FC_CHRONO_UNIT) trace this timeline
    fn traced(&self) -> bool {
        chrono_traced(&self.cd) && chrono_unit_ok(&self.source)
    }
}

pub struct PlayerTicker(pub Rc<Player>);
impl Ticker for PlayerTicker {
    fn ticking(&self) -> bool {
        self.0.ticking.get()
    }
    fn late(&self) -> bool {
        true
    }
    fn born(&self) -> i64 {
        self.0.late_born.get()
    }
    fn pass_born(&self) -> i64 {
        self.0.pass_born.get()
    }
    /// The actor whose TFTChronoComponent holds it: the play task's Source Actor; a unit by its key, any other actor
    /// (an area, a spawned actor) by its own name, as each actor has its own component and slot.
    fn owner(&self) -> Option<Name> {
        self.0.source.as_obj().map(|o| crate::asc::asc_of(o).map_or(o.name, |s| s.owner_key()))
    }
    fn label(&self) -> String {
        format!("{} source {:?}", self.0.cd.name.as_str(), self.0.source.as_obj().map(|o| o.name.as_str().to_string()))
    }
    fn tick(&self, w: &World, dt: f64) {
        self.0.tick(w, dt)
    }
    fn component_ends(&self, w: &World) {
        self.0.destroy_now(w)
    }
}

impl Player {
    #[allow(clippy::too_many_arguments)]
    pub fn new(cd: &ObjRef, source: Value, target: Value, speed: f64, on_begin: Option<NameCb>, on_end: Option<NameCb>, on_stopped: Option<Box<dyn Fn(&World)>>) -> Rc<Player> {
        static NEXT_UID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        let prog = program(cd);
        Rc::new(Player {
            uid: NEXT_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            cd: cd.clone(),
            params: RefCell::new(prog.declared.scalars.clone()),
            children: RefCell::new(Vec::new()),
            given_start: Cell::new(None),
            on_set_up: RefCell::new(None),
            spawned: RefCell::new(Vec::new()),
            vparams: RefCell::new(prog.declared.vectors.clone()),
            parts: prog
                .parts
                .iter()
                .map(|p| {
                    Rc::new(ModState { m: p.m.clone(), chain: p.chain.clone(), play: p.play, stop: p.stop, clock: Cell::new(0.0), applied: RefCell::new(None), gate: RefCell::new(None), triggers: Cell::new(0) })
                })
                .collect(),
            prog,
            source,
            ref_target: RefCell::new(target.clone()),
            moves: RefCell::new(Vec::new()),
            move_handles: RefCell::new(HashMap::default()),
            target: RefCell::new(target),
            rate: Cell::new(if speed > 0.0 { speed } else { 1.0 }),
            speed: Cell::new(if speed > 0.0 { speed } else { 1.0 }),
            on_begin,
            on_end,
            on_stopped,
            tags: RefCell::new(Vec::new()),
            seen_tags: RefCell::new(Vec::new()),
            playing: Cell::new(false),
            ticking: Cell::new(false),
            late_born: Cell::new(0),
            pass_born: Cell::new(-1),
            flow_at: Cell::new(0),
            loops_here: Cell::new(0),
            plays: Cell::new(0),
            asked: RefCell::new(HashMap::default()),
            picks: RefCell::new(HashMap::default()),
            loop_count: Cell::new(0),
            age: Cell::new(0.0),
            active: RefCell::new(Vec::new()),
            waiting: RefCell::new(Vec::new()),
            cursor: Cell::new(0),
            cur: Cell::new(-1),
            told: Cell::new(-1),
            pause: Cell::new(-1),
            gate_passed: Cell::new(false),
            atomic: Cell::new(false),
            interrupt: Cell::new(false),
            stopping: Cell::new(false),
            finished: Cell::new(false),
            seen_gates: RefCell::new(Vec::new()),
            held_at_end: Cell::new(false),
            location: Cell::new(None),
            new_location: Cell::new(None),
            pending_seek: RefCell::new(None),
            asked_play: Cell::new(None),
            relocating: Cell::new(false),
            source_location: Cell::new(None),
            placed: Cell::new(false),
            source_yaw: Cell::new(0.0),
            source_pitch: Cell::new(0.0),
            location_yaw: Cell::new(0.0),
            source_z: Cell::new(None),
            location_z: Cell::new(None),
            listeners: RefCell::new(Vec::new()),
            stopped_told: Cell::new(false),
            stop_requested: Cell::new(false),
            stop_time: Cell::new(None),
            destroy_requested: Cell::new(false),
            last: Cell::new(0.0),
            seq: Cell::new(0.0),
            max_duration: Cell::new(None),
            started_at: Cell::new(0.0),
            begun: Cell::new(false),
            made: RefCell::new(HashMap::default()),
            flights: RefCell::new(Vec::new()),
            lingering: Cell::new(false),
            on_finished: RefCell::new(None),
            in_reset: Cell::new(false),
            kept: RefCell::new(HashMap::default()),
            gates: RefCell::new(Vec::new()),
            last_spawned: RefCell::new(HashMap::default()),
            retarget: RefCell::new(Vec::new()),
        })
    }

    /// A part's property as its ParameterBindings make it (operation 0 Set, 1 Add, 2 Multiply): each binding of that
    /// PropertyPath applied in the list's order to the property's own value, from the timeline's parameter (its default
    /// when the script set none). A parameter the def does not declare binds nothing, whatever the script sets
    /// (CD_Kayle19_SwordGoesUp multiplies its MoveSpeed by an undeclared AttackSpeedScalar: her swords keep the mode's
    /// own speed).
    pub fn bound(&self, part: &ObjRef, path: &str, base: f64) -> f64 {
        let mut v = base;
        for b in part.get_n(crate::n!("ParameterBindings")).items() {
            let p = match b.get(crate::n!("PropertyPath")) {
                Value::Str(s) => s,
                _ => continue,
            };
            if p.as_str() != path {
                continue;
            }
            let name = match b.get(crate::n!("ParameterName")) {
                Value::Str(s) => s,
                _ => continue,
            };
            if !self.prog.declared.scalars.contains_key(&name) {
                continue;
            }
            let Some(x) = self.params.borrow().get(&name).copied() else { continue };
            v = match b.get(crate::n!("Operation")).i() {
                1 => v + x,
                2 => v * x,
                _ => x,
            };
        }
        v
    }

    /// A part's vector property through its parameter bindings, as bound() for scalars.
    pub fn bound_vec(&self, part: &ObjRef, path: &str, base: (f64, f64, f64)) -> (f64, f64, f64) {
        let mut v = base;
        for b in part.get_n(crate::n!("ParameterBindings")).items() {
            if !matches!(b.get(crate::n!("PropertyPath")), Value::Str(s) if s.as_str() == path) {
                continue;
            }
            let Value::Str(name) = b.get(crate::n!("ParameterName")) else { continue };
            if !self.prog.declared.vectors.contains_key(&name) {
                continue;
            }
            if let Some(x) = self.vparams.borrow().get(&name).copied() {
                v = match b.get(crate::n!("Operation")).i() {
                    1 => (v.0 + x.0, v.1 + x.1, v.2 + x.2),
                    2 => (v.0 * x.0, v.1 * x.1, v.2 * x.2),
                    _ => x,
                };
            }
        }
        v
    }

    // ---- start, stop
    pub fn start(self: &Rc<Self>, w: &World) {
        if self.prog.flow.is_empty() {
            self.stop(w, true);
            return;
        }
        self.playing.set(true);
        self.begun.set(false);
        self.ticking.set(true);
        // Born before or during the timeline pass: it plays in that pass (movement runs before the timelines, so one
        // started on a projectile hit or step completion is already registered when the timelines run); one started
        // after the pass (timers, unit steps) first plays on the next frame.
        self.late_born.set(if w.before_timelines.get() || w.in_timelines.get() { w.frame.get() - 1 } else { w.frame.get() });
        self.pass_born.set(if w.in_timelines.get() { w.frame.get() } else { -1 });
        // the classes a playing timeline runs on
        for c in ["TFTChronoPlayer", "TFTChronoSequencer", "TFTChronoComponent", "TFTChronoSubsystem"] {
            crate::vm::note_live("timeline runtime", c);
        }
        let t = PlayerTicker(self.clone());
        // its unit's component joins the Chrono list (World::tick)
        if let Some(k) = t.owner() {
            w.chrono_register(k);
        }
        if w.in_timelines.get() && crate::env_once!("FE_DEFER").is_some() {
            eprintln!("START {:.3} {} on {:?} during {:?}", w.now.get(), self.cd.name.as_str(), t.owner().map(|k| k.as_str().to_string()), w.chrono_cur.get().map(|k| k.as_str().to_string()));
        }
        w.add_ticker(Rc::new(t));
    }

    /// The timeline stopped from outside its update (`tell`: its OnChronoStopped too).
    pub fn stop(&self, w: &World, tell: bool) {
        self.end(w, false, true, tell);
    }

    /// The player's stop. The flow's natural end calls it not interrupted, the stopping step interrupted, the
    /// instance's destruction `forced`: nothing holds that one.
    ///
    /// Held: when not forced it asks whether a part delays it (only a persisting projectile part with a live flight:
    /// holds_flights). Then the stop is told now, once (the PlayChrono task's OnChronoStopped), and the timeline goes
    /// into its stopping mode: every Active part is stopped, interrupted, in the list's order (event ends told, tags
    /// and facings let go, the moves that do not persist cancelled); the reset waits. The stopping step asks the stop
    /// again at each update (tick_body), still comparing the target, so a SetTargetActor reaches the flights in the air
    /// (Ezreal's second shot goes to a new target when the first dies).
    ///
    /// Else the reset: every Active part is stopped in the list's order, both lists are emptied and the current phase's
    /// end is told unless it was told at its gate: heard as OnEventEnd(phase) at every requested stop and at a natural
    /// end taken short of the gate; then the stop is told; only then every movement part's move is cancelled, whether
    /// it persists or not. So a move whose part is no longer playing (or persists) still runs while OnChronoStopped's
    /// script plays: Akali's End Spell resets her to her hex under her running return and she faces from the return's
    /// place. In the same update the instance is destroyed (destroy_parts).
    fn end(&self, w: &World, forced: bool, interrupted: bool, tell: bool) {
        if !self.playing.get() && !self.lingering.get() && self.stopped_told.get() {
            return;
        }
        let held = !forced && self.holds_flights();
        if self.traced() {
            eprintln!("CHRONO {:.6} {} stop age {:.4} held {held} forced {forced} interrupted {interrupted} in_timelines {}", w.now.get(), self.cd.name.as_str(), self.seq.get(), w.in_timelines.get());
        }
        self.playing.set(false);
        self.finished.set(false);
        self.stop_children(w, None);
        if held {
            self.lingering.set(true);
            self.held_at_end.set(!interrupted);
            self.ticking.set(true);
            if tell && !self.stopping.get() {
                self.tell_stopped(w);
            }
            self.stopping.set(true);
            self.stop_active(w, 1, true);
            return;
        }
        self.ticking.set(false);
        self.in_reset.set(true);
        self.stop_active(w, forced as u8, interrupted);
        self.active.borrow_mut().clear();
        self.waiting.borrow_mut().clear();
        let (cur, told) = (self.cur.replace(-1), self.told.replace(-1));
        self.pause.set(-1);
        self.gate_passed.set(false);
        if cur != -1 && cur != told {
            self.tell_end(w, self.prog.phases[cur as usize]);
        }
        if tell {
            self.tell_stopped(w);
        }
        // (one module after the other in the sequencer's list, a group's own before its children's, whichever was asked
        // first: the moves that persist lie one over the other, and what shows for the moment between two cancels moves
        // the root: Yasuo's way back to his hex goes before his place beside the victim, so for a moment he stands
        // there again)
        let place = |m: &Rc<Module>| self.parts.iter().position(|p| Rc::ptr_eq(&p.m, m)).unwrap_or(usize::MAX);
        let mut cancel: Vec<_> = self.moves.borrow().iter().map(|(m, f)| (place(m), f.clone())).collect();
        cancel.sort_by_key(|x| x.0);
        for (_, f) in cancel {
            f(w, true);
        }
        self.last_spawned.borrow_mut().clear();
        self.in_reset.set(false);
        self.lingering.set(false);
        self.destroy_parts(w);
        self.leave_places(w);
        // the instance is destroyed in this update: the task told the stop ends now
        let f = self.on_finished.borrow_mut().take();
        if let Some(f) = f {
            f(w);
        }
    }

    /// The stop as its hearer takes it: once.
    fn tell_stopped(&self, w: &World) {
        if self.stopped_told.replace(true) {
            return;
        }
        if let Some(f) = &self.on_stopped {
            f(w);
        }
    }

    fn tell_begin(&self, w: &World, name: Name) {
        if self.traced() {
            eprintln!("CHRONOEV {:.6} {} +{} seq {:.6}", w.now.get(), self.cd.name.as_str(), name, self.seq.get());
        }
        if let Some(f) = &self.on_begin {
            f(w, name);
        }
    }

    fn tell_end(&self, w: &World, name: Name) {
        if self.traced() {
            eprintln!("CHRONOEV {:.6} {} -{} seq {:.6}", w.now.get(), self.cd.name.as_str(), name, self.seq.get());
        }
        if let Some(f) = &self.on_end {
            f(w, name);
        }
    }

    /// Every part of the Active list, as it stands now, is stopped.
    fn stop_active(&self, w: &World, transition: u8, interrupted: bool) {
        let active: Vec<Rc<ModState>> = self.active.borrow().clone();
        for st in active {
            self.stop_module(w, &st, transition, interrupted);
        }
    }

    /// A persisting projectile part with a flight still in the air: every part is asked, playing now or not. The list
    /// is the part's own: a flight of an earlier phase or loop holds the timeline as well.
    pub fn holds_flights(&self) -> bool {
        self.flights.borrow().iter().any(|(persist, p)| *persist && in_flight(p))
    }

    /// The instance's end takes its flights: every flight each projectile part made that still lives, whether the part
    /// persists, plays, or stopped long ago, with no OnArrived / OnStopped / OnDestroy. The stops before it destroy a
    /// part's flights only when interrupted: a requested stop, a scrub, a failed tick condition; not a part's own stop
    /// time nor the flow's natural end. So no flight outlives its timeline: bPersist only holds the timeline open until
    /// its flights are over. A GameplayTag part takes its tags off and a gate still held opens, whether the part plays
    /// or not.
    fn destroy_parts(&self, w: &World) {
        let all: Vec<(bool, ObjRef)> = std::mem::take(&mut *self.flights.borrow_mut());
        self.made.borrow_mut().clear();
        for (_, p) in all {
            destroy_flight(w, &p);
        }
        for st in &self.parts {
            self.let_go(w, st);
        }
    }

    /// The timeline's target against `ref_target` (in its update, before the tick): when they differ the reference is
    /// set and the parts playing now (the Active list) run their target-changed handlers with the new target.
    pub fn tell_target(&self, w: &World) {
        let now = self.target.borrow().clone();
        let same = match (now.as_obj(), self.ref_target.borrow().as_obj()) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        *self.ref_target.borrow_mut() = now.clone();
        self.tell_active(w, &now);
    }

    /// The target-changed handlers of the parts in the Active list. While `relocating`: the timeline's TFTChronoActor
    /// (its place) moved.
    fn tell_active(&self, w: &World, now: &Value) {
        // the Active list holds a persisting projectile part past its stop point while its missiles fly (delays_stop):
        // its handler gives the new target to the missiles in flight
        let active: Vec<Rc<ModState>> = self.active.borrow().clone();
        for st in active {
            let tell: Vec<_> = self.retarget.borrow().iter().filter(|(m, _)| Rc::ptr_eq(&st.m, m)).map(|(_, f)| f.clone()).collect();
            for f in tell {
                f(w, now);
            }
        }
    }

    /// The height above the board of the place it was started at or sent to (its target's TFTChronoActor); 0 without one.
    pub fn place_height(&self) -> f64 {
        self.location_z.get().map_or(0.0, |z| z - crate::natives_board::BOARD_Z)
    }

    /// The set-up takes the play's places, the source's first; its end gives them back, the target's first.
    fn take_places(&self, w: &World) {
        if self.placed.replace(true) {
            return;
        }
        let places = w.part::<PlaceActors>("timeline place actors");
        for (at, z, yaw) in [(&self.source_location, &self.source_z, &self.source_yaw), (&self.location, &self.location_z, &self.location_yaw)] {
            if let Some(p) = at.get() {
                let [x, y, h] = places.take([p.0, p.1, z.get().unwrap_or(0.0)], yaw.get());
                at.set(Some((x, y)));
                z.set(z.get().map(|_| h));
            }
        }
    }

    fn leave_places(&self, w: &World) {
        if !self.placed.replace(false) {
            return;
        }
        let places = w.part::<PlaceActors>("timeline place actors");
        for (at, z, yaw) in [(&self.location, &self.location_z, &self.location_yaw), (&self.source_location, &self.source_z, &self.source_yaw)] {
            if let Some(p) = at.get() {
                places.give_back([p.0, p.1, z.get().unwrap_or(0.0)], yaw.get());
            }
        }
    }

    /// When the stored place (SetTargetLocation's) is more than 1e-4 from the timeline's place, that place is moved
    /// there and the parts hear of it. A flight following it reads it from its next move update (ProjectileN::follows);
    /// a movement part aimed at it asks a new move (its retarget hook given Value::None).
    pub fn tell_location(&self, w: &World) {
        let Some([x, y, z]) = self.new_location.take() else { return };
        // (compared axis by axis)
        let moved = match self.location.get() {
            Some(o) => (x - o.0).abs() > 1e-4 || (y - o.1).abs() > 1e-4 || self.location_z.get().is_some_and(|o| (z - o).abs() > 1e-4),
            None => true,
        };
        if moved {
            // (by the difference)
            let [x, y, z] = match self.location.get() {
                Some(o) => moved_by_difference([o.0, o.1, self.location_z.get().unwrap_or(z)], [x, y, z]),
                None => [x, y, z],
            };
            self.location.set(Some((x, y)));
            self.location_z.set(Some(z));
            self.relocating.set(true);
            self.tell_active(w, &Value::None);
            self.relocating.set(false);
        }
    }

    /// The flow entry's phase (its last one's, past the flow's end).
    pub fn phase_name(&self) -> Name {
        self.prog.flow[self.flow_at.get().min(self.prog.flow.len() - 1)].0
    }

    pub fn duration(&self) -> f64 {
        self.prog.phase_len(&self.phase_name())
    }

    /// The timeline's phases, each played once, last d seconds of game time together: the speed is the float sum of the
    /// phases' lengths over d, a float.
    pub fn set_duration(&self, d: f64) {
        let total = self.prog.flow.iter().fold(0.0f32, |t, (name, _)| t + self.prog.phase_len(name) as f32);
        if d > 0.0 && total > 0.0 {
            self.set_speed((total / d as f32) as f64);
        }
    }

    /// SetSpeed. The play rate takes it when the player is made and at the start of each playing step: a SetDuration
    /// heard inside a step (GA_AutoAttack's at the "Default" begin of each loop and at each launch) changes nothing in
    /// that step.
    pub fn set_speed(&self, s: f64) {
        self.speed.set(s);
        if !self.begun.get() {
            self.rate.set(s);
        }
    }

    // ---- which modules play in this loop
    fn passes(&self, w: &World, g: &Group) -> bool {
        !g.muted && self.filter_passes(w, g)
    }

    /// A group's Filter alone, asked with no part (a sequence condition then passes).
    fn filter_passes(&self, w: &World, g: &Group) -> bool {
        g.conditions.iter().all(|(cond, want)| self.condition(w, cond) == *want)
    }

    /// Whether a group's picking condition takes a new pick now: when the value plays x 10000 + loop count is another
    /// one than at its last question, at most once in one frame: a second loop inside a frame keeps the pick. A new
    /// flow entry is no new value by itself: its loop 0 keeps the pick of the last entry's.
    fn asked_anew(&self, w: &World, group: usize) -> bool {
        let (value, frame) = (self.plays.get() * 10000 + self.loops_here.get(), w.frame.get());
        let mut asked = self.asked.borrow_mut();
        match asked.get_mut(&group) {
            None => {
                asked.insert(group, (value, frame));
                true
            }
            Some(last) if last.0 != value => {
                last.0 = value;
                let anew = last.1 != frame;
                last.1 = frame;
                anew
            }
            Some(_) => false,
        }
    }

    /// A TFTFirstActiveGroupCondition's pick: asked by the first part of the group that would start, and kept: the
    /// first child, in the order of the group's Children, whose Filter passes; none passing leaves the pick as it was.
    fn first_active_pick(&self, w: &World, g: &Group) -> Option<usize> {
        let key = Rc::as_ptr(&g.obj) as usize;
        if self.asked_anew(w, key) {
            if let Some(i) = g.children.iter().position(|c| self.filter_passes(w, c)) {
                self.picks.borrow_mut().insert(key, i);
            }
        }
        self.picks.borrow().get(&key).copied()
    }

    fn condition(&self, w: &World, cond: &ObjRef) -> bool {
        if cond.cls == n!("TFTChronoTagCondition") {
            let m = cond.get_n(crate::n!("TagCondition"));
            let req = T::names(&m.get(crate::n!("RequiredTags")));
            if req.is_empty() {
                return true;
            }
            let tags = self.seen_tags.borrow();
            if num(&m, "MatchType", 0.0) as i64 == 1 {
                return req.iter().any(|t| T::has(&tags, *t, false));
            }
            return req.iter().all(|t| T::has(&tags, *t, false));
        }
        if cond.cls == n!("TFTProbabilityCondition") || cond.cls == n!("TFTRandomGroupCondition") {
            return false;
        }
        if cond.cls == n!("TFTOwnerRelationshipCondition") {
            // the timeline's owner as the local viewer sees it (AllowedRelationshipsMask): only sounds and looks hang
            // on it (the death fade's friendly/enemy sound and sparks, star-up ceremonies, shop and carousel effects);
            // a simulation has no viewer
            return false;
        }
        // Conditions on who looks on, answered without a local player. The portal a player sees and hears: yes, no
        // local view stands against it. The shape of the screen and the local player's own: no. TFTCooldownCondition
        // (so often in so many seconds) stands on no part the server plays.
        if [n!("TFTPortalVisibilityCondition"), n!("TFTPortalAudioCondition")].contains(&cond.cls) {
            return true;
        }
        if [n!("TFTLocallyOwnedCondition"), n!("TFTViewFormFactorCondition"), n!("TFTCooldownCondition")].contains(&cond.cls) {
            return false;
        }
        if cond.cls == n!("TFTChronoActorTagCondition") {
            // The tags of the reference's actor; a reference that names no actor: false; an actor without an ability
            // system (a grid slot, a timeline's place) is judged as one without tags: only a required tag fails on it.
            // One back in its pool is asked like any other. The TagQuery is not asked.
            let req = cond.get_n(crate::n!("TagCondition"));
            let (need, without) = (T::names(&req.get(crate::n!("RequireTags"))), T::names(&req.get(crate::n!("IgnoreTags"))));
            let r = num(&Value::Obj(cond.clone()), "Reference", 1.0) as i64;
            let Value::Obj(who) = self.reference(r) else { return self.is_place(r) && need.is_empty() };
            let Some(asc) = who.ext_ref().and_then(|e| e.actor().map(|a| a.asc.clone())) else { return need.is_empty() };
            return (need.is_empty() || asc.tags.has_all(&need)) && !(!without.is_empty() && asc.tags.has_any(&without));
        }
        if cond.cls == n!("TFTShopTierCondition") {
            // the Reference's actor, not pooled, a TFTCharacter; its data's ShopTier is one of RestrictToTiers (none:
            // fails). The loot and Dummify missiles pick their look by it.
            let who = self.cond_reference(cond);
            let Some(o) = who.as_obj().filter(|o| w.image.is_a(o.cls, n!("TFTCharacter"))) else { return false };
            let Some(a) = o.ext_ref().and_then(|e| e.actor().map(|a| (a.destroyed.get(), a.data.borrow().clone()))) else { return false };
            let (false, Some(d)) = a else { return false };
            let tier = d.get_n(crate::n!("ShopComponent")).get(crate::n!("ShopTier"));
            if tier.is_none() {
                return false;
            }
            return cond.get_n(crate::n!("RestrictToTiers")).items().iter().any(|t| t.i() == tier.i());
        }
        if cond.cls == n!("TFTAttributeCondition") {
            // the Reference's actor: none or one without an ability system fails, one back in its pool is asked like
            // any other; else the attribute's current value against the Filter (filter_passes): 0 when its ability
            // system has no such attribute; an attribute that names none fails. Kai'Sa's attack timeline picks its
            // fast-swing groups on AttackSpeed >= 1.75 by it.
            let who = self.cond_reference(cond);
            let Some(asc) = who.as_obj().and_then(|o| o.ext_ref()).and_then(|e| e.actor().map(|a| a.asc.clone())) else { return false };
            let f = cond.get_n(crate::n!("Filter"));
            let Some(name) = crate::asc::attr_name(&f.get(crate::n!("Attribute"))) else { return false };
            // FC_CHRONO also shows each attribute condition of a traced timeline: the clock, the attribute and its value
            if self.traced() {
                eprintln!("CHRONOCOND {:.6} {} {} {:.6} op {} min {} max {} ref {:?}", w.now.get(), self.cd.name.as_str(), name.as_str(), asc.value(name), num(&f, "Operation", 0.0), num(&f, "MinValue", 0.0), num(&f, "MaxValue", 0.0), self.cond_reference(cond).as_obj().map(|o| o.name.as_str().to_string()));
            }
            return crate::natives_board::filter_passes(num(&f, "Operation", 0.0) as i64, asc.value(name), num(&f, "MinValue", 0.0), num(&f, "MaxValue", 0.0), num(&f, "EqualValue", 0.0));
        }
        w.count_missing(&format!("chrono condition {}", cond.cls));
        false
    }

    /// What a reference of the sequencer names: the one answer for the conditions and the parts: 1 the Source actor; 2
    /// the target (`ref_target`: SetTargetActor does not touch it until the next update, Player::tell_target); 10 the
    /// actor whose component plays the timeline; 3 and up the actors its spawn parts made, else nothing. A timeline
    /// started at a place (PlayChronoWithSourceLocationAndTargetActor, PlayChronoWithSourceAndTargetLocation) has that
    /// place as its Source, not a unit: a facing part turns the place, not the caster. Such a place is no actor of the
    /// engine's: None here, and is_place. An actor back in its pool is named no more; only the Source is named pooled
    /// too.
    pub fn reference(&self, r: i64) -> Value {
        let there = |v: Value| if v.as_obj().is_some_and(crate::natives_more::pooled) { Value::None } else { v };
        match r {
            1 if self.source_location.get().is_some() => Value::None,
            1 => self.source.clone(),
            10 => there(self.source.clone()),
            2 => there(self.ref_target.borrow().clone()),
            _ => there(self.spawned.borrow().iter().find(|x| x.0 == r).map_or(Value::None, |x| Value::Obj(x.1.clone()))),
        }
    }

    /// Whether a reference that names no actor of the engine's names the TFTChronoActor of a location play.
    fn is_place(&self, r: i64) -> bool {
        match r {
            1 => self.source_location.get().is_some(),
            2 => self.location.get().is_some() && self.ref_target.borrow().is_none(),
            _ => false,
        }
    }

    fn cond_reference(&self, cond: &ObjRef) -> Value {
        self.reference(num(&Value::Obj(cond.clone()), "Reference", 1.0) as i64)
    }

    /// A module may start: its own Conditions pass and every group above it passes (its Filter, and not bIsMuted);
    /// asked again each update for CheckConditionOnTick.
    fn may_play(&self, w: &World, st: &ModState) -> bool {
        for (cond, want) in &st.m.conds {
            if self.condition(w, cond) != *want {
                return false;
            }
        }
        if !st.chain.iter().all(|g| self.passes(w, g)) {
            return false;
        }
        // a group's picking condition (first active, random) is asked with the part that would play: it passes when the
        // part sits on the picked track, or the child group it is in (below the condition's group) does
        st.chain.iter().enumerate().all(|(i, g)| match &g.random {
            None if g.first_active || g.sequence => {
                // the part's place among the group's tracks: its child group's, or its own (each track of such a group
                // holds one child group or one module, in the tracks' order)
                let (on, of) = match st.chain.get(i + 1) {
                    Some(child) => (g.children.iter().position(|c| Rc::ptr_eq(c, child)), g.children.len()),
                    None => (g.modules.iter().position(|m| Rc::ptr_eq(m, &st.m)), g.modules.len()),
                };
                if g.sequence {
                    // TFTSequenceCondition: the player's loop count modulo the group's number of tracks. The player's
                    // count, not the group's: a group skipped in a loop (Shen's normal sequence on an empowered attack)
                    // still moves on. Sequential attacks: Vi, Shen, Xayah, Warwick ...
                    return on.is_none_or(|k| self.loops_here.get().max(0) as usize % of == k);
                }
                let picked = self.first_active_pick(w, g);
                on.is_some() && st.chain.get(i + 1).is_some() && picked == on
            }
            None => true,
            Some(r) => {
                let on = match st.chain.get(i + 1) {
                    Some(child) => g.children.iter().position(|c| Rc::ptr_eq(c, child)).and_then(|k| g.child_tracks.get(k).copied().flatten()),
                    None => st.m.track,
                };
                let picked = self.random_pick(w, g, r).and_then(|k| r.tracks.get(k).copied().flatten());
                (on.is_some() && picked == on) == r.want
            }
        })
    }

    /// A TFTRandomGroupCondition's pick, taken by the first part of the group that would start and kept (asked_anew):
    /// one entry per Track with the weight of its index in Probabilities; a track holding a child group whose Filter
    /// fails weighs 0; then the draw (draw_track) from the world's stream, or the given pick where the fight's draws
    /// are given (recorded_pick; pick_track where there is none).
    fn random_pick(&self, w: &World, g: &Group, r: &RandomGroup) -> Option<usize> {
        let key = Rc::as_ptr(&g.obj) as usize;
        if !self.asked_anew(w, key) {
            return self.picks.borrow().get(&key).copied();
        }
        let weights: Vec<f64> = (0..r.tracks.len())
            .map(|i| {
                let wt = r.weights[i];
                let child = r.tracks[i].and_then(|t| g.child_tracks.iter().position(|c| *c == Some(t))).map(|k| g.children[k].clone());
                match child {
                    Some(c) if !self.filter_passes(w, &c) => 0.0,
                    _ => wt,
                }
            })
            .collect();
        // the given pick: the unit's next one of this timeline, in order; a missing one flags the fight (draw_audit)
        let p = match self.recorded_pick(w) {
            Some(Some(i)) if i < r.tracks.len() => Some(i),
            Some(_) => pick_track(&weights),
            None if crate::natives_kismet::replays_a_record(w) => pick_track(&weights),
            None => {
                tft_rng::tape::say("timeline group", String::new);
                draw_track(&weights, w.frand32())
            }
        };
        if let Some(i) = p {
            self.picks.borrow_mut().insert(key, i);
        }
        p
    }

    /// The given random-group pick of this player's unit and timeline (queue QUEUE_RGROUP under "unit|ChronoDef"; the
    /// unit: the source actor, or a source ability's owner): None when the fight's given draws hold no such picks;
    /// Some(None) when they lack this one (flagged).
    fn recorded_pick(&self, w: &World) -> Option<Option<usize>> {
        use crate::natives_kismet::{QueueScript, QUEUE_RGROUP};
        let qs = w.part::<QueueScript>("queue script");
        let mut m = qs.0.borrow_mut();
        if !m.contains_key(&(Name::new("@rgroups"), QUEUE_RGROUP)) {
            return None;
        }
        let Value::Obj(src) = &self.source else { return Some(None) };
        let unit = match crate::asc::actor_ext(src).and_then(|e| e.actor().map(|a| a.key)) {
            Some(k) => k,
            None => match crate::asc::ability_of(src) {
                Some(ab) => ab.asc().owner_key(),
                None => src.name,
            },
        };
        let key = (Name::new(&format!("{unit}|{}", self.cd.name)), QUEUE_RGROUP);
        let got = crate::draw_audit::take_call(w, key, m.get_mut(&key).map(|(l, u)| (&*l, u)));
        Some(got.and_then(|v| v.first().map(|x| *x as usize)))
    }

    /// The sequencer's event list times (ListTimes; Program::sequence).
    pub fn list_times(&self) -> Rc<ListTimes> {
        let mut out = ListTimes { module: HashMap::default(), gate: vec![0.0; self.prog.anchors.len().saturating_sub(1)], lowered: 0 };
        for e in &self.prog.events {
            out.lowered += e.lowered as usize;
            match e.what {
                What::Play(i) | What::Stop(i) => {
                    out.module.insert((Rc::as_ptr(&self.prog.parts[i].m) as usize, matches!(e.what, What::Stop(_))), e.time);
                }
                What::Gate(p) => out.gate[p] = e.time,
                What::Phase(_) => {}
            }
        }
        Rc::new(out)
    }

    /// A phase's place among the def's Phases (the first of that name; -1 none).
    fn phase_index(&self, name: Name) -> i64 {
        self.prog.phases.iter().position(|p| *p == name).map_or(-1, |i| i as i64)
    }

    /// The sequencer lets its parts start and stop by its list (asked by the walk and the scrub): it is not in its
    /// stopping mode, and its owner actor (the Source) is no actor back in its pool.
    fn may_act(&self) -> bool {
        !self.stopping.get() && !self.ownerless()
    }

    /// Its owner actor is destroyed (a timeline a test makes without one plays on)
    fn ownerless(&self) -> bool {
        self.reference(1).as_obj().is_some_and(|o| o.ext_ref().and_then(|e| e.actor().map(|a| a.destroyed.get())).unwrap_or(false))
    }

    /// The phase the sequencer is in is held by a gate, as the player sees the gates in this step (seen_gates): a
    /// movement or projectile part with bGatePhaseOnMovementComplete holds its GatedPhase, a movement part from the
    /// timeline's set-up on, until the body it moves has arrived (or the flight is over): the walk stops at the phase's
    /// gate, and everything after it waits; both releases come before the frame's timeline pass, so the held phase ends
    /// in the frame the body arrives, and that frame's time runs on into what follows. A PhaseGate part holds the phase
    /// that played it until it stops.
    fn held(&self) -> bool {
        let cur = self.cur.get();
        cur >= 0 && self.seen_gates.borrow().contains(&self.prog.phases[cur as usize])
    }

    /// A persisting projectile part with a flight of its own in the air delays its stop.
    fn delays_stop(&self, st: &ModState) -> bool {
        st.m.kind == Some("projectile")
            && st.m.obj.get_n(crate::n!("bPersist")).truthy()
            && self.made.borrow().get(&(Rc::as_ptr(&st.m) as usize)).is_some_and(|v| v.iter().any(in_flight))
    }

    // ---- a part's start, tick and stop
    /// A part starts at `offset` past its PlayTime; `from_seek`: a seek's start. Its conditions and its groups' filters
    /// are asked (may_play); passing: its event's begin is told, then it plays (play_part), goes to the end of the
    /// Active list, which is then sorted by EvaluationOrder (equal ones keep their order), and leaves the waiting list:
    /// true. Failing: a part with CheckConditionOnTick goes on the waiting list (once), any other plays no more until a
    /// scrub or a loop starts it: false.
    fn start_part(self: &Rc<Self>, w: &World, st: &Rc<ModState>, offset: f32, from_seek: bool) -> bool {
        let may = self.may_play(w, st);
        // FC_CHRONO=TIMELINE (stderr, a diagnostic): each part start of that timeline (its class, play and stop time, the
        // timeline's age), and the timeline's stops
        if self.traced() {
            eprintln!("CHRONO {:.6} {} start {} play {:.4} stop {:.4} age {:.4} offset {:.4} may {may}", w.now.get(), self.cd.name.as_str(), st.m.cls.as_str(), st.play, st.stop, self.seq.get(), offset);
        }
        if may {
            if let Some(e) = st.m.event {
                self.tell_begin(w, e);
                if !self.playing.get() {
                    return true;
                }
            }
            self.play_part(w, st, offset, from_seek);
            if self.playing.get() {
                self.make_active(st);
            }
            return true;
        }
        if st.m.tick_check {
            self.make_wait(st);
        }
        false
    }

    /// Onto the Active list (once), sorted; off the waiting list.
    fn make_active(&self, st: &Rc<ModState>) {
        let mut active = self.active.borrow_mut();
        if !active.iter().any(|x| Rc::ptr_eq(x, st)) {
            active.push(st.clone());
        }
        active.sort_by_key(|x| x.m.eval_order);
        self.waiting.borrow_mut().retain(|x| !Rc::ptr_eq(x, st));
    }

    fn make_wait(&self, st: &Rc<ModState>) {
        let mut waiting = self.waiting.borrow_mut();
        if !waiting.iter().any(|x| Rc::ptr_eq(x, st)) {
            waiting.push(st.clone());
        }
    }

    fn is_active(&self, st: &Rc<ModState>) -> bool {
        self.active.borrow().iter().any(|x| Rc::ptr_eq(x, st))
    }

    /// The part's own play at `offset` past its PlayTime.
    fn play_part(self: &Rc<Self>, w: &World, st: &Rc<ModState>, offset: f32, from_seek: bool) {
        if st.m.fixed.is_some() {
            FIXED_PARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        crate::vm::note_live("chrono module", st.m.cls.as_str());
        if st.m.anim {
            st.clock.set(self.anim_clock_at(st, offset));
        }
        // the part's whole window (StopTime - PlayTime), phases crossed included, in the timeline's own seconds, and
        // its age: the sequencer's age - PlayTime, held to that window
        let span = st.stop - st.play;
        let age = offset.max(0.0).min(span.max(0.0));
        let window = if self.rate.get() > 0.0 { span as f64 / self.rate.get() } else { 0.0 };
        match st.m.kind {
            Some("projectile") => self.play_projectile(w, st, window, age, from_seek),
            // the move's StartTime counts back the part's age past its PlayTime. Its duration = (StopTime - PlayTime) -
            // BlendOut, in the timeline's own seconds: a movement part's move is not divided by the play rate, so a
            // small knockup (CD_GenericKnockup_HalfSecond) rises and lands in about 0.5 s whatever the length of its
            // stun
            Some("movement") => {
                let blend_out = crate::natives_tft::module_blend_out(&st.m) as f32;
                crate::natives_tft::module_movement(w, self, &st.m, (span - blend_out).max(0.0) as f64, age);
                // its request releases the gate held for it since the set-up; the move's own gate follows
                self.open_gate(st);
            }
            Some("facing") => crate::natives_tft::module_facing(w, self, &st.m, span, age),
            // earlier tags off, then the ActorRef actor's (1 source, 2 target, as the facing part's Actor) ability
            // system gets Tags (count +1), kept
            Some("tag") => {
                self.let_go(w, st);
                let who = self.reference(num(&Value::Obj(st.m.obj.clone()), "ActorRef", 1.0) as i64);
                if let Some(a) = who.as_obj() {
                    if let Some(s) = crate::asc::asc_of(a) {
                        for t in T::names(&st.m.obj.get_n(crate::n!("Tags"))) {
                            s.tags.add1(w, t);
                        }
                        *st.applied.borrow_mut() = Some(a.clone());
                    }
                }
            }
            // a phase gate holds the current flow entry's phase until it stops
            Some("gate") => self.hold_phase(st, self.phase_name()),
            Some("seek") => self.seek_part(w, st),
            Some("spawn") => {
                // (an actor it has already stays its reference: nothing is given)
                let had = self.spawned.borrow().len();
                self.spawn_part(w, st);
                if self.spawned.borrow().len() > had {
                    self.reference_given(w);
                }
            }
            Some("child") => self.child_part(w, st, age),
            _ => {}
        }
        // a multi-trigger part's play: started at its PlayTime (offset < 1e-4) it brings its count to its first
        // trigger; started later (a scrub, a retry) it counts the triggers due by then as fired (floor(offset /
        // interval) + 1) and fires none
        if let Some((name, n)) = st.m.multi {
            if offset < 1e-4 {
                self.multi_fire(w, st, name, 1);
            } else {
                st.triggers.set(floor_i32(offset / multi_interval(st, n)) + 1);
            }
        }
    }

    /// A spawn part's play: an actor at the part's Transform, the timeline's reference of that number until the part
    /// stops; one it has already stays. With bRefreshTransformOnTick it is placed again at each tick of the part.
    fn spawn_part(&self, w: &World, st: &ModState) {
        let part = &st.m.obj;
        let r = num(&Value::Obj(part.clone()), "Reference", 0.0) as i64;
        let Some(p) = crate::natives_tft::transform_place(w, self, &part.get_n(crate::n!("Transform"))) else { return };
        let have = self.spawned.borrow().iter().find(|x| x.0 == r).map(|x| x.1.clone());
        match have {
            Some(o) => crate::natives_board::put_place_actor(w, &o, p),
            None => {
                let class = part.get_n(crate::n!("Class")).class_name().unwrap_or(n!("TFTChronoActor"));
                let o = crate::natives_board::place_actor(w, class, p);
                self.spawned.borrow_mut().push((r, o));
            }
        }
    }

    /// A part that plays a timeline of its own: ChronoDef on its Owner reference, aimed at its Target reference
    /// (TargetMode 0), with its Speed, Tags and Parameters; its StartTime the clock (a float) less the part's age. It
    /// is stopped with the part (Lifetime 0) and, whatever that says, with this timeline. With
    /// bGatePhaseOnChronoComplete it holds GatedPhase from its set-up to its stop. A new target for a reference it uses
    /// plays it anew.
    fn child_part(self: &Rc<Self>, w: &World, st: &Rc<ModState>, age: f32) {
        let part = Value::Obj(st.m.obj.clone());
        let get = |k: Name| st.m.obj.get_n(k);
        let (owner_ref, target_ref) = (num(&part, "Owner", 1.0) as i64, num(&get(crate::n!("Target")).get(n!("Mesh")), "TargetReference", 2.0) as i64);
        let owner = self.reference(owner_ref);
        let def = crate::natives_tft::soft(w, &get(crate::n!("ChronoDef")));
        let (Some(def), true) = (def.as_obj(), owner.as_obj().is_some_and(|o| !crate::natives_more::pooled(o))) else { return };
        let target = if num(&part, "TargetMode", 0.0) == 0.0 { self.reference(target_ref) } else { Value::None };
        let gates = get(crate::n!("bGatePhaseOnChronoComplete")).truthy();
        let over = Rc::downgrade(st);
        let open = move |_: &World| {
            if let Some(g) = over.upgrade().filter(|_| gates).and_then(|st| st.gate.borrow_mut().take()) {
                g.set(true);
            }
        };
        let child = Player::new(def, owner, target, num(&part, "Speed", 1.0), None, None, Some(Box::new(open)));
        *child.tags.borrow_mut() = T::names(&get(crate::n!("Tags")));
        for p in get(crate::n!("Parameters")).items() {
            let Value::Str(name) = p.get(n!("ParameterName")) else { continue };
            match p.get(n!("Type")).i() {
                0 => {
                    child.params.borrow_mut().insert(name, p.get(n!("ScalarValue")).f());
                }
                1 => {
                    let v = p.get(n!("VectorValue"));
                    child.vparams.borrow_mut().insert(name, (num(&v, "X", 0.0), num(&v, "Y", 0.0), num(&v, "Z", 0.0)));
                }
                3 => {
                    child.params.borrow_mut().insert(name, p.get(n!("bBoolValue")).truthy() as i64 as f64);
                }
                _ => {}
            }
        }
        if gates {
            let (me, st) = (Rc::downgrade(self), Rc::downgrade(st));
            *child.on_set_up.borrow_mut() = Some(Box::new(move || {
                if let (Some(me), Some(st)) = (me.upgrade(), st.upgrade()) {
                    me.hold_phase(&st, vname(&st.m.obj.get_n(crate::n!("GatedPhase"))));
                }
            }));
        }
        child.given_start.set(Some((w.now.get() as f32 - age) as f64));
        let id = crate::natives_tft::chrono_handle(w, &child);
        self.children.borrow_mut().push((st.m.clone(), id));
        if (owner_ref == 2 || target_ref == 2) && !self.retarget.borrow().iter().any(|(m, _)| Rc::ptr_eq(m, &st.m)) {
            let (me, st) = (Rc::downgrade(self), Rc::downgrade(st));
            self.retarget.borrow_mut().push((self.children.borrow().last().unwrap().0.clone(), Rc::new(move |w: &World, _: &Value| {
                if let (Some(me), Some(st)) = (me.upgrade(), st.upgrade()) {
                    me.stop_children(w, Some(&st.m));
                    me.child_part(w, &st, me.part_age(&st.m));
                }
            })));
        }
        child.start(w);
    }

    /// The timelines its parts (or this one) have playing, stopped by their handles.
    fn stop_children(&self, w: &World, of: Option<&Rc<Module>>) {
        let gone: Vec<i64> = {
            let mut c = self.children.borrow_mut();
            let (out, stay) = c.drain(..).partition(|(m, _)| of.map_or(true, |x| Rc::ptr_eq(m, x)));
            *c = stay;
            let out: Vec<(Rc<Module>, i64)> = out;
            out.into_iter().map(|x| x.1).collect()
        };
        for id in gone {
            let p = w.chrono_handles.borrow().get(&id).cloned();
            if let Some(p) = p {
                p.request_stop(w, true);
            }
        }
    }

    /// A projectile part's play: it throws once for each loop count of the player (last_spawned, which a throw takes:
    /// module_projectile makes the flight or refuses it), so started again inside one loop (its tick condition failed
    /// and passes again) it plays without a new flight; a seek's start destroys the flights it has and throws whatever
    /// the count.
    fn play_projectile(self: &Rc<Self>, w: &World, st: &Rc<ModState>, window: f64, age: f32, from_seek: bool) {
        let key = Rc::as_ptr(&st.m) as usize;
        if from_seek {
            self.destroy_flights(w, &st.m);
        } else if self.last_spawned.borrow().get(&key) == Some(&self.loops_here.get()) {
            return;
        }
        if let Some(v) = self.made.borrow_mut().get_mut(&key) {
            v.retain(in_flight);
        }
        let before = self.made.borrow().get(&key).map_or(0, |v| v.len());
        let loops = self.loops_here.get();
        crate::natives_tft::module_projectile(w, self, &st.m, window, age);
        if self.made.borrow().get(&key).is_some_and(|v| v.len() > before) {
            self.last_spawned.borrow_mut().insert(key, loops);
            if num(&Value::Obj(st.m.obj.clone()), "SpawnedActorReference", 0.0) != 0.0 {
                self.reference_given(w);
            }
        }
    }

    /// A part has given its actor to the sequencer under a reference: a spawn part always, a projectile part with a
    /// SpawnedActorReference. Every active part hears of it, and a facing part asks its turn anew at any; the others
    /// act on their own references alone. So Lux asks her turn again when her beam's flight is made.
    fn reference_given(&self, w: &World) {
        let active: Vec<Rc<ModState>> = self.active.borrow().iter().filter(|st| st.m.kind == Some("facing")).cloned().collect();
        for st in active {
            let ask: Vec<_> = self.retarget.borrow().iter().filter(|(m, _)| Rc::ptr_eq(&st.m, m)).map(|(_, f)| f.clone()).collect();
            ask.iter().for_each(|f| f(w, &Value::None));
        }
    }

    /// A part stops: one that delays its stop is left as it is; one on the Active list has its event's end told, then
    /// its own stop (part_stop), and leaves the list; playing or not, it leaves the waiting list.
    fn stop_module(&self, w: &World, st: &Rc<ModState>, transition: u8, interrupted: bool) {
        if self.delays_stop(st) {
            return;
        }
        self.leave_active(w, st, transition, interrupted);
        self.waiting.borrow_mut().retain(|x| !Rc::ptr_eq(x, st));
    }

    /// The Active half of a part's stop (the scrub's failed re-entry does it alone).
    fn leave_active(&self, w: &World, st: &Rc<ModState>, transition: u8, interrupted: bool) {
        if !self.is_active(st) {
            return;
        }
        if let Some(e) = st.m.event {
            self.tell_end(w, e);
        }
        self.part_stop(w, st, transition, interrupted);
        self.active.borrow_mut().retain(|x| !Rc::ptr_eq(x, st));
    }

    /// A part's own stop.
    fn part_stop(&self, w: &World, st: &Rc<ModState>, transition: u8, interrupted: bool) {
        // a multi-trigger part: a stop that is not interrupted fires the triggers left (up to NumTriggers)
        if let Some((name, n)) = st.m.multi {
            if transition == 0 && !interrupted {
                self.multi_fire(w, st, name, n);
            }
        }
        match st.m.kind {
            // an interrupted stop destroys the flights it has
            Some("projectile") if interrupted => self.destroy_flights(w, &st.m),
            // its move is cancelled unless it persists
            Some("movement") => {
                let cancel: Vec<_> = self.moves.borrow().iter().filter(|(m, _)| Rc::ptr_eq(m, &st.m)).map(|(_, f)| f.clone()).collect();
                for f in cancel {
                    f(w, false);
                }
            }
            Some("facing") => crate::natives_tft::release_facing(w, self, &st.m),
            Some("spawn") => {
                let r = num(&Value::Obj(st.m.obj.clone()), "Reference", 0.0) as i64;
                self.spawned.borrow_mut().retain(|x| x.0 != r);
            }
            // (a part whose Lifetime is not 0 leaves its timeline be)
            Some("child") if num(&Value::Obj(st.m.obj.clone()), "Lifetime", 0.0) == 0.0 => self.stop_children(w, Some(&st.m)),
            _ => {}
        }
        self.let_go(w, st);
    }

    /// A GameplayTag part takes its tags off the actor it put them on (the count -1); a gate the part holds opens.
    fn let_go(&self, w: &World, st: &ModState) {
        let on = st.applied.borrow_mut().take();
        if let Some(s) = on.as_ref().and_then(crate::asc::asc_of) {
            for t in T::names(&st.m.obj.get_n(crate::n!("Tags"))) {
                s.tags.remove1(w, t);
            }
        }
        self.open_gate(st);
    }

    fn open_gate(&self, st: &ModState) {
        if let Some(g) = st.gate.borrow_mut().take() {
            g.set(true);
        }
    }

    /// A gate of the part's own on a phase, until open_gate.
    fn hold_phase(&self, st: &ModState, phase: Name) {
        self.open_gate(st);
        let g = Rc::new(Cell::new(false));
        self.gates.borrow_mut().push((phase, g.clone()));
        *st.gate.borrow_mut() = Some(g);
    }

    /// The flights a projectile part has, taken out of the world.
    fn destroy_flights(&self, w: &World, m: &Rc<Module>) {
        let made = self.made.borrow_mut().remove(&(Rc::as_ptr(m) as usize)).unwrap_or_default();
        for p in made {
            destroy_flight(w, &p);
        }
    }

    /// One playing part's tick by `used` timeline time: with CheckConditionOnTick its conditions and its groups' are
    /// asked again first; failing, it is stopped, interrupted, and put on the waiting list (Braum's knock-up,
    /// CD_Braum19_Knockup: a unit that cannot be displaced for a moment falls at once and takes the knock-up up again
    /// at the height for its age): false. Else its own tick: an animation's clock runs on.
    fn tick_part(&self, w: &World, st: &Rc<ModState>, used: f32) -> bool {
        if st.m.tick_check && !self.may_play(w, st) {
            self.stop_module(w, st, 0, true);
            self.make_wait(st);
            return false;
        }
        if st.m.multi.is_some() {
            self.multi_tick(w, st);
        }
        if st.m.anim {
            self.tick_anim(w, st, used);
        }
        if st.m.kind == Some("facing") {
            self.facing_let_go(w, st);
        }
        if st.m.kind == Some("spawn") && st.m.obj.get_n(crate::n!("bRefreshTransformOnTick")).truthy() {
            self.spawn_part(w, st);
        }
        true
    }

    /// A facing part's own tick: one that does not persist and has a BlendOut cancels its move, with the blend, once
    /// its played share of the window has reached 1 - min(1, BlendOut / window), in floats: a test of the timeline's
    /// time, (window - BlendOut) / rate after the play, not of the move's EndTime. It happens once.
    fn facing_let_go(&self, w: &World, st: &Rc<ModState>) {
        if st.m.obj.get_n(crate::n!("bPersist")).truthy() {
            return;
        }
        let blend_out = num(&Value::Obj(st.m.obj.clone()), "BlendOut", 0.0) as f32;
        if blend_out > 0.0 && self.played_share(st) >= 1.0 - (blend_out / (st.stop - st.play)).min(1.0).max(0.0) {
            crate::natives_tft::release_facing(w, self, &st.m);
        }
    }

    // ---- the sequencer's walk
    /// The sequencer's tick by `dt`, floats; the part of it that was used. Nothing inside its own tick, behind a passed
    /// gate (until the go-to) or at the list's end. Its events from the cursor on while their time is at or before its
    /// age + dt, each setting the age to its time:
    /// - a stop: the part, when on the Active list and its stop lies after the age the walk began at, is first ticked
    ///   up to it (an attack's launch due early in a long frame still fires when the walk reaches the loop's end); then
    ///   it stops, not interrupted, but not when it stops at the phase's very end and (a) that phase is held, or (b)
    ///   `next_start`, where the player goes next, lies in its window and its ReentryBehavior is 1. A stop skipped so
    ///   is used up all the same: the part plays on until a scrub finds it out of its window or the player's stop ends
    ///   it (Lee Sin's, Locke's and Graves's dashes: tags and facings that end with a gated phase last to the
    ///   timeline's end);
    /// - a gate: the walk stops at one that is held; else the phase's end is told and the walk goes on: past the last
    ///   real phase's gate the same-time starts still play (Yunara's "EndDash");
    /// - a phase's start: told, unless a gate passed in this walk: then the sequencer pauses there for the player;
    /// - a start: start_part.
    ///
    /// Then every Active part ticks by the time used (animations fire their notifies there, after the walk), and every
    /// waiting part is started again at age - PlayTime. An interrupt asked (a Play asked by a part) stops the walk at
    /// the first event more than 1e-4 past its position.
    fn seq_tick(self: &Rc<Self>, w: &World, dt: f32, next_start: f32) -> f32 {
        if self.atomic.get() {
            return 0.0;
        }
        self.interrupt.set(false);
        if self.cursor.get() >= self.prog.events.len() || self.gate_passed.get() {
            return 0.0;
        }
        self.atomic.set(true);
        let used = self.walk(w, dt, next_start);
        self.atomic.set(false);
        // (min(used / dt, 1) x dt, dt at most)
        let share = (used / dt).min(1.0);
        let back = if share <= 0.0 { 0.0 } else { share * dt };
        if dt <= back {
            dt
        } else {
            back
        }
    }

    fn walk(self: &Rc<Self>, w: &World, dt: f32, next_start: f32) -> f32 {
        let from = self.seq.get() as f32;
        let target = dt + from;
        let (mut used, mut on, mut cut) = (0.0f32, true, false);
        while let Some(e) = self.prog.events.get(self.cursor.get()) {
            if target < e.time || !on {
                break;
            }
            let gap = (e.time - self.seq.get() as f32).max(0.0);
            if gap > 1e-4 && self.interrupt.get() {
                cut = true;
                break;
            }
            self.seq.set(e.time as f64);
            let next = self.cursor.get() + 1;
            match e.what {
                What::Stop(i) => {
                    self.cursor.set(next);
                    if self.may_act() {
                        self.walked_stop(w, &self.parts[i], e.time, from, next_start);
                    }
                }
                What::Gate(_) => {
                    if self.held() {
                        on = false;
                    } else {
                        self.cursor.set(next);
                        let cur = self.cur.get();
                        self.told.set(cur);
                        self.gate_passed.set(true);
                        self.tell_end(w, self.prog.phases[cur.max(0) as usize]);
                    }
                }
                What::Phase(q) => {
                    if self.gate_passed.get() {
                        self.pause.set(q as i64);
                        on = false;
                    } else {
                        self.cursor.set(next);
                        self.cur.set(q as i64);
                        self.tell_begin(w, self.prog.phases[q]);
                    }
                }
                What::Play(i) => {
                    self.cursor.set(next);
                    if self.may_act() {
                        self.start_part(w, &self.parts[i], 0.0, false);
                    }
                }
            }
            if !self.playing.get() {
                return used;
            }
            used += gap;
        }
        if on && !cut && !self.interrupt.get() {
            self.seq.set(target as f64);
            self.pause.set(-1);
            used = dt;
        }
        // the ticks, by place in the list as it stands (a part that leaves it gives its place to the next)
        let mut i = 0;
        loop {
            let Some(st) = self.active.borrow().get(i).cloned() else { break };
            let stays = self.tick_part(w, &st, used);
            if !self.playing.get() {
                return used;
            }
            if stays || self.active.borrow().get(i).is_some_and(|x| Rc::ptr_eq(x, &st)) {
                i += 1;
            }
        }
        let mut i = 0;
        loop {
            let Some(st) = self.waiting.borrow().get(i).cloned() else { break };
            if !self.start_part(w, &st, self.seq.get() as f32 - st.play, false) {
                i += 1;
            }
            if !self.playing.get() {
                return used;
            }
        }
        used
    }

    /// A stop event of the walk (seq_tick).
    fn walked_stop(&self, w: &World, st: &Rc<ModState>, time: f32, from: f32, next_start: f32) {
        let end = self.prog.anchors.get((self.cur.get() + 1).max(0) as usize).copied();
        if time - from > 0.0 && self.is_active(st) {
            self.tick_part(w, st, time - from);
            if !self.playing.get() {
                return;
            }
        }
        let goes_on = st.m.reentry && st.play <= next_start && next_start < st.stop;
        if end == Some(time) && (goes_on || self.held()) {
            return;
        }
        self.stop_module(w, st, 0, false);
    }

    /// The sequencer's go-to: the phase's start on the axis + `offset`. With offset 0: a gap of 0 < start - age <= 1e-4
    /// is ticked first; and when the sequencer is paused at that phase (the next one in the def's order, behind the
    /// gate of the one that just ended) it goes on seamlessly, with a tick of no time. Else the scrub: a loop, a flow
    /// entry out of the def's order, a seek.
    fn go_to(self: &Rc<Self>, w: &World, offset: f32, phase: Name, from_seek: bool) {
        let pi = self.phase_index(phase);
        if pi < 0 {
            return;
        }
        let start = self.prog.anchors[pi as usize];
        let target = start + offset;
        if offset == 0.0 {
            let gap = start - self.seq.get() as f32;
            if gap > 0.0 && gap <= 1e-4 {
                self.seq_tick(w, gap, target);
                if !self.playing.get() {
                    return;
                }
            }
            if self.pause.get() == pi {
                self.gate_passed.set(false);
                self.pause.set(-1);
                self.seq_tick(w, 0.0, target);
                return;
            }
        }
        self.scrub(w, target, from_seek);
    }

    /// The sequencer's scrub to `target`; `from_seek`: a Play's, else the player's advance. The age = the target held
    /// to [0, the last marker]; the cursor back to the list's start. Every event while its time is at or before the
    /// age: a start puts its part on the start list; a stop, when its time is the target and the part's PlayTime (a
    /// zero-length part at the target) or should_play_and_stop, puts it on the stop list too, else takes it off the
    /// start list; the last phase's start names the new phase. Then every part playing or waiting: with ReentryBehavior
    /// 1 and the target in its window [PlayTime, StopTime) it is kept, off both lists; any other is stopped,
    /// interrupted (its flights destroyed, a multi-trigger part's rest unfired; a part that delays its stop stays:
    /// stop_module), and starts again from the start list when its window holds the target. The old phase's end is told
    /// unless its gate told it, the new phase's begin; then the kept parts re-enter (reenter); last, the walked events
    /// in order: a part on the start list starts at age - PlayTime, one on the stop list stops, not interrupted.
    fn scrub(self: &Rc<Self>, w: &World, target: f32, from_seek: bool) {
        if self.atomic.get() {
            return;
        }
        let last = self.prog.anchors.last().copied().unwrap_or(0.0);
        let age = if last <= target { last } else { target }.max(0.0);
        self.gate_passed.set(false);
        self.pause.set(-1);
        self.interrupt.set(false);
        self.atomic.set(true);
        self.seq.set(age as f64);
        let (mut start, mut stop): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
        let mut phase = 0;
        let mut k = 0;
        while let Some(e) = self.prog.events.get(k).filter(|e| e.time <= age) {
            match e.what {
                What::Play(i) if self.may_act() => start.push(i),
                What::Stop(i) if self.may_act() => {
                    if (e.time == target && e.time == self.parts[i].play) || should_play_and_stop(&self.parts[i].m) {
                        stop.push(i);
                    } else {
                        start.retain(|x| *x != i);
                    }
                }
                What::Phase(q) => phase = q,
                _ => {}
            }
            k += 1;
        }
        self.cursor.set(k);
        let on: Vec<Rc<ModState>> = self.active.borrow().iter().chain(self.waiting.borrow().iter()).cloned().collect();
        let mut kept: Vec<Rc<ModState>> = Vec::new();
        for st in on {
            SCRUB_CHECKS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if st.m.reentry && st.play <= target && target < st.stop {
                start.retain(|x| !Rc::ptr_eq(&self.parts[*x], &st));
                stop.retain(|x| !Rc::ptr_eq(&self.parts[*x], &st));
                kept.push(st);
            } else {
                self.stop_module(w, &st, from_seek as u8, true);
            }
        }
        let (cur, told) = (self.cur.get(), self.told.get());
        if cur != -1 && cur != told && self.playing.get() {
            self.tell_end(w, self.prog.phases[cur as usize]);
        }
        self.cur.set(phase as i64);
        self.told.set(-1);
        if self.playing.get() {
            self.tell_begin(w, self.prog.phases[phase]);
        }
        for st in kept {
            if self.playing.get() {
                self.reenter(w, &st, from_seek);
            }
        }
        for e in &self.prog.events[..k] {
            if !self.playing.get() {
                break;
            }
            match e.what {
                What::Play(i) if start.contains(&i) => {
                    self.start_part(w, &self.parts[i], self.seq.get() as f32 - self.parts[i].play, from_seek);
                }
                What::Stop(i) if stop.contains(&i) => self.stop_module(w, &self.parts[i], from_seek as u8, false),
                _ => {}
            }
        }
        self.atomic.set(false);
    }

    /// A part the scrub kept: its conditions and groups are asked again. Passing, it is Active, one that waited too,
    /// without an event's begin and without a play (an animation's clock runs on); failing, it stops, not interrupted,
    /// and waits when it has CheckConditionOnTick.
    fn reenter(&self, w: &World, st: &Rc<ModState>, from_seek: bool) {
        if self.may_play(w, st) {
            self.make_active(st);
            return;
        }
        self.leave_active(w, st, from_seek as u8, false);
        if st.m.tick_check {
            self.make_wait(st);
        }
    }

    /// A SeekToPhase part plays. The target is an index into the def's Phases: with bSeekToNamedPhase PhaseName's (-1
    /// when missing) at 0; else the player's current phase's index + 1 (0 when missing) at 0, but when that is the
    /// def's last marker, one less at that phase's length. Its own phase: walking the phases' lengths from 0 (a float
    /// sum), the phase whose start is within 1e-8 of the part's PlayTime, else none (-1); no seek when the target is
    /// that phase. Then the player's Play with that index as a flow index, the start, and the player's loop count when
    /// the start is > 0, else 0. The part plays inside the sequencer's tick, so the Play waits for the tick's end
    /// (asked_play).
    fn seek_part(self: &Rc<Self>, w: &World, st: &ModState) {
        let m = &st.m;
        let phases = &self.prog.phases;
        let n = phases.len() as i64;
        let (target, offset): (i64, f32) = if m.obj.get_n(crate::n!("bSeekToNamedPhase")).truthy() {
            (self.phase_index(vname(&m.obj.get_n(crate::n!("PhaseName")))), 0.0)
        } else {
            let next = self.phase_index(self.phase_name()) + 1;
            if next == n - 1 && n >= 2 {
                (next - 1, self.prog.phase_len(&phases[(n - 2) as usize]) as f32)
            } else {
                (next, 0.0)
            }
        };
        let mut own = -1i64;
        let mut sum = 0.0f32;
        for (k, p) in phases.iter().enumerate() {
            if (sum - st.play).abs() <= 1e-8 {
                own = k as i64;
                break;
            }
            sum += self.prog.phase_len(p) as f32;
            if !(sum <= st.play) {
                break;
            }
        }
        if target == own || target < 0 {
            return;
        }
        let loops = if offset > 0.0 { self.loops_here.get() } else { 0 };
        self.play(w, AskedPlay { flow: target, start: offset, loops, from_seek: true });
    }

    /// A waiting seek is played: the phase's index in the flow (the first flow entry of that name; -1 none), the start
    /// max(0, (now - the request's time) + its offset), and the player's Play with loop 0; the playing step follows in
    /// the same update.
    pub fn take_seek(self: &Rc<Self>, w: &World) {
        let Some((phase, offset, at)) = self.pending_seek.borrow_mut().take() else { return };
        if !self.playing.get() {
            return;
        }
        let start = ((w.now.get() - at) + offset as f64).max(0.0) as f32;
        let Some(fi) = self.prog.flow.iter().position(|(p, _)| *p == phase) else {
            // a phase the flow does not hold: nothing is sought
            return;
        };
        self.play(w, AskedPlay { flow: fi as i64, start, loops: 0, from_seek: true });
    }

    /// The player's Play: counted, the stopping mode off, stored, and run now unless the sequencer is inside its tick
    /// or scrub, which it then asks to stop (asked_play).
    fn play(self: &Rc<Self>, w: &World, p: AskedPlay) {
        self.plays.set(self.plays.get() + 1);
        self.stopping.set(false);
        self.asked_play.set(Some(p));
        self.run_asked(w);
    }

    /// The Plays asked for are run.
    fn run_asked(self: &Rc<Self>, w: &World) {
        if self.atomic.get() {
            self.interrupt.set(true);
            return;
        }
        while let Some(p) = self.asked_play.take() {
            self.play_at(w, p);
            if !self.playing.get() {
                return;
            }
        }
    }

    /// The flow walk (seek_position), past the flow's end the player's stop; else the sequencer's go-to of the entry's
    /// phase with the elapsed time left.
    fn play_at(self: &Rc<Self>, w: &World, p: AskedPlay) {
        if p.flow < 0 || p.flow as usize >= self.prog.flow.len() {
            return;
        }
        let entries: Vec<(f32, i64)> = self.prog.flow.iter().map(|(p, l)| (self.prog.phase_len(p) as f32, *l)).collect();
        let at = seek_position(&entries, p.flow as usize, p.start, p.loops);
        if at.finished {
            self.end(w, p.from_seek, false, true);
            return;
        }
        self.flow_at.set(at.flow);
        self.set_loops(at.loops);
        self.finished.set(false);
        self.age.set(at.elapsed as f64);
        self.go_to(w, at.elapsed, self.prog.flow[at.flow].0, p.from_seek);
    }

    fn set_loops(&self, n: i64) {
        self.loops_here.set(n);
        self.loop_count.set(n);
    }

    /// SeekPhase's request: stored for the instance's next update, with the time of the request.
    pub fn request_seek(&self, w: &World, phase: Name, offset: f32) {
        *self.pending_seek.borrow_mut() = Some((phase, offset, w.now.get()));
    }

    // ---- time
    /// Animation seconds per GAME second of an animation part, floats from end to end: (EndTime - StartTime) /
    /// (StopTime - PlayTime), 1 for a looping part or no window, times the play rate; with bUseRateScalingThreshold and
    /// a window (in game time) shorter than the animation: 1, or, shorter than the animation x the threshold, that
    /// length over the window (1e-4 at least).
    fn anim_rate(&self, st: &ModState) -> f32 {
        let (m, p) = (&st.m, self.rate.get() as f32);
        let win = st.stop - st.play;
        let mut r = 1.0f32;
        if !m.loop_ && 0.0 < win {
            r = m.length / win;
        }
        r *= p;
        if let Some(th) = m.threshold.filter(|_| p != 0.0) {
            let game = win / p;
            if game < m.length {
                let least = m.length * th;
                r = if game < least { least / if game <= 1e-4 { 1e-4 } else { game } } else { 1.0 };
            }
        }
        r
    }

    /// An animation part's clock at its start, `offset` past its PlayTime: the clock is set to the offset (held to [0,
    /// StopTime - PlayTime]) x its rate / the play rate, floats, counted from 0, not from the part's StartTime;
    /// EventsToFire times are compared with it as they are (CD_TwistedFate19_Attack's cut part: StartTime 0.206, window
    /// 0.149 anim s, its CustomLaunchAttack1 at 0.33 never fires).
    fn anim_clock_at(&self, st: &ModState, offset: f32) -> f32 {
        let (win, p) = (st.stop - st.play, self.rate.get() as f32);
        let mut off = offset;
        if win <= off {
            off = win;
        }
        if off <= 0.0 || p == 0.0 {
            return 0.0;
        }
        off * self.anim_rate(st) / p
    }

    /// StopChrono (and the dormancy and effect paths that call it): it only marks the instance (its stop time = now)
    /// while the instance is not stopping already; the parts end at the instance's next update (tick). The task's
    /// Stopped event is told in the call, once.
    pub fn request_stop(&self, w: &World, tell: bool) {
        if !self.playing.get() {
            return;
        }
        self.stop_requested.set(true);
        if self.stop_time.get().is_none() {
            self.stop_time.set(Some(w.now.get()));
        }
        if tell && !self.stopped_told.get() {
            self.stopped_told.set(true);
            if let Some(f) = &self.on_stopped {
                f(w);
            }
        }
    }

    /// The timeline's task is destroyed: the instance goes at its next update, after the player's tick, with every
    /// flight it made, persisting ones too, and with no OnArrived / OnStopped / OnDestroy; a held stop does not delay
    /// it. So GA_TwistedFate19_Spell's cards (CD_TwistedFate19_CardProjectile, bPersist), which hit on overlap, are
    /// gone when the spell ends their task. When a stop time has passed too, that stop comes first.
    pub fn request_destroy(&self) {
        if self.playing.get() || self.lingering.get() {
            self.destroy_requested.set(true);
        }
    }

    /// The instance goes, every flight with it: a player that still plays, or whose stop is held, is stopped first by a
    /// forced stop, which nothing holds: the event ends of the parts still on (a held one told them when its hold
    /// began), the phase's end, OnChronoStopped.
    fn destroy_now(&self, w: &World) {
        self.destroy_requested.set(false);
        if self.playing.get() || self.lingering.get() {
            self.end(w, true, true, true);
        }
    }

    /// The instance's update: it ticks the player first (the set-up step on the first update, else the playing step)
    /// and only then asks the stop time. A stop written before this update (StopChrono, dormancy, an effect's removal,
    /// or this timeline's own events during its tick) ends the parts here, after the step; one written after it waits
    /// for the next update. A stop before the first update still lets the set-up play from 0 and start every part due
    /// there (the dying Stonebark tree's stun missiles are thrown so and land).
    pub fn tick(self: &Rc<Self>, w: &World, dt: f64) {
        // the timeline's name on the event source stack while it ticks (events::push_src)
        let pushed = crate::events::push_src(|| self.cd.name.as_str().to_string());
        self.tick_body(w, dt);
        crate::events::pop_src(pushed);
    }

    fn tick_body(self: &Rc<Self>, w: &World, dt: f64) {
        // the owner is back in its pool: the timeline goes before anything else
        if self.ownerless() {
            self.destroy_now(w);
            return;
        }
        if self.lingering.get() {
            if self.destroy_requested.get() {
                self.destroy_now(w);
                return;
            }
            // a held stop is asked again at each update (Player::end): by the stopping step, which also compares the
            // target, or, held at the flow's natural end, by the playing step, whose player is past its flow (it moves
            // the timeline's place too). The hold has no time limit.
            self.tell_target(w);
            if self.held_at_end.get() {
                self.tell_location(w);
            }
            if self.holds_flights() {
                self.stop_active(w, 1, true);
            } else {
                self.end(w, false, !self.held_at_end.get(), true);
            }
            return;
        }
        // The set-up step takes the instance's target as reference 2; every update then compares them before the player
        // ticks. A waiting seek is played before the playing step (the location, the target, then the player's tick) in
        // the same update. One requested before the first update: the set-up plays from 0 and ticks 0, then the seek is
        // played, and the playing step follows (its step 0).
        if self.begun.get() {
            self.take_seek(w);
            if self.playing.get() {
                self.tell_target(w);
                self.tell_location(w);
            }
            self.step(w, dt);
        } else {
            *self.ref_target.borrow_mut() = self.target.borrow().clone();
            // a place given since the play (SetTargetLocation) is the one the set-up makes the target's TFTChronoActor
            // at: nothing has moved for the parts, no re-aim
            if let Some([x, y, z]) = self.new_location.take() {
                self.location.set(Some((x, y)));
                self.location_z.set(Some(z));
            }
            self.take_places(w);
            self.step(w, dt);
            if self.playing.get() && self.pending_seek.borrow().is_some() {
                self.take_seek(w);
                if self.playing.get() {
                    self.tell_target(w);
                    self.tell_location(w);
                    self.step(w, 0.0);
                }
            }
        }
        if self.playing.get() && self.stop_requested.get() && !self.destroy_requested.get() {
            // a requested stop (the task ended, StopChrono): interrupted, so the flights of every part that does not
            // persist go at once, attached areas too (Player::end). GA_Nunu19_Passive plays the snowball twice at its
            // start (Begin Roll Ball, then Handle Grow Ball -> Begin Roll Ball, which first ends the first ball's
            // task): the first ball is made and never fired
            self.end(w, false, true, true);
        } else if self.destroy_requested.get() {
            // its task was destroyed, checked after the stop time
            self.destroy_now(w);
        } else if let Some(m) = self.max_duration.get().filter(|_| self.playing.get()) {
            // it keeps playing while now <= start + the maximum (doubles, the maximum a float), else it stops
            if !(w.now.get() <= self.started_at.get() + m as f64) {
                MAX_STOPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.end(w, false, true, true);
            }
        }
    }

    /// An endless one-phase timeline that has run for `played` seconds (its first update that long ago) when a fight's
    /// set-up takes it up: its clock that far into the phase (Ocean Song's instruments ask their turn anew every 0.2 s
    /// from the frame after they came onto the board). Only where every server part spans the whole phase: then the
    /// place in the phase is all there is to set.
    pub fn run_since(self: &Rc<Self>, w: &World, played: f64) {
        let [(name, -1)] = self.prog.flow.as_slice() else { return };
        let len = self.prog.phase_len(name);
        if !self.playing.get() || len <= 0.0 || played <= 0.0 || self.parts.iter().any(|p| p.play > 0.0 || (p.stop as f64) < len) {
            return;
        }
        if !self.begun.get() {
            self.tick(w, 0.0);
        }
        let into = played % len;
        // (within the player's own 1e-4 s of the phase's end the next one has begun)
        let into = if len - into <= 1e-4 { 0.0 } else { into };
        self.age.set(into);
        self.seq.set(into);
        self.last.set(w.now.get());
        self.started_at.set(w.now.get() - played);
    }

    fn step(self: &Rc<Self>, w: &World, dt: f64) {
        // The step comes from the clock, not from the pass: the set-up step stamps the start and the last time with now
        // and plays from 0 with dt 0; each later update takes dt = max(0, now - last) in doubles, sets last = now, and
        // gives the player dt as a float. An update the timeline misses is caught up at the next. The pass's dt is only
        // counted against it (CHRONO_STEPS).
        crate::vm::note_live("code", "TFTChronoSubsystem instance update");
        let first = !self.begun.replace(true);
        if first {
            // a movement part that gates a phase holds it from the set-up on
            for st in self.parts.iter().filter(|st| st.m.kind == Some("movement") && st.m.obj.get_n(crate::n!("bGatePhaseOnMovementComplete")).truthy()) {
                let gated = vname(&st.m.obj.get_n(crate::n!("GatedPhase")));
                if T::valid_name(gated) {
                    self.hold_phase(st, gated);
                }
            }
        }
        // the player's copies of the instance's tags and gates
        *self.seen_tags.borrow_mut() = self.tags.borrow().clone();
        {
            let mut gates = self.gates.borrow_mut();
            gates.retain(|(_, open)| !open.get());
            *self.seen_gates.borrow_mut() = gates.iter().map(|(p, _)| *p).collect();
        }
        if first {
            let now = w.now.get();
            // the set-up plays from 0 and ticks what has gone since the StartTime it was given; none given (within 1e-8
            // of 0): now
            let given = self.given_start.get().filter(|t| t.abs() > 1e-8);
            self.last.set(now);
            self.started_at.set(given.unwrap_or(now));
            if let Some(f) = self.on_set_up.borrow_mut().take() {
                f();
            }
            self.play(w, AskedPlay { flow: 0, start: 0.0, loops: 0, from_seek: false });
            if let Some(t) = given.filter(|_| self.playing.get()) {
                self.player_tick(w, self.rate.get() as f32 * crate::asc::pmax(now - t, 0.0) as f32);
            }
            return;
        }
        let now = w.now.get();
        let step = crate::asc::pmax(now - self.last.get(), 0.0) as f32;
        self.last.set(now);
        CHRONO_STEPS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if step as f64 != dt {
            CHRONO_STEPS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // more than rounding: the timeline missed an update and catches it up
            if (step as f64 - dt).abs() > 1e-6 {
                CHRONO_STEPS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if crate::env_once!("FE_CATCHUP").is_some() {
                    eprintln!("CATCHUP {:.4} {} step {:.6} pass dt {:.6} frame {}", now, self.cd.name.as_str(), step, dt, w.frame.get());
                }
            }
        }
        // the instance's Speed becomes the play rate before the player's tick
        self.rate.set(self.speed.get());
        if !self.playing.get() {
            return;
        }
        // FC_CHRONO also shows each step of a traced timeline: the clock, its dt, the play rate, the phase age (before
        // this step's advance) and the sequencer's age
        if self.traced() {
            eprintln!("CHRONOSTEP {:.6} {} dt {:.6} rate {:.6} speed {:.6} age {:.6} seq {:.6}", now, self.cd.name.as_str(), step, self.rate.get(), self.speed.get(), self.age.get(), self.seq.get());
        }

        // the player is given the rate x dt, a float product
        self.player_tick(w, (self.rate.get() as f32) * step);
    }

    /// The player's tick, floats: while time is left, the entry's phase takes at most what is left of it: the sequencer
    /// ticks by that much (seq_tick) and the phase's elapsed time grows by what it used. The phase is over when time is
    /// left, when it took all of the phase, or when at most 1e-4 of it is left. Then an entry that plays again
    /// (LoopCount below 0, or its count still below it: LoopCount N plays N + 1 times) counts one more and loops, held
    /// or not: a phase held by a gate that loops goes round, and the scrub tells the old phase's end after the count
    /// (Pyke's endless "LoopAnim"); any other waits while the sequencer's phase is held, else the next entry follows
    /// with the count at 0. The go-to of the entry's phase, its elapsed time 0; a phase whose gate was not walked (it
    /// stopped 1e-4 or less short of it) has its end told there, after the count: for GA_AutoAttack's Unlock
    /// (GetCurrentLoopCount > LastUnlockLoop) a loop that ends on a frame boundary 1e-4 short (Renata, Lux at attack
    /// speed 0.75: 40 frames) unlocks at the loop's end with the new count and skips the next loop's animation Unlock.
    /// Past the last entry the player is finished and stops.
    ///
    /// The frame is over, its rest lost, at the entries + 2nd tick in a row that used no time (the count before it is
    /// above the number of the flow's entries). A player marked finished before ends all the same.
    fn player_tick(self: &Rc<Self>, w: &World, time: f32) {
        let mut left = time;
        // the sequencer's ticks in a row that used nothing
        let mut idle = 0;
        while left > 0.0 && !self.finished.get() {
            let Some(&(name, loops)) = self.prog.flow.get(self.flow_at.get()) else {
                self.finished.set(true);
                break;
            };
            let rem = self.prog.phase_len(&name) as f32 - self.age.get() as f32;
            let give = if rem <= left { rem } else { left };
            let used = self.seq_tick(w, give, self.next_start());
            if !self.playing.get() {
                return;
            }
            self.age.set((used + self.age.get() as f32) as f64);
            if used > 0.0 {
                idle = 0;
            } else if idle > self.prog.flow.len() {
                break;
            } else {
                idle += 1;
            }
            left -= used;
            if self.asked_play.get().is_none() {
                let rest = rem - used;
                if !(left > 0.0 || rem <= give || (rest > 0.0 && rest <= 1e-4)) {
                    continue;
                }
                let count = self.loops_here.get();
                if loops < 0 || count < loops {
                    self.set_loops(count + 1);
                } else {
                    if self.held() {
                        break;
                    }
                    self.flow_at.set(self.flow_at.get() + 1);
                    self.set_loops(0);
                }
                let Some(&(next, _)) = self.prog.flow.get(self.flow_at.get()) else {
                    self.finished.set(true);
                    break;
                };
                self.go_to(w, 0.0, next, false);
                self.age.set(0.0);
            }
            if self.playing.get() {
                self.run_asked(w);
            }
            if !self.playing.get() {
                return;
            }
        }
        if self.finished.get() {
            self.end(w, false, false, true);
        }
    }

    /// Where the player goes after the phase playing now, on the sequencer's axis (what its tick hands the walk): the
    /// phase again while the entry loops, the next entry's, else the def's next marker; -1 none.
    fn next_start(&self) -> f32 {
        let flow = &self.prog.flow;
        let (name, loops) = flow[self.flow_at.get()];
        let next = if loops < 0 || self.loops_here.get() < loops {
            Some(name)
        } else {
            match flow.get(self.flow_at.get() + 1) {
                Some(e) => Some(e.0),
                None => self.prog.phases.get((self.phase_index(name) + 1) as usize).copied(),
            }
        };
        next.map(|n| self.phase_index(n)).filter(|i| *i >= 0).map_or(-1.0, |i| self.prog.anchors[i as usize])
    }

    /// An animation part's tick by `used` timeline time: the part's own clock runs on by (rate x the time used) / the
    /// play rate, and each of its events (EventsToFire, in the list's order) fires when old clock <= time < new clock,
    /// every step in single precision. An event on a frame's exact end fires on the next frame (the raptor's
    /// LaunchAttack at 0.4 s at attack speed 0.8).
    fn tick_anim(&self, w: &World, st: &Rc<ModState>, used: f32) {
        let (r, p, old) = (self.anim_rate(st), self.rate.get() as f32, st.clock.get());
        let now = if p != 0.0 { old + (r * used) / p } else { old };
        // FC_CHRONO also shows each animation part's clock step of a traced timeline (old, new, its rate, its events)
        if self.traced() {
            eprintln!("CHRONOANIM {:.6} {} clock {:.6} -> {:.6} r {:.6} used {:.6} len {:.6} events {:?}", w.now.get(), self.cd.name.as_str(), old, now, r, used, st.m.length, st.m.events.iter().map(|(n, t)| (n.as_str().to_string(), *t)).collect::<Vec<_>>());
        }
        // (what the events do cannot start this part again inside its own tick)
        st.clock.set(now);
        for (name, t) in &st.m.events {
            if old <= *t && *t < now {
                self.tell_begin(w, *name);
                if !self.playing.get() {
                    return;
                }
            }
        }
    }

    /// A multi-trigger part (TFTChronoModuleMultiTriggerEvent) brings its count up to `upto`: when upto differs from
    /// the count and is not below it, each missing trigger is a part event begin of MultiTriggerEventName and the count
    /// + 1.
    fn multi_fire(&self, w: &World, st: &ModState, name: Name, upto: i32) {
        while st.triggers.get() < upto {
            self.tell_begin(w, name);
            st.triggers.set(st.triggers.get() + 1);
        }
    }

    /// A multi-trigger part's tick: the time it has played, min(age, StopTime) - PlayTime (0 before its PlayTime), over
    /// the interval (StopTime - PlayTime) / (NumTriggers - 1), floored: the count is brought up to that. The play's
    /// trigger counts as the first, so the tick's floor fires nothing at the first interval: with 3 triggers one fires
    /// at the PlayTime and the other two at the StopTime (the tick there, then the stop's: part_stop).
    fn multi_tick(&self, w: &World, st: &ModState) {
        let Some((name, n)) = st.m.multi else { return };
        self.multi_fire(w, st, name, floor_i32(self.played(st) / multi_interval(st, n)));
    }

    /// How long a part has played: the sequencer's age held to its window, less its PlayTime.
    fn played(&self, st: &ModState) -> f32 {
        let age = self.seq.get() as f32;
        if st.play < age {
            age.min(st.stop) - st.play
        } else {
            0.0
        }
    }

    /// The share of its window it has played (an empty window counts as 1 s long).
    fn played_share(&self, st: &ModState) -> f32 {
        let window = st.stop - st.play;
        self.played(st) / if window != 0.0 { window } else { 1.0 }
    }

    /// How long a part has played now (played), by its module.
    pub fn part_age(&self, m: &Rc<Module>) -> f32 {
        self.parts.iter().find(|st| Rc::ptr_eq(&st.m, m)).map_or(0.0, |st| self.played(st))
    }
}

/// A flight still in the air: a live actor, not back in its pool.
fn in_flight(p: &ObjRef) -> bool {
    p.ext::<crate::natives_tft::ProjectileN>().is_some_and(|pr| pr.on_part())
}

/// A flight taken out of the world.
fn destroy_flight(w: &World, p: &ObjRef) {
    if let Some(pr) = p.ext::<crate::natives_tft::ProjectileN>().filter(|pr| pr.on_part()) {
        pr.destroy(w);
        pr.open_gate(); // the part's own clean-up takes its gate off too
    }
}

#[cfg(test)]
mod tests {
    use super::{stop_capped, CHRONO_MAX_STOPPED};

    /// A stopping instance held by a persisting flight is finished 10 s after its stop time. With no stop time written
    /// it waits for its parts alone.
    #[test]
    fn a_stopping_instance_waits_at_most_ten_seconds() {
        assert_eq!(CHRONO_MAX_STOPPED, 10.0);
        let stop = 1349.7334037274122;
        assert!(!stop_capped(Some(stop), stop + 9.999));
        assert!(!stop_capped(Some(stop), stop + 10.0));
        assert!(stop_capped(Some(stop), stop + 10.0 + 1e-9));
        assert!(!stop_capped(None, stop + 100.0));
        assert!(!stop_capped(Some(0.0), 100.0));
    }
}

/// A multi-trigger part's interval (StopTime - PlayTime) / (NumTriggers - 1), floats.
fn multi_interval(st: &ModState, n: i32) -> f32 {
    (st.stop - st.play) / (n - 1) as f32
}

/// A float floored to int: (int)x - (x < (float)(int)x).
fn floor_i32(x: f32) -> i32 {
    let i = x as i32;
    i - ((x < i as f32) as i32)
}
