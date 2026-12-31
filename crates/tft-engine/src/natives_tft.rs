//! The native functions the fight's scripts call: subsystems, targeting and paths, the range test, the move task, the
//! timeline task, projectiles, curve tables.

use std::cell::{Cell, RefCell};
use crate::fx::HashSet;
use std::rc::Rc;

use crate::fx::IndexMap;

use crate::asc::{self, *};
use crate::board::{choose_target, find_path, hexdist, py_hypot, Cand, Pt, Src};
use crate::chrono::{Module, Player};
use crate::n;
use crate::natives_gas::{add_task_ticker, new_task, target_data, targets_of, TargetData};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::vm::Ctx;
use crate::world::{Ticker, World};

fn actor(o: &ObjRef) -> Option<ExtRef> {
    actor_ext(o)
}

macro_rules! act {
    ($e:expr) => {
        $e.actor().unwrap()
    };
}

// ---------------------------------------------------------------- reach, targets, paths
/// IsWithinAttackableRange: both live and unpooled, both in the same combat, and their distance on the ground below the
/// attack range's (`BoardData::in_reach`). No hex is asked of either. The target must be in the running fight
/// (in_running_combat); the attacker need only be listed, so one that died still passes (a unit that dies during its spell's
/// dash can still be given the unit in its reach), while one on the waiting list does not.
pub fn in_reach(w: &World, a: &ObjRef, b: Option<&ObjRef>) -> bool {
    let Some(b) = b else { return false };
    let (Some(ea), Some(eb)) = (actor(a), actor(b)) else { return false };
    let (x, y) = (act!(ea), act!(eb));
    if x.destroyed.get() || y.destroyed.get() || !in_running_combat(b) {
        return false;
    }
    let one = match (x.board(), y.board()) {
        (Some(p), Some(q)) => Rc::ptr_eq(&p, &q) && !p.off_list(a),
        _ => false,
    };
    if !one {
        return false;
    }
    w.grid.in_reach(x.pos.get(), y.pos.get(), x.asc.value(n!("AttackRange")))
}

pub fn targetable(u: &ObjRef, v: &ObjRef) -> bool {
    if Rc::ptr_eq(u, v) {
        return false;
    }
    let (Some(eu), Some(ev)) = (actor(u), actor(v)) else { return false };
    let (a, b) = (act!(eu), act!(ev));
    !b.left.get() && b.coord.get().is_some() && b.team.get() != a.team.get() && !b.dead() && !b.asc.tags.has(n!("Combat.Status.UntargetableByEnemies"))
}

/// The auto-attack rule's candidate test, in order: in the source's running combat, on the board, an enemy, without
/// Damage.Status.Dead. It does not test untargetability: an untargetable enemy is still a candidate, ranked after every
/// targetable one (board::compare_main's first key).
/// An actor added while the combat runs is no candidate until the combat update merges it (Board::pending).
pub fn rule_candidate(u: &ObjRef, v: &ObjRef) -> bool {
    if Rc::ptr_eq(u, v) {
        return false;
    }
    let (Some(eu), Some(ev)) = (actor(u), actor(v)) else { return false };
    let (a, b) = (act!(eu), act!(ev));
    !b.left.get() && b.coord.get().is_some() && b.team.get() != a.team.get() && !b.dead() && !b.board().is_some_and(|bd| bd.off_list(v))
}

fn blocked_of(board: &crate::world::Board, u: &ObjRef) -> HashSet<Pt> {
    board
        .alive()
        .iter()
        .filter(|v| !Rc::ptr_eq(v, u))
        .filter_map(|v| actor(v).and_then(|e| act!(e).coord.get()))
        .collect()
}

thread_local! {
    /// The engine's target decisions while board::COMPARES is on: one JSON per rule run.
    pub static TARGET_EVENTS: std::cell::RefCell<Vec<serde_json::Value>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The begin and end overlaps as they are told (ProjectileN::touch / untouch), while Some: (world time, the projectile's
    /// owner key, the actor's key, begin, the part's name and the projectile object's name).
    pub static OVL_LOG: std::cell::RefCell<Option<Vec<(f64, String, String, bool, String)>>> = const { std::cell::RefCell::new(None) };
}

/// TFTAutoAttackTargetRule's keep test of the current target: the candidate test (rule_candidate), neither
/// Combat.Status.DeprioritizedForAttacks nor Combat.Status.UntargetableByEnemies, and in reach (the ground distance below
/// the attack range's world reach). Ok: kept; Err: the first test that fails.
pub fn aa_keep_test(w: &World, u: &ObjRef, old: &ObjRef) -> Result<(), &'static str> {
    if !rule_candidate(u, old) {
        return Err("not a candidate (dead, gone or an ally)");
    }
    let has = |t: Name| actor(old).map_or(false, |x| act!(x).asc.tags.has(t));
    if has(n!("Combat.Status.DeprioritizedForAttacks")) {
        return Err("deprioritized for attacks");
    }
    if has(n!("Combat.Status.UntargetableByEnemies")) {
        return Err("untargetable by enemies");
    }
    if !in_reach(w, u, Some(old)) {
        return Err("out of reach");
    }
    Ok(())
}

/// The auto-attack rule's search inputs for a unit on its hex: the source, the candidates (the grid's actors passing the
/// candidate test, in the grid's slot order), the candidates' objects (Cand.key is the index) and the hexes the path search
/// treats as taken. None: the unit has no board.
pub fn aa_rule_inputs(w: &World, u: &ObjRef) -> Option<(Src, Vec<Cand>, Vec<ObjRef>, HashSet<Pt>)> {
    let e = actor(u).unwrap();
    let a = act!(e);
    let board = a.board()?;
    // The source's hex is its current slot when it has one, else its previous slot: the hex it held before its last change
    // of hex. A death takes the unit off the grid, so a dead unit keeps the hex it died on. The candidate's hex distance is
    // measured from that slot.
    // From the previous slot (and from none) no path is searched: the path length is the hex distance (0 with neither slot):
    // board::Src::on_slot
    let coord = a.coord.get().or_else(|| a.prev_coord.get());
    let on_slot = a.coord.get().is_some();
    let grid = &w.grid;
    let mut enemies: Vec<ObjRef> = board.alive().into_iter().filter(|v| rule_candidate(u, v)).collect();
    let idx = |v: &ObjRef| {
        let c = actor(v).and_then(|x| act!(x).coord.get()).unwrap();
        c.0 * grid.cols + c.1
    };
    enemies.sort_by_key(|v| idx(v));
    let blocked = blocked_of(&board, u);
    // (all of the root's rotation: a ghoul out of its leap still looks down, and who is thrown up is not in front of it)
    let f = a.tilt.get().map_or_else(|| a.forward.get(), crate::rotation::forward);
    let src = Src { range: a.asc.value(n!("AttackRange")), coord, on_slot, loc: [a.pos.get().0, a.pos.get().1, a.pos_z.get()], forward: [f.0, f.1, f.2] };
    let cands: Vec<Cand> = enemies
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let ev = actor(v).unwrap();
            let x = act!(ev);
            Cand {
                coord: x.coord.get(),
                // the root's height (its lift; the board's own height cancels), for the 3-D distance: a unit hanging in the
                // air is farther away than one standing at the same place
                loc: [x.pos.get().0, x.pos.get().1, x.pos_z.get()],
                threat: x.asc.value_or(n!("Threat"), 100.0),
                untarget: x.asc.tags.has(n!("Combat.Status.UntargetableByEnemies")),
                deprior: x.asc.tags.has(n!("Combat.Status.DeprioritizedForAttacks")),
                id: x.actor_id.get() as f64,
                key: i,
            }
        })
        .collect();
    Some((src, cands, enemies, blocked))
}

/// A live unit standing on a hex of that board.
pub fn same_grid(board: &Rc<crate::world::Board>, v: &ObjRef) -> bool {
    actor(v).is_some_and(|e| !act!(e).destroyed.get() && act!(e).coord.get().is_some() && act!(e).board().is_some_and(|b| Rc::ptr_eq(&b, board)))
}

/// What the auto-attack target rule names for the unit as things stand: (target or None, the reach it was found at; None
/// when the old target is kept).
pub fn name_target(w: &World, u: &ObjRef) -> (Option<ObjRef>, Option<f64>) {
    aa_rule_pick(w, u, false)
}

/// TFTAutoAttackTargetRule's run for a unit on its hex: with bIgnoreExistingAATarget the saved target is left aside; else it
/// is kept when aa_keep_test passes; otherwise the search (choose_target). (pick, the radius the search ended at; None when
/// the current target is kept).
pub fn aa_rule_pick(w: &World, u: &ObjRef, ignore_existing: bool) -> (Option<ObjRef>, Option<f64>) {
    let e = actor(u).unwrap();
    let a = act!(e);
    let Some(board) = a.board() else { return (None, Some(0.0)) };
    // the current target is read only when saved in this round (asc.rs set_target): a target carried from an earlier round
    // is never kept
    // a source on the pending list is not in combat for the keep test: its target of this round is kept when both stand on
    // the same grid, with no other test
    let pending = board.off_list(u);
    if !ignore_existing && a.target_round.get() == crate::natives_gas::round_index_now(w) {
        if let Some(old) = a.target() {
            if if pending { same_grid(&board, &old) } else { aa_keep_test(w, u, &old).is_ok() } {
                return (Some(old), None);
            }
        }
    }
    // the search finds no combat and no grid for a source still on the pending list: nobody
    if pending {
        return (None, Some(0.0));
    }
    let grid = &w.grid;
    let Some((src, cands, enemies, blocked)) = aa_rule_inputs(w, u) else { return (None, Some(0.0)) };
    let n0 = crate::board::COMPARES.with(|c| c.borrow().as_ref().map(|v| v.len()));
    let (chosen, radius) = choose_target(&src, &cands, grid, &blocked);
    if let Some(n0) = n0 {
        // this decision's compares, one entry per candidate
        let rec = |r: &crate::board::Record| {
            serde_json::json!({"actor": enemies[r.actor].name.as_str(), "pd": r.pd, "hd": r.hd, "d3": r.d3, "facing": r.facing,
                "threat": r.threat, "current": r.existing as u8, "deprior": r.deprior as u8, "slot": [r.coord.0, r.coord.1]})
        };
        let compares: Vec<serde_json::Value> = crate::board::COMPARES.with(|c| {
            c.borrow().as_ref().map_or_else(Vec::new, |v| {
                v[n0..].iter().map(|(site, res, best, cand)| serde_json::json!({"site": site, "result": res, "best": best.as_ref().map(rec), "cand": rec(cand)})).collect()
            })
        });
        let t = w.now.get() - board.start.get();
        TARGET_EVENTS.with(|e| e.borrow_mut().push(serde_json::json!({"t": t, "chooser": u.name.as_str(), "chosen": chosen.map(|i| enemies[i].name.as_str().to_string()), "radius": radius, "compares": compares})));
    }
    if crate::env_once!("FC_TIE").is_some() {
        note_tie(w, u, &src, &cands, &enemies, &blocked, chosen, radius);
    }
    (chosen.map(|i| enemies[i].clone()), Some(radius))
}

/// FC_TIE (development, stderr): a pick among enemies alike on every key before the facing, one of them at an exact right
/// angle: the world time, the unit, its target before, the pick, and each one's facing number, actor id and hex.
#[allow(clippy::too_many_arguments)]
fn note_tie(w: &World, u: &ObjRef, src: &Src, cands: &[Cand], enemies: &[ObjRef], blocked: &HashSet<Pt>, chosen: Option<usize>, radius: f64) {
    let fwd = crate::board::game_forward(src.forward);
    let all: Vec<_> = cands.iter().filter_map(|c| crate::board::cand_record(src, &fwd, c, &w.grid, blocked, radius)).collect();
    let Some(best) = chosen.and_then(|i| all.iter().find(|r| r.actor == i)) else { return };
    let like = |r: &&crate::board::Record| r.untarget == best.untarget && r.deprior == best.deprior && r.pd == best.pd && r.hd == best.hd && (r.d3 - best.d3).abs() <= 10.0 && (r.threat - best.threat).abs() <= 1e-8;
    let tied: Vec<_> = all.iter().filter(like).collect();
    if tied.len() < 2 || !tied.iter().any(|r| r.facing.abs() < 1e-3) {
        return;
    }
    let e = actor(u).unwrap();
    let a = act!(e);
    let list: Vec<String> = tied.iter().map(|r| format!("{} {:e} id{} {:?}", enemies[r.actor].name, r.facing, r.id, r.coord)).collect();
    // (then every input with all its digits: the unit's place and way, each one's place, the rotation layers)
    let (p, f) = (a.pos.get(), a.forward.get());
    let places: Vec<String> = tied.iter().filter_map(|r| actor(&enemies[r.actor]).map(|e| act!(e).pos.get())).map(|p| format!("{:e} {:e}", p.0, p.1)).collect();
    let layers: Vec<String> = a.rot_layers.borrow().iter().map(|x| format!("p{} s{} {:?} from {:e} to {:e} out {:e} w {:e} q{:?}", x.prio, x.state, x.mode, x.from, x.to, x.out, x.w, x.out_q)).collect();
    eprintln!("TIE {:.4} {} yaw {:.13} had {} took {} | {} || at {:e} {:e} way {:e} {:e} ; {} ; {}", w.now.get(), u.name, fwd[1].atan2(fwd[0]).to_degrees(), a.target().map_or("-".into(), |t| t.name.to_string()), enemies[best.actor].name, list.join(" | "), p.0, p.1, f.0, f.1, places.join(" , "), layers.join(" , "));
}

/// Is the unit in a running combat: a running fight whose main list holds it, not taken out, and it has Combat.InCombat; a
/// unit on the pending list is not.
pub fn in_running_combat(u: &ObjRef) -> bool {
    let Some(e) = actor(u) else { return false };
    let a = act!(e);
    !a.left.get()
        && a.asc.tags.has(n!("Combat.InCombat"))
        && a.board().is_some_and(|b| b.state.get() == 1 && !b.off_list(u) && b.units.borrow().iter().any(|x| Rc::ptr_eq(x, u)))
}

/// The targeting component's face-target turn (FaceTarget; also on a store of a CHANGED target that is to be faced): with no
/// valid target the face move is cancelled; else a new move replaces it: toward the target actor (followed while it turns),
/// Priority 3, Duration 0.15, BlendIn 0, BlendOut 0.15, rotation only and persisting it (world::request_rotation). Its layer
/// is below a step's (4): while a step's layer holds, the unit faces its way.
/// The turn is eased over the Duration, 0.15 s, whatever the angle. With its target actor the move never arrives: it follows
/// the target, place by place, until it is cancelled or replaced (world::RotMode::Face).
pub fn face_target(w: &World, u: &ObjRef, target: &ObjRef) {
    let (Some(e), Some(t)) = (actor(u), actor(target)) else { return };
    let a = act!(e);
    // an owner in no running combat has its face move cancelled and asks for none
    if !in_running_combat(u) {
        if crate::env_once!("FC_JOINS").is_some() {
            eprintln!("NO FACE {:.3} {} left {} tag {} state {:?} off {:?}", w.now.get(), u.name, a.left.get(), a.asc.tags.has(n!("Combat.InCombat")), a.board().map(|b| b.state.get()), a.board().map(|b| (b.off_list(u), b.units.borrow().iter().any(|x| Rc::ptr_eq(x, u)))));
        }
        cancel_face(w, u);
        return;
    }
    let p = act!(t).pos.get();
    let d = (p.0 - a.pos.get().0, p.1 - a.pos.get().1);
    // A way within 1e-4 per axis gives no target rotation: it stays the identity, yaw 0. So a unit facing a target that
    // stands where it stands itself (it landed on a unit it killed) turns to yaw 0; it does not keep its own way.
    let to = if d.0.abs() > 1e-4 || d.1.abs() > 1e-4 {
        d.1.atan2(d.0)
    } else {
        0.0
    };
    let tt = World::TURN_TIME;
    let r = crate::world::RotRequest { prio: 3, mode: crate::world::RotMode::Face { ease: true }, to, turn: 0.0, dur: tt, blend_in: 0.0, blend_out: tt, persist: true, part: None, track: Some(target) };
    let id = crate::world::request_rotation(a, w.now.get(), r, a.face_move.get());
    a.face_move.set(id);
    others_in_call(w, u, None);
}

/// FaceTarget with no current target: the face move is cancelled (not at once: it blends out over its BlendOut) and no new
/// one is asked.
pub fn cancel_face(w: &World, u: &ObjRef) {
    let Some(e) = actor(u) else { return };
    let a = act!(e);
    let id = a.face_move.get();
    if id != 0 {
        crate::world::cancel_rotation(a, w.now.get(), id, false);
        a.face_move.set(0);
        others_in_call(w, u, None);
    }
}

/// The end of a target's store that was told (SetCurrentCharacterTarget, when the target is to be faced): the unit turns to
/// its target; with none its face move is cancelled. It takes the target the component holds by then: who was told may have
/// put another there (Olaf taunts K'Sante in his spell, whose script gives him his old target back as it hears of the new
/// one).
pub(crate) fn face_stored(w: &World, u: &ObjRef) {
    match actor(u).and_then(|e| act!(e).target()) {
        Some(t) => face_target(w, u, &t),
        None => cancel_face(w, u),
    }
}

/// SetSavedActorTargetWithRules with the auto-attack rule. With `face` the unit turns to its target when the store was told
/// (face_stored).
pub fn pick_target(w: &World, u: &ObjRef, face: bool) {
    let e = actor(u).unwrap();
    let a = act!(e);
    let Some(board) = a.board() else { return };
    if a.coord.get().is_none() {
        if !a.left.get() && u.props().get(&n!("@off_grid")).map_or(false, |v| v.truthy()) {
            crate::ride::pick_target_off_grid(w, u, face); // fighting off its hex (ride.rs)
        }
        return;
    }
    u.set(n!("@by_rules"), Value::Bool(true));
    let (chosen, _) = name_target(w, u);
    save_way(w, u, Some(&board), chosen.as_ref());
    // (a target that was there, saved in this round: nothing is told, no turn)
    if a.set_target(w, chosen.clone()) && face {
        face_stored(w, u);
    }
}

/// The way SetCurrentCharacterTarget saves with a target, a new one or the one there: the first step and the length of the
/// shortest way from hex to hex, at the attack range and one hex more each time until there is a step. The places are not
/// asked: a target whose body is in reach while it flies to a hex far off has a way to it (Ahri, whose move ability takes
/// the saved step without a reach test, starts after Akali in the middle of her leap).
fn save_way(w: &World, u: &ObjRef, board: Option<&Rc<crate::world::Board>>, target: Option<&ObjRef>) {
    let e = actor(u).unwrap();
    let a = act!(e);
    a.next_node.set(None);
    a.path_distance.set(-1);
    let (Some(board), Some(from), Some(to)) = (board, a.coord.get(), target.and_then(actor).and_then(|t| act!(t).coord.get())) else { return };
    let grid = &w.grid;
    let most = grid.slot_size * hexdist((0, 0), (grid.rows, grid.cols)) as f64;
    let mut radius = pmin(grid.reach(a.asc.value(n!("AttackRange"))), most);
    let (p, q) = (grid.position(from), grid.position(to));
    if py_hypot(p.0 - q.0, p.1 - q.1) <= radius {
        a.path_distance.set(0); // (its own hex will do, at every range)
        return;
    }
    let blocked = blocked_of(board, u);
    while radius <= most {
        let (d, steps) = find_path(grid, &blocked, from, to, radius);
        a.path_distance.set(d);
        if let Some(s) = steps.first() {
            a.next_node.set(Some(*s));
            break;
        }
        radius += grid.slot_size;
    }
}

/// The targeting component's own "set current target".
pub fn save_target(w: &World, u: &ObjRef, target: Option<ObjRef>, face: bool) {
    let e = actor(u).unwrap();
    let a = act!(e);
    let target = target.filter(is_actor);
    u.set(n!("@by_rules"), Value::Bool(false));
    // the face turn (after the store) is made whenever the store was told (ActorN::set_target) and `face` is set; the hexes
    // gate only the path search. A target off the grid (a unit that just died) is faced too.
    save_way(w, u, a.board().as_ref(), target.as_ref());
    if a.set_target(w, target.clone()) && face {
        face_stored(w, u);
    }
}

fn coord_struct(c: Option<Pt>) -> Value {
    let c = c.unwrap_or((-1, -1));
    st(&[("Row", int(c.0 as i64)), ("Col", int(c.1 as i64))])
}

// ---------------------------------------------------------------- moving one hex
pub struct MoveToCoord {
    base: TaskBase,
    unit: ObjRef,
    goal: Pt,
    speed: f64,
    a: Cell<(f64, f64)>,
    b: Cell<(f64, f64)>,
    /// the height it starts from (a unit a script's SetLocation left in the air); it ends on the hex
    za: Cell<f64>,
    t0: Cell<f64>,
    t1: Cell<f64>,
    /// its rotation layer (world::RotLayer id; 0 none)
    rot: Cell<u64>,
    /// the task ended before its move arrived: the move glides on alone (cleanup)
    orphan: Cell<bool>,
}
crate::task_obj!(MoveToCoord, "MoveToCoord");

fn on_grid(w: &World, c: Pt) -> bool {
    c.0 >= 0 && c.0 < w.grid.rows && c.1 >= 0 && c.1 < w.grid.cols
}

impl Task for MoveToCoord {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let Some(e) = actor(&self.unit) else { return };
        let u = act!(e);
        let blocked = match u.board() {
            Some(b) => blocked_of(&b, &self.unit),
            None => HashSet::default(),
        };
        if !on_grid(w, self.goal) || blocked.contains(&self.goal) || u.coord.get().is_none() {
            // FC_STEPFAIL (stderr, a diagnostic): a refused step, its goal and who holds it
            if crate::env_once!("FC_STEPFAIL").is_some() {
                let who: Vec<String> = u.board().map(|b| b.all_units().iter().filter(|x| actor(x).is_some_and(|e| act!(e).coord.get() == Some(self.goal) || act!(e).shown.get() == Some(self.goal))).map(|x| x.name.as_str().to_string()).collect()).unwrap_or_default();
                eprintln!("STEPFAIL {:.4} {} goal {:?} blocked {} who {:?}", w.now.get(), u.key.as_str(), self.goal, blocked.contains(&self.goal), who);
            }
            self.base.fire(w, n!("OnFailure"), &[]);
            task_end(w, &*self);
            return;
        }
        // the step's move takes the grid component's move handle: a roaming move there is cancelled (roaming.rs:
        // OnInterrupted), and a grid move not yet applied is replaced (natives_board.rs PendingTeleport)
        crate::roaming::interrupt(w, &self.unit);
        self.unit.props_mut().shift_remove(&n!("@pending_teleport"));
        self.a.set(u.pos.get());
        self.za.set(u.pos_z.get());
        self.b.set(w.centre_for(u.board().as_ref(), self.goal));
        self.t0.set(w.now.get());
        let (a, b) = (self.a.get(), self.b.get());
        // (the step's mode has the fixed-speed mode's end time: its way in 3-D)
        self.t1.set(w.now.get() + way3(b.0 - a.0, b.1 - a.1, self.za.get()) / pmax(self.speed, 1e-6));
        let old = u.coord.get().unwrap();
        if u.shown.get().is_none() {
            u.shown.set(Some(old));
        }
        u.set_coord(w, Some(self.goal)); // the hex is claimed at once, the old one is free at once
        u.loc_live.set(true); // the step's move persists its location (the location store holds it)
        u.next_node.set(None);
        // no army refresh for a step: it follows a move between army locations, and a step on the board changes none. (Ionic
        // Spark's tracker takes an enemy a little after its step: the walk from taking the hex to touching the ball.)
        // MoveToCoordFixedSpeed: the step is a fixed-speed move request with a blended rotation (Priority 4, BlendIn 0,
        // BlendOut 0.15, persisting location and rotation, the rotation blended in over 0.15) that replaces the component's
        // last grid move: its rotation turns from where the unit faced to the step's way over 0.15 s and holds after it
        // until the next move replaces it (world::request_rotation). The location is a straight line (FixedSpeed: lerp, no
        // easing).
        // A step of no way asks its move all the same, whose mode writes no rotation (1e-4 or less on both axes); the snap's
        // request lets that layer go in the same call, at once (RotLayer::weight: no Duration)
        let d = (b.0 - a.0, b.1 - a.1);
        let nowhere = d.0.abs() <= 1e-4 && d.1.abs() <= 1e-4;
        // (straight down the root is turned nose down: its capsule hears of it from the rotation it had before the request)
        let before = (nowhere && self.za.get().abs() > 1e-4).then(|| crate::world::Transform::of(&self.unit)).flatten();
        {
            let t = World::TURN_TIME;
            let mode = if nowhere { crate::world::RotMode::StepNowhere { way: [d.0, d.1, -self.za.get()] } } else { crate::world::RotMode::Step };
            let r = crate::world::RotRequest { prio: 4, mode, to: crate::bionic::atan2(d.1, d.0), turn: t, dur: self.t1.get() - self.t0.get(), blend_in: 0.0, blend_out: t, persist: true, part: None, track: None };
            let id = crate::world::request_rotation(u, w.now.get(), r, u.step_move.get());
            u.step_move.set(id);
            self.rot.set(id);
        }
        // (a step still on its way holds the handle: another one's pull takes the unit in the middle of its own step)
        let replaced = take_step(w, &self.unit);
        self.unit.set(n!("@step"), int(Rc::as_ptr(&self) as *const u8 as usize as i64));
        w.part::<StepTasks>("step tasks").0.borrow_mut().insert(u.key, Rc::downgrade(&self.base.obj()));
        let (key, goal) = (u.key, self.goal);
        w.emit("move", || serde_json::json!({"unit": key.as_str(), "to": [goal.0, goal.1], "frm": [old.0, old.1]}));
        // the move request registers the unit's movement component with the movement handler (World::move_register)
        w.move_register(key);
        add_task_ticker(w, self.clone(), false);
        others_in_call_from(w, &self.unit, None, before);
        // the request updates and evaluates the move in its call: a unit that stands on the hex already has arrived there (a
        // way of no time is over at its start), so the snap to the hex and OnMovementComplete come inside the task's
        // Activate (Mordekaiser's claw pulling a unit that has nowhere to go)
        if self.t1.get() - self.t0.get() <= 1e-8 && self.t1.get() <= w.now.get() {
            self.arrive(w, location_held(w, &self.unit, 4), true);
        }
        // a step's Activate asks on the grid component's one handle, and the request ends by cancelling the move that was
        // held there (not at once, evaluated), after the new one's update and evaluate: the old step's task hears its end as
        // not completed (no hex, OnMovementComplete, the task's end). Mordekaiser's claw pulling a unit on its way is such a
        // case.
        if let Some(old) = replaced {
            step_cancelled(w, &old);
        }
    }
    fn mover(&self) -> Option<Name> {
        actor(&self.unit).map(|e| act!(e).key)
    }
    fn cleanup(&self, w: &World) {
        let me = self as *const Self as *const u8 as usize as i64;
        let mine = matches!(self.unit.props().get(&n!("@step")), Some(Value::Int(i)) if *i == me);
        // a step that is ended before it arrives leaves its move alone: it glides on to the hex and arrives with no snap and
        // no handler, unless the next grid move on the handle cancels it first (cancel_step). Its layers hold until that
        // next grid move replaces them. An arrived step's layer has begun its blend-out already (tick_task).
        let gliding = actor(&self.unit).is_some_and(|e| !act!(e).destroyed.get()) && w.now.get() < self.t1.get() - 1e-9;
        if mine && gliding && !self.orphan.get() {
            self.orphan.set(true);
            self.base.ticking.set(true); // the ticker stays (World prunes non-ticking tickers at the frame's end)
            return;
        }
        if mine {
            self.unit.props_mut().shift_remove(&n!("@step"));
            if let Some(e) = actor(&self.unit) {
                w.part::<StepTasks>("step tasks").0.borrow_mut().remove(&act!(e).key);
            }
        }
    }

    fn tick_task(&self, w: &World, _dt: f64) {
        let Some(e) = actor(&self.unit) else { return };
        let u = act!(e);
        // (a step whose move another grid move replaced ended in that request: cancel_step)
        u.shown.set(u.coord.get());
        // a step is a Priority 4 move: a higher timeline move hides its place (location_held)
        let held = location_held(w, &self.unit, 4);
        if w.now.get() >= self.t1.get() - 1e-9 {
            self.arrive(w, held, false);
        } else {
            let (t0, t1) = (self.t0.get(), self.t1.get());
            let k = mode_share(eased_percent(w.now.get(), t0, t1, 0), t0, t1);
            let (a, b) = (self.a.get(), self.b.get());
            let p = (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k);
            let z = crate::world::in_world([self.za.get(), 0.0], |[a, b]| a + (b - a) * k);
            if held {
                grid_moved_to(w, &self.unit, p, z);
            } else {
                crate::world::root_place(u, p, if self.za.get() != 0.0 { z } else { u.pos_z.get() });
            }
        }
    }
}

impl MoveToCoord {
    /// The step's move is over: its place, its completed event and what hears it. `in_call`: found over by its request's own
    /// update, whose evaluate hands the event on there and then.
    fn arrive(&self, w: &World, held: bool, in_call: bool) {
        let Some(e) = actor(&self.unit) else { return };
        let u = act!(e);
        {
            if !held {
                // (its start and the way: from a hair beside a hex a last bit can stay)
                let (p, z) = crate::world::moved((self.a.get(), self.za.get()), (self.b.get(), 0.0));
                crate::world::root_place(u, p, if self.za.get() != 0.0 { z } else { u.pos_z.get() });
            } else {
                // its arrived move persists its location with full weight until it is cancelled: the step's end shows once
                // the higher layer goes, as a held grid teleport's (a Pentakill Ghoul that steps under its spawn ceremony's
                // persisting Priority 9 layer)
                crate::natives_board::hold_place(w, &self.unit, self.b.get());
            }
            self.base.ticking.set(false);
            // The step's completion: the move queues a "completed" event when it arrives; the evaluate's end hands it on (a
            // cancelled move's says it was not completed). The task's handler then, only when completed, puts the unit on
            // its own hex with a new grid move (a teleport: Priority 4, Duration 0, no blends, location only, persisting it)
            // through the same handle as the step, so the step's move is cancelled, not at once: its layers blend out over
            // its BlendOut (0.15 s). The unit turns from its step's way back to the layers below (its face-target turn) in
            // those 0.15 s. After that the handler broadcasts the task's pin and ends the task. A step ended before it
            // arrives has no such handler call: its layer holds until the next grid move replaces it.
            // the move's completed event: the event stream's arrival, in the update
            crate::events::emit(|| crate::events::Ev::new(w.now.get(), u.key.as_str(), crate::events::ARRIVE, "move", 0.0, 0.0, ""));
            if self.orphan.get() {
                // no task to hear it: no snap, no OnMovementComplete; the handle keeps the arrived move
                self.orphan.set(false);
                self.cleanup(w);
                return;
            }
            // the event reaches the task's handler in the unit's evaluate (World::move_event)
            let obj = self.base.obj();
            let told: Box<dyn FnOnce(&World)> = Box::new(move |w: &World| {
                let Some(t) = obj.ext::<MoveToCoord>() else { return };
                let Some(e) = actor(&t.unit) else { return };
                let u = act!(e);
                // the completion handler's snap to the hex: a teleport move request that arrives inside it, made only when
                // the unit's grid component names a slot of its grid that holds the unit (natives_board::own_slot); no snap:
                // no request, so the step's arrived move and its rotation hold until the next move on the handle replaces
                // them
                if crate::natives_board::own_slot(w, &t.unit).is_ok() {
                    let id = t.rot.replace(0);
                    if id != 0 && u.step_move.get() == id {
                        u.step_move.set(0);
                        crate::world::cancel_rotation(u, w.now.get(), id, false);
                    }
                    crate::events::teleport(w.now.get(), u.key.as_str());
                }
                t.base.fire(w, n!("OnMovementComplete"), &[]);
                task_end(w, &*t);
            });
            if in_call {
                told(w);
            } else {
                w.move_event(u.key, told);
            }
        }
    }
}

/// The running step's task of each unit (the grid component's move handle holds its move): cancel_step.
#[derive(Default)]
pub struct StepTasks(RefCell<crate::fx::HashMap<Name, std::rc::Weak<Obj>>>);

/// Another grid move through the grid component's handle replaces the running step: ResetLocationToCurrentCoord and
/// TFTMovementLibrary::SetLocation (natives_board.rs). The request cancels the handle's old move (not at once, evaluated): a
/// move not yet arrived gets a "cancelled" event, blends out from now, and its delegate is told there and then, inside the
/// movement walk or outside it. The step task's handler, told that it was not completed, puts the unit on no hex, broadcasts
/// OnMovementComplete and ends: the step's ability ends inside the request.
pub fn cancel_step(w: &World, unit: &ObjRef) {
    end_walk(w, unit);
    if !matches!(unit.props().get(&n!("@step")), Some(Value::Int(_))) {
        return;
    }
    let Some(e) = actor(unit) else { return };
    let u = act!(e);
    let id = u.step_move.replace(0);
    if id != 0 {
        crate::world::cancel_rotation(u, w.now.get(), id, false);
    }
    if let Some(old) = take_step(w, unit) {
        step_cancelled(w, &old);
    }
}

/// The running step's move leaves the handle and moves its unit no more: its task, if that still waits for the move's end.
fn take_step(w: &World, unit: &ObjRef) -> Option<Rc<Obj>> {
    let Some(Value::Int(step)) = unit.props().get(&n!("@step")).cloned() else { return None };
    unit.props_mut().shift_remove(&n!("@step"));
    let obj = w.part::<StepTasks>("step tasks").0.borrow_mut().remove(&act!(actor(unit)?).key).and_then(|x| x.upgrade())?;
    let t = obj.ext::<MoveToCoord>()?;
    if Rc::as_ptr(&t) as *const u8 as usize as i64 != step {
        return None;
    }
    t.rot.set(0);
    t.base.ticking.set(false);
    // (a move whose task is gone: cancelled, nobody told)
    (!t.orphan.replace(false)).then_some(obj)
}

/// The task hears that its move was cancelled.
fn step_cancelled(w: &World, task: &Rc<Obj>) {
    let Some(t) = task.ext::<MoveToCoord>() else { return };
    t.base.fire(w, n!("OnMovementComplete"), &[]);
    task_end(w, &*t);
}

pub struct WaitTargetChanged {
    base: TaskBase,
    unit: Option<ObjRef>,
    f: RefCell<Option<TargetListener>>,
}
impl ExtObj for WaitTargetChanged {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "WaitTargetChanged"
    }
    fn as_task(self: Rc<Self>) -> Option<Rc<dyn Task>> {
        Some(self)
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        self.unit.iter().for_each(|x| t.obj(x));
    }
}

impl Task for WaitTargetChanged {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let Some(e) = self.unit.as_ref().and_then(actor) else { return };
        let me = Rc::downgrade(&self);
        let f: TargetListener = Rc::new(move |w: &World, new: Option<&ObjRef>| {
            if let Some(t) = me.upgrade() {
                t.base.fire(w, n!("OnTargetChanged"), &[new.cloned().map(Value::Obj).unwrap_or(Value::None)]);
            }
        });
        act!(e).target_listeners.borrow_mut().push(f.clone());
        *self.f.borrow_mut() = Some(f);
    }
    fn cleanup(&self, _w: &World) {
        if let (Some(f), Some(e)) = (self.f.borrow().as_ref(), self.unit.as_ref().and_then(actor)) {
            let mut l = act!(e).target_listeners.borrow_mut();
            if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, f)) {
                l.remove(p);
            }
        }
    }
}

// ---------------------------------------------------------------- the timeline task
pub struct PlayChrono {
    pub base: TaskBase,
    pub player: RefCell<Option<Rc<Player>>>,
    pub cd: Option<ObjRef>,
    pub source: Value,
    pub target: RefCell<Value>,
    pub speed: f64,
    /// made with a live target: a target gone at the Activate ends the task without a timeline
    pub had_target: bool,
    pub location: Cell<Option<(f64, f64)>>,
    pub waiting: RefCell<Vec<crate::chrono::ChronoListener>>,
    pub fixed: Cell<Option<f64>>,
    /// AbilityDormantBehavior
    pub behaviour: i64,
    /// kept through its ability's dormancy as "Dormant" (0): its ability hears none of its events (on_dormant)
    pub quiet: Cell<bool>,
    /// the dormant step told its stop
    told_dormant: Cell<bool>,
    /// the place it was started at (SourceLocation), when not at an actor
    pub source_location: Cell<Option<(f64, f64)>>,
    pub source_yaw: Cell<f64>,
    pub source_pitch: Cell<f64>,
    pub location_yaw: Cell<f64>,
    /// the heights of SourceLocation and TargetLocation when given
    pub source_z: Cell<Option<f64>>,
    pub location_z: Cell<Option<f64>>,
    /// the tasks bound to its "destroyed" delegate (told once): a WaitForChronoProjectile's Activate binds its own EndTask
    /// there
    pub on_destroyed: RefCell<Vec<std::rc::Weak<dyn Task>>>,
}
impl ExtObj for PlayChrono {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "PlayChrono"
    }
    fn as_task(self: Rc<Self>) -> Option<Rc<dyn Task>> {
        Some(self)
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        t.value(&self.source);
        t.value(&self.target.borrow());
    }
    fn collected(&self) {
        // (its timeline is over; what the timeline still calls back holds the task again)
        let _ = self.player.borrow_mut().take();
    }
}

impl PlayChrono {
    fn event(&self, name: Name) -> Value {
        st(&[
            ("Name", Value::Str(name)),
            ("Owner", self.source.clone()),
            ("Duration", fl(0.0)),
            ("Offset", fl(0.0)),
            ("Type", int(0)),
            ("Module", Value::None),
            ("Handle", Value::new_struct(IndexMap::default())),
        ])
    }
}

impl Task for PlayChrono {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let Some(cd) = self.cd.clone() else {
            let me = Value::Obj(self.base.obj());
            self.base.fire(w, n!("OnChronoStopped"), &[s("None"), Value::new_struct(IndexMap::default()), me]);
            task_end(w, &*self);
            return;
        };
        // its source gone or pooled by now, or a speed that is no finite number: the task ends and nobody is told
        if !matches!(&self.source, Value::Obj(o) if !crate::natives_more::pooled(o)) || !(self.speed as f32).is_finite() {
            task_end(w, &*self);
            return;
        }
        // the same when the target it was made with is gone or pooled by now
        if self.had_target && !matches!(&*self.target.borrow(), Value::Obj(o) if !crate::natives_more::pooled(o)) {
            task_end(w, &*self);
            return;
        }
        let (m1, m2, m3) = (Rc::downgrade(&self), Rc::downgrade(&self), Rc::downgrade(&self));
        let on_begin: crate::chrono::NameCb = Box::new(move |w: &World, name: Name| {
            if let Some(t) = m1.upgrade() {
                if !t.quiet.get() {
                    t.base.fire(w, n!("OnEventBegin"), &[Value::Str(name), t.event(name), Value::Obj(t.base.obj())]);
                }
            }
        });
        let on_end: crate::chrono::NameCb = Box::new(move |w: &World, name: Name| {
            if let Some(t) = m2.upgrade() {
                if !t.quiet.get() {
                    t.base.fire(w, n!("OnEventEnd"), &[Value::Str(name), t.event(name), Value::Obj(t.base.obj())]);
                }
            }
        });
        let on_stopped: Box<dyn Fn(&World)> = Box::new(move |w: &World| {
            if let Some(t) = m3.upgrade() {
                if !t.quiet.get() && !t.told_dormant.get() {
                    // the stop is told once, and the flag is set BEFORE the broadcast (the dormant step reads the same
                    // flag): an ability that ends inside this handler goes dormant (asc.rs end_ability) and must not hear
                    // "Stopped" a second time.
                    t.told_dormant.set(true);
                    t.base.fire(w, n!("OnChronoStopped"), &[s("None"), t.event(n!("None")), Value::Obj(t.base.obj())]);
                }
                // the task ends when its instance is destroyed (event 7): at once, after the stop's reset (its
                // cancels tell their ends to a task still alive: chrono::Player::stop, in_reset), or when a lingering
                // instance's persisting flights are done
                let p = t.player.borrow().clone();
                match p {
                    Some(p) if p.lingering.get() || p.in_reset.get() => {
                        let tw = Rc::downgrade(&t);
                        *p.on_finished.borrow_mut() = Some(Box::new(move |w: &World| {
                            if let Some(t) = tw.upgrade() {
                                task_end(w, &*t);
                            }
                        }));
                    }
                    _ => task_end(w, &*t),
                }
            }
        });
        let p = Player::new(&cd, self.source.clone(), self.target.borrow().clone(), self.speed, Some(on_begin), Some(on_end), Some(on_stopped));
        p.location.set(self.location.get());
        p.source_location.set(self.source_location.get());
        p.source_yaw.set(self.source_yaw.get());
        p.source_pitch.set(self.source_pitch.get());
        p.location_yaw.set(self.location_yaw.get());
        p.source_z.set(self.source_z.get());
        p.location_z.set(self.location_z.get());
        for f in self.waiting.borrow().iter() {
            p.listeners.borrow_mut().push(f.clone());
        }
        if let Some(fx) = self.fixed.get() {
            if fx > 0.0 {
                p.set_duration(fx);
            }
        }
        *self.player.borrow_mut() = Some(p.clone());
        p.start(w);
    }
    fn cleanup(&self, w: &World) {
        let p = self.player.borrow().clone();
        if let Some(p) = p {
            // OnDestroy writes the instance's DESTROY time, not its stop time: the next update takes the instance and every
            // flight, persisting ones too (chrono.rs request_destroy)
            p.request_destroy();
        }
        // then "Stopped" is told once on OnChronoStopped, when the ability may still hear its tasks (ability_hears). So a
        // timeline task ended by its ability (EndTask / EndTaskIfValid) still says Stopped: Smeech's GA_Smeech19_Spell ends
        // its leap task at "LeapEnd", and its OnChronoStopped resets his place and strikes.
        if !self.quiet.get() && !self.told_dormant.get() {
            self.told_dormant.set(true);
            if ability_hears(&self.base) {
                let list = self.base.obj().get(n!("OnChronoStopped")).unwrap_or(Value::None);
                w.fire(&list, &[s("Stopped"), self.event(n!("Stopped")), Value::Obj(self.base.obj())]);
            }
        }
        // OnDestroy then broadcasts the task's "destroyed" delegate, once. The waits bound there end at once: a
        // WaitForChronoProjectile that ended no longer broadcasts its projectile's events. K'Sante's MovementComplete ends
        // HitBoxChrono (GA_KSante19_Spell): the hitbox may live on, but its later overlaps knock no one up.
        let waits: Vec<std::rc::Weak<dyn Task>> = std::mem::take(&mut *self.on_destroyed.borrow_mut());
        for t in waits {
            if let Some(t) = t.upgrade() {
                task_end(w, &*t);
            }
        }
    }
    /// Its ability goes dormant: by its AbilityDormantBehavior the timeline is kept through dormancy (0: after a step; 1: as
    /// it is) or not (2: ended with the rest). The step, once: the task broadcasts OnChronoStopped with the event name
    /// "Stopped", with a timeline or without, if its ability may still hear its tasks; a playing timeline whose actor is not
    /// pooled gets its stop time: it stops at its next update and its events are no longer told, while what it already threw
    /// flies on.
    /// A unit that dies in its windup (behaviour 0) thus still has its OnChronoStopped told at the death.
    fn on_dormant(&self, w: &World) {
        if self.behaviour == 0 || self.behaviour == 1 {
            self.base.persist.set(true);
            if self.behaviour == 0 && !self.quiet.get() && !self.told_dormant.get() {
                self.told_dormant.set(true);
                self.base.fire(w, n!("OnChronoStopped"), &[s("Stopped"), self.event(n!("Stopped")), Value::Obj(self.base.obj())]);
            }
            if self.behaviour == 0 {
                if let Some(p) = self.player.borrow().as_ref() {
                    if p.playing.get() && !p.source.as_obj().map_or(false, crate::natives_more::pooled) {
                        p.request_stop(w, false);
                    }
                }
            }
            // behaviour 0's step: the instance's stop time is now (not for a pooled source), "Stopped" is told once (the
            // instance's own stop then skips it), and the task persists; nothing silences its later broadcasts, so the
            // events due up to the stop time in the instance's last update are told (Sett dies to an attack and his spell's
            // "Two" punch, due in that frame, still lands).
        } else if self.behaviour == 2 {
            self.base.persist.set(false);
        }
    }
}

pub fn chrono_of(v: &Value) -> Option<Rc<PlayChrono>> {
    v.as_obj().and_then(|o| o.ext::<PlayChrono>())
}

fn chrono_c(c: &Ctx) -> Option<Rc<PlayChrono>> {
    c.obj.as_ref().and_then(|o| o.ext::<PlayChrono>())
}

/// May the ability still hear this task? The task's ability is there, and an ability instanced per actor must be active.
pub fn ability_hears(base: &TaskBase) -> bool {
    base.ability.as_ref().and_then(crate::asc::ability_of).is_some_and(|ab| crate::asc::fnum(&ab.spec.defaults, n!("InstancingPolicy"), 0.0) as i64 != 1 || ab.active.get())
}

/// A data object named but not loaded, looked up in the image.
pub fn soft(w: &World, v: &Value) -> Value {
    match v {
        Value::Soft(p) => w.image.object(*p).map(Value::Obj).unwrap_or(Value::None),
        other => other.clone(),
    }
}

/// No task at all without a timeline (GA_IonicSpark19_FansManager_C's DespawnChrono is None): the script's IsValid fails on
/// it.
/// `from_place`: PlayChronoWithSourceLocationAndTargetActor says of its task that it has a target whatever it was given, so
/// without one the Activate ends it, nobody told, and a wait on it ends too (Vi's punch when nobody is left); the makers
/// that take an actor and no place say so only of a target that is there. It refuses an ability that ends or whose end has
/// begun, not one that does not run.
fn play_chrono_task(w: &World, ability: &Value, cd: &Value, source: Value, target: Value, speed: &Value, dormant: &Value, from_place: bool) -> Option<(ObjRef, Rc<PlayChrono>)> {
    // (each maker asks it first: a 3-star Rell broken off has no celebration)
    if if from_place { crate::natives_gas::ability_ends(ability) } else { crate::natives_gas::ability_over(ability) } {
        return None;
    }
    let cd = soft(w, cd).as_obj().cloned()?;
    // The Source Actor is the one given, or, when none or an invalid one is given (scripts pass None), the ability's
    // OwnerActor. A given source that is pooled counts as invalid too.
    let source = match source {
        Value::Obj(o) if !crate::natives_more::pooled(&o) => Value::Obj(o),
        _ => ability
            .as_obj()
            .and_then(crate::asc::ability_of)
            .map_or(Value::None, |a| Value::Obj(a.asc().owner())),
    };
    // the target is kept only when valid and not pooled; else the task has none
    let target = match target {
        Value::Obj(o) if crate::natives_more::pooled(&o) => Value::None,
        t => t,
    };
    let had_target = matches!(&target, Value::Obj(_)) || from_place;
    let sp = speed.f();
    let behaviour = if dormant.truthy() { dormant.f() as i64 } else { 0 };
    Some(new_task(w, n!("TFTAbilityTask_PlayChrono"), ability, |base| PlayChrono {
        base,
        player: RefCell::new(None),
        cd: Some(cd),
        source,
        target: RefCell::new(target),
        speed: if speed.truthy() { sp } else { 1.0 },
        had_target,
        location: Cell::new(None),
        waiting: RefCell::new(Vec::new()),
        fixed: Cell::new(None),
        behaviour,
        quiet: Cell::new(false),
        told_dormant: Cell::new(false),
        on_destroyed: RefCell::new(Vec::new()),
        source_location: Cell::new(None),
        source_yaw: Cell::new(0.0),
        source_pitch: Cell::new(0.0),
        location_yaw: Cell::new(0.0),
        source_z: Cell::new(None),
        location_z: Cell::new(None),
    }))
}

/// A place a script gives a timeline (SourceLocation, TargetLocation; the subsystem's Location): none when it is the zero
/// vector. A TFTChronoActor is made at a place only when X, Y or Z is not 0.0: it then replaces the instance's source or
/// target actor. With a zero vector the source stays the Owner and the target the actor given (none for the place variants).
fn given_place(v: &Value) -> Option<[f64; 3]> {
    match v {
        Value::Struct(_) => {
            let p = [getf(v, "X", 0.0), getf(v, "Y", 0.0), getf(v, "Z", 0.0)];
            if p == [0.0, 0.0, 0.0] {
                None
            } else {
                Some(p)
            }
        }
        _ => None,
    }
}

/// Every other way to start a timeline, by the parameters' names.
fn play_generic(w: &World, c: &Ctx, a: &[Value]) -> Value {
    let Some(fdef) = w.image.function(n!("TFTAbilityTask_PlayChrono"), c.name) else { return Value::None };
    let mut named: IndexMap<Name, Value> = IndexMap::default();
    for (p, v) in fdef.params.iter().filter(|p| p.flags & 1 == 0).zip(a.iter()) {
        named.insert(p.name, v.clone());
    }
    let g = |k: &str| named.get(&Name::new(k)).cloned().unwrap_or(Value::None);
    let speed = named.get(&n!("Speed")).cloned().unwrap_or(fl(1.0));
    let dormant = named.get(&n!("AbilityDormantBehavior")).cloned().unwrap_or(int(0));
    // a fixed duration of 0 makes no task: the maker answers none
    if named.get(&n!("Duration")).is_some_and(|d| f32r(d.f()) == 0.0) {
        return Value::None;
    }
    // the variants with no SourceActor parameter get the ability's OwnerActor in play_chrono_task
    let Some((o, t)) = play_chrono_task(w, &g("OwningAbility"), &g("ChronoDef"), g("SourceActor"), g("TargetActor"), &speed, &dormant, c.name == n!("PlayChronoWithSourceLocationAndTargetActor")) else { return Value::None };
    if let Some(l) = given_place(&g("TargetLocation")) {
        t.location.set(Some((l[0], l[1])));
        t.location_z.set(Some(l[2]));
        t.location_yaw.set(vnum(&g("TargetRotation"), n!("Yaw"), 0.0));
    }
    if let Some(s) = given_place(&g("SourceLocation")) {
        // a timeline started at a place, not at an actor (see module_projectile)
        t.source_location.set(Some((s[0], s[1])));
        t.source_z.set(Some(s[2]));
        t.source_yaw.set(vnum(&g("SourceRotation"), n!("Yaw"), 0.0));
        t.source_pitch.set(vnum(&g("SourceRotation"), n!("Pitch"), 0.0));
    }
    let d = g("Duration");
    if d.truthy() {
        t.fixed.set(Some(d.f()));
    }
    Value::Obj(o)
}

pub struct WaitChronoProjectile {
    base: TaskBase,
    chrono: Value,
    pname: Name,
}
impl ExtObj for WaitChronoProjectile {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "WaitChronoProjectile"
    }
    fn as_task(self: Rc<Self>) -> Option<Rc<dyn Task>> {
        Some(self)
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        t.value(&self.chrono);
    }
}

impl Task for WaitChronoProjectile {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let me = Rc::downgrade(&self);
        let made: crate::chrono::ChronoListener = Rc::new(move |_w: &World, kind: &'static str, name: Name, p: &ObjRef| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() || kind != "projectile" || !(t.pname.as_str() == "None" || t.pname.as_str().is_empty() || t.pname == name) {
                return;
            }
            let Some(pr) = p.ext::<ProjectileN>() else { return };
            let t2 = Rc::downgrade(&t);
            pr.listeners.borrow_mut().push(Rc::new(move |w: &World, event: Name, proj: &ObjRef| {
                if let Some(t) = t2.upgrade() {
                    t.base.fire(w, event, &[Value::Obj(proj.clone()), t.chrono.clone()]);
                }
            }));
        });
        if let Some(pc) = chrono_of(&self.chrono) {
            // with a live timeline task, its EndTask is bound to that task's "destroyed" delegate: it ends with the timeline
            // task (PlayChrono::cleanup)
            let me_task: Rc<dyn Task> = self.clone();
            pc.on_destroyed.borrow_mut().push(Rc::downgrade(&me_task));
            pc.waiting.borrow_mut().push(made.clone());
            if let Some(p) = pc.player.borrow().as_ref() {
                p.listeners.borrow_mut().push(made);
            }
        }
    }
}

enum Tgt {
    Value(Value),
    Chrono(std::rc::Weak<PlayChrono>),
    Projectile(std::rc::Weak<ProjectileN>),
    Nothing,
}

/// The tasks that tell an ability when its target stops being a valid one (dead, untargetable) or is again.
pub struct WaitTargetability {
    base: TaskBase,
    src: Value,
    tgt: Tgt,
    once: bool,
    was: Cell<bool>,
    on: Cell<bool>,
    /// the target last looked at (TargetActor) and whether the first broadcast was made
    seen: RefCell<Value>,
    told: Cell<bool>,
}
crate::task_obj!(WaitTargetability, "WaitTargetability");

fn gone_actor(v: &Value) -> bool {
    match v.as_obj() {
        Some(o) => !is_actor(o) || actor(o).map_or(true, |e| act!(e).destroyed.get()),
        None => true,
    }
}

/// TFTCombatSubsystem's targetability test, the plain wait's: both actors valid and not pooled; the target lacks
/// Combat.Status.UntargetableByEnemies (an enemy) or ...ByAllies (an ally), has its damage attributes, is not
/// Damage.Status.Dead, is registered in combat with Combat.InCombat, and stands in the source's combat grid, on its army's
/// BOARD (a unit off the grid is no valid target). Also TFTTargetSubsystem::IsValidCombatTargetForActor: true for an ally or
/// for the unit itself.
pub fn combat_targetable(s: &ObjRef, t: &ObjRef) -> bool {
    let (Some(es), Some(et)) = (actor(s), actor(t)) else { return false };
    let (a, b) = (act!(es), act!(et));
    if a.destroyed.get() || b.destroyed.get() {
        return false;
    }
    let tag = if a.team.get() != b.team.get() { n!("Combat.Status.UntargetableByEnemies") } else { n!("Combat.Status.UntargetableByAllies") };
    if b.asc.tags.has(tag) || b.dead() || !b.asc.tags.has(n!("Combat.InCombat")) {
        return false;
    }
    match (a.board(), b.board()) {
        (Some(x), Some(y)) => Rc::ptr_eq(&x, &y) && !b.left.get() && b.coord.get().is_some() && !y.off_list(t) && y.all_units().iter().any(|v| Rc::ptr_eq(v, t)),
        _ => false,
    }
}

/// The projectile's and the timeline's waits: the target is valid when the task's TargetRules keep it, the rules being, by
/// the sides: an enemy, TFTAddAllEnemiesTargetRule then TFTRemoveIfHasTagTargetRule(Combat.Status.UntargetableByEnemies); an
/// ally, TFTAddAllAlliesTargetRule (the source included) then
/// TFTRemoveIfHasTagTargetRule(Combat.Status.UntargetableByAllies).
pub fn rules_targetable(s: &ObjRef, t: &ObjRef) -> bool {
    let (Some(es), Some(et)) = (actor(s), actor(t)) else { return false };
    let (a, b) = (act!(es), act!(et));
    if a.team.get() != b.team.get() {
        !b.asc.tags.has(n!("Combat.Status.UntargetableByEnemies")) && crate::natives_board::enemies(s).iter().any(|v| Rc::ptr_eq(v, t))
    } else {
        !b.asc.tags.has(n!("Combat.Status.UntargetableByAllies"))
            && (Rc::ptr_eq(s, t) || crate::natives_board::units_of(s).iter().any(|v| Rc::ptr_eq(v, t)))
    }
}

impl WaitTargetability {
    fn target(&self) -> Value {
        match &self.tgt {
            Tgt::Value(v) => v.clone(),
            Tgt::Chrono(c) => c.upgrade().map(|c| c.target.borrow().clone()).unwrap_or(Value::None),
            Tgt::Projectile(p) => p.upgrade().and_then(|p| p.target_actor()).map(Value::Obj).unwrap_or(Value::None),
            Tgt::Nothing => Value::None,
        }
    }
    fn valid(&self) -> bool {
        let t = self.target();
        match (t.as_obj(), self.src.as_obj()) {
            (Some(t), Some(s)) if is_actor(t) && is_actor(s) => match &self.tgt {
                Tgt::Value(_) => combat_targetable(s, t),
                _ => rules_targetable(s, t),
            },
            _ => false,
        }
    }
    /// (Target, the projectile / the timeline task) or (Target)
    fn args(&self, t: &Value) -> Vec<Value> {
        match &self.tgt {
            Tgt::Projectile(p) => match p.upgrade() {
                Some(p) => vec![t.clone(), Value::Obj(p.obj())],
                None => vec![Value::None, Value::None],
            },
            Tgt::Chrono(c) => match c.upgrade() {
                Some(c) => vec![t.clone(), Value::Obj(c.base.obj())],
                None => vec![Value::None, Value::None],
            },
            _ => vec![t.clone()],
        }
    }
}

impl Task for WaitTargetability {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        // The projectile's and the timeline's Activate: first the projectile (none, gone or pooled) or the timeline task
        // (none, gone or its instance over): EndTask with nothing told. Then the source: a missing one ends the task. Then
        // the target: one missing or POOLED (a dead unit is not pooled while its fight runs) means OnTargetInvalid (target,
        // the projectile / timeline task) at once and EndTask; else the validity is kept with no broadcast, and the first
        // TickTask broadcasts it (below). The plain wait keeps the target's validity and tells changes. A wait made with no
        // projectile or timeline (Tgt::Nothing) or with one already over ends here, silent.
        let over = match &self.tgt {
            Tgt::Nothing => true,
            Tgt::Projectile(wp) => wp.upgrade().map_or(true, |p| p.a.destroyed.get()),
            Tgt::Chrono(c) => c.upgrade().map_or(true, |c| c.base.ended.get()),
            Tgt::Value(_) => false,
        };
        if over {
            task_end(w, &*self);
            return;
        }
        match &self.tgt {
            Tgt::Projectile(_) | Tgt::Chrono(_) => {
                if gone_actor(&self.src) {
                    task_end(w, &*self);
                    return;
                }
                let t = self.target();
                if gone_actor(&t) {
                    let args = self.args(&t);
                    self.base.fire(w, n!("OnTargetInvalid"), &args);
                    task_end(w, &*self);
                    return;
                }
                *self.seen.borrow_mut() = t;
                self.was.set(self.valid());
            }
            _ => self.was.set(self.valid()),
        }
        self.on.set(true);
        add_task_ticker(w, self.clone(), false);
    }
    fn tick_task(&self, w: &World, _dt: f64) {
        if !self.on.get() {
            return;
        }
        if self.base.ended.get() {
            self.base.ticking.set(false);
            return;
        }
        match &self.tgt {
            // TickTask: the projectile gone or POOLED: OnProjectileInvalid (its target, the projectile) and EndTask. One
            // that has arrived is not pooled yet: it goes back POOL_DELAY later, and until then the wait hears its target
            // die, of its own hit too: Syndra's cast turns to the enemy nearest to the one her ball has just killed
            Tgt::Projectile(wp) => {
                let gone = wp.upgrade().map_or(true, |p| p.a.destroyed.get());
                if gone {
                    let args = match wp.upgrade() {
                        Some(p) => vec![p.target_actor().map(Value::Obj).unwrap_or(Value::None), Value::Obj(p.obj())],
                        None => vec![Value::None, Value::None],
                    };
                    self.base.fire(w, n!("OnProjectileInvalid"), &args);
                    task_end(w, self);
                    return;
                }
            }
            // TickTask: the timeline task gone or no longer playing: OnChronoInvalid (none, none), EndTask
            Tgt::Chrono(c) => {
                if c.upgrade().map_or(true, |c| c.base.ended.get()) {
                    self.base.fire(w, n!("OnChronoInvalid"), &[Value::None, Value::None]);
                    task_end(w, self);
                    return;
                }
            }
            _ => {}
        }
        if gone_actor(&self.src) {
            // a source gone or pooled: EndTask, nothing told
            task_end(w, self);
            return;
        }
        let t = self.target();
        if let Tgt::Value(_) = &self.tgt {
            // TickTask: source or target gone or pooled: EndTask; a change of validity: OnTargetValid / OnTargetInvalid
            // (target); one that triggers once: EndTask
            if gone_actor(&t) {
                task_end(w, self);
                return;
            }
            let now = self.valid();
            if now != self.was.get() {
                self.was.set(now);
                self.base.fire(w, if now { n!("OnTargetValid") } else { n!("OnTargetInvalid") }, &[t]);
                if self.once {
                    task_end(w, self);
                }
            }
            return;
        }
        // projectile / timeline: a change of validity, of the target, or the first tick: OnTargetValid / OnTargetInvalid
        // (target, projectile / timeline task); one that triggers once: EndTask. The projectile's wait says (Target,
        // Projectile), the timeline's (Target, ChronoTask).
        let now = self.valid();
        let changed_target = match (self.seen.borrow().as_obj(), t.as_obj()) {
            (Some(x), Some(y)) => !Rc::ptr_eq(x, y),
            (None, None) => false,
            _ => true,
        };
        if now != self.was.get() || changed_target || !self.told.get() {
            self.was.set(now);
            *self.seen.borrow_mut() = t.clone();
            self.told.set(true);
            let args = self.args(&t);
            self.base.fire(w, if now { n!("OnTargetValid") } else { n!("OnTargetInvalid") }, &args);
            if self.once {
                task_end(w, self);
            }
        }
    }
}

/// TFTChronoSubsystem's play: a new instance on the Owner's TFTChronoComponent (source = Owner unless Source is given), its
/// handle Id kept for StopChrono / IsChronoActive. `on_end` hears the instance's stopped or ended event (the handler bound
/// by the caller, e.g. the chrono controller's).
pub fn subsystem_play(w: &World, cd: &ObjRef, owner: Value, source: Value, target: Value, speed: f64, duration: f64, on_end: Option<Box<dyn Fn(&World)>>) -> (i64, Rc<Player>) {
    subsystem_play_at(w, cd, owner, source, target, None, None, &Value::None, speed, duration, on_end)
}

/// The subsystem's play with the params' places (SourceLocation and Location): a TFTChronoActor stands at each place that is
/// not the zero vector (given_place), in place of the instance's source or target actor: a Location wins over a Target
/// actor. Scripts with a Location: GA_Pentakill19_PrismaticCirclePit / RandomPit / WallOfDeathPit (their runs' movement
/// parts), GA_ShopEvents, GA_Bard19_MeepShopEvents.
#[allow(clippy::too_many_arguments)]
pub fn subsystem_play_at(
    w: &World,
    cd: &ObjRef,
    owner: Value,
    source: Value,
    target: Value,
    place: Option<[f64; 3]>,
    source_place: Option<[f64; 3]>,
    parameters: &Value,
    speed: f64,
    duration: f64,
    on_end: Option<Box<dyn Fn(&World)>>,
) -> (i64, Rc<Player>) {
    // the instance's source is the params' Source when it is valid and not a pooled actor, else the Owner
    let source = match source {
        Value::Obj(o) if !crate::natives_more::pooled(&o) => Value::Obj(o),
        _ => owner,
    };
    let target = if place.is_some() { Value::None } else { target };
    let player = Player::new(cd, source, target, speed, None, None, on_end);
    // the call's own values for the timeline's parameters (the list SetScalarParameter writes): the pits of Pentakill's
    // quest draw radius, start angle, way round and speed for each dancer
    for (list, value) in [("Scalars", "Value"), ("Bools", "bValue"), ("Vectors", "Value")] {
        for x in parameters.get(Name::new(list)).items() {
            let Value::Str(name) = x.get(crate::n!("Name")) else { continue };
            let v = x.get(Name::new(value));
            match list {
                "Vectors" => drop(player.vparams.borrow_mut().insert(name, (vnum(&v, crate::n!("X"), 0.0), vnum(&v, crate::n!("Y"), 0.0), vnum(&v, crate::n!("Z"), 0.0)))),
                "Bools" => drop(player.params.borrow_mut().insert(name, v.truthy() as i64 as f64)),
                _ => drop(player.params.borrow_mut().insert(name, v.f())),
            }
        }
    }
    if let Some(l) = place {
        player.location.set(Some((l[0], l[1])));
        player.location_z.set(Some(l[2]));
    }
    if let Some(s) = source_place {
        player.source_location.set(Some((s[0], s[1])));
        player.source_z.set(Some(s[2]));
    }
    // (the params' Duration is the longest it may live, at the speed given)
    if duration > 0.0 {
        player.max_duration.set(Some(duration as f32));
    }
    let id = chrono_handle(w, &player);
    player.start(w);
    (id, player)
}

/// A timeline instance that still exists: playing, or stopped and held by a persisting flight. An instance that was
/// destroyed is taken out of its component, so its handle finds nothing (GetChronoTags: an empty container).
pub fn chrono_lives(p: &Player) -> bool {
    p.playing.get() || p.lingering.get()
}

/// A timeline definition's length, a float (Program::lengths).
fn chrono_length(cd: &ObjRef, once: bool) -> f32 {
    let p = crate::chrono::program(cd);
    if once { p.length_once } else { p.length }
}

/// A new handle Id for a timeline instance. The instances that no longer exist are taken out first (their handles find
/// nothing: chrono_lives), so the map keeps only the live ones; Ids count on and are never reused.
pub fn chrono_handle(w: &World, p: &Rc<Player>) -> i64 {
    w.chrono_handles.borrow_mut().retain(|_, x| Rc::ptr_eq(x, p) || chrono_lives(x));
    let id = w.chrono_next.get() + 1;
    w.chrono_next.set(id);
    w.chrono_handles.borrow_mut().insert(id, p.clone());
    id
}

/// TFTAbilityTask_ChronoController: one timeline at a time on its source actor, restarted per target. GA_AutoAttack plays
/// CD_HoldFacingWhileAutoing with it. An invalid or ended SourceActor becomes the ability's OwnerActor. Activate only checks
/// ability, def, source and a finite speed. StartChronoWithTargetActor: false if the task ended, or no ability, def or
/// source, or the target is invalid; else StopChrono, then the subsystem play (Instigator the ability, Owner the source,
/// Target, Speed) with its handler bound; a valid handle: OnChronoStarted (handle), true. Its handler: the current handle's
/// stopped or ended event clears the handle and fires OnChronoStopped(handle). StopChrono: a current handle is cleared, the
/// instance's end time is set to now (it ends at its next update) and OnChronoStopped(handle) is fired. IsChronoActive: the
/// instance is not stopping or ended. OnDestroy: StopChrono first. Dormant: 0 StopChrono and kept, 1 kept, 2 ended with the
/// ability.
pub struct ChronoController {
    base: TaskBase,
    cd: Option<ObjRef>,
    source: Value,
    speed: f64,
    behaviour: i64,
    cur: RefCell<Option<(i64, Rc<Player>)>>,
}
impl ExtObj for ChronoController {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "TFTAbilityTask_ChronoController"
    }
    fn as_task(self: Rc<Self>) -> Option<Rc<dyn Task>> {
        Some(self)
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        t.value(&self.source);
    }
    fn collected(&self) {
        let _ = self.cur.borrow_mut().take();
    }
}

impl ChronoController {
    fn handle(id: i64) -> Value {
        st(&[("Id", int(id))])
    }
    pub fn stop_chrono(&self, w: &World) {
        let cur = self.cur.borrow_mut().take();
        if let Some((id, p)) = cur {
            p.request_stop(w, false);
            self.base.fire(w, n!("OnChronoStopped"), &[Self::handle(id)]);
        }
    }
    pub fn start(self: &Rc<Self>, w: &World, target: Value) -> bool {
        if self.base.ended.get() || self.base.ability.is_none() || !self.source.truthy() {
            return false;
        }
        let Some(cd) = self.cd.clone() else { return false };
        // a source or a target that is gone or back in its pool: false, and the timeline that runs goes on
        let there = |v: &Value| v.truthy() && !v.as_obj().is_some_and(crate::natives_more::pooled);
        if !there(&target) || !there(&self.source) {
            return false;
        }
        self.stop_chrono(w);
        let me = Rc::downgrade(self);
        let id_cell: Rc<Cell<i64>> = Rc::new(Cell::new(0));
        let idc = id_cell.clone();
        let on_end: Box<dyn Fn(&World)> = Box::new(move |w: &World| {
            if let Some(t) = me.upgrade() {
                let mine = t.cur.borrow().as_ref().map_or(false, |(id, _)| *id == idc.get());
                if mine {
                    t.cur.borrow_mut().take();
                    t.base.fire(w, n!("OnChronoStopped"), &[ChronoController::handle(idc.get())]);
                }
            }
        });
        let (id, p) = subsystem_play(w, &cd, self.source.clone(), Value::None, target, self.speed, 0.0, Some(on_end));
        id_cell.set(id);
        if p.playing.get() {
            *self.cur.borrow_mut() = Some((id, p));
            self.base.fire(w, n!("OnChronoStarted"), &[Self::handle(id)]);
        }
        true
    }
    pub fn active(&self) -> bool {
        self.cur.borrow().as_ref().map_or(false, |(_, p)| p.playing.get())
    }
}

impl Task for ChronoController {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn cleanup(&self, w: &World) {
        self.stop_chrono(w);
    }
    fn on_dormant(&self, w: &World) {
        match self.behaviour {
            0 => {
                self.stop_chrono(w);
                self.base.persist.set(true);
            }
            1 => self.base.persist.set(true),
            2 => self.base.persist.set(false),
            _ => {}
        }
    }
}

/// A task whose work only shows: it exists and ends.
pub struct Quiet {
    base: TaskBase,
}
crate::task_obj!(Quiet, "Quiet");
impl Task for Quiet {
    fn base(&self) -> &TaskBase {
        &self.base
    }
}

/// The unit's tags of a given set are kept on the timeline too (a custom attack's tag picks its variant).
pub struct MirrorTags {
    base: TaskBase,
    chrono: Value,
    tag_names: Vec<Name>,
    f: RefCell<Option<T::TagListener>>,
}
impl ExtObj for MirrorTags {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "MirrorTags"
    }
    fn as_task(self: Rc<Self>) -> Option<Rc<dyn Task>> {
        Some(self)
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        t.value(&self.chrono);
    }
}

impl Task for MirrorTags {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let Some(asc) = self.base.ability_asc() else { return };
        // bound to the timeline task's "destroyed" delegate, it ends with that task
        if let Some(pc) = chrono_of(&self.chrono) {
            let me_task: Rc<dyn Task> = self.clone();
            pc.on_destroyed.borrow_mut().push(Rc::downgrade(&me_task));
        }
        let me = Rc::downgrade(&self);
        let a2 = Rc::downgrade(&asc);
        let f: T::TagListener = Rc::new(move |w: &World, tag: Option<Name>, present: Option<bool>| {
            let Some(t) = me.upgrade() else { return };
            let (Some(tag), Some(present)) = (tag, present) else { return };
            if t.base.ended.get() {
                return;
            }
            let Some(pc) = chrono_of(&t.chrono) else { return };
            let Some(p) = pc.player.borrow().clone() else { return };
            for x in &t.tag_names {
                if T::matches(tag, *x) {
                    let has_now = a2.upgrade().map_or(false, |a| a.tags.has(*x));
                    if present && !p.tags.borrow().contains(x) {
                        p.tags.borrow_mut().push(*x);
                    } else if !present && !has_now && p.tags.borrow().contains(x) {
                        let mut tg = p.tags.borrow_mut();
                        if let Some(i) = tg.iter().position(|y| y == x) {
                            tg.remove(i);
                        }
                    }
                    t.base.fire(w, n!("OnGameplayTagMirrored"), &[T::tag_struct(*x), b(present)]);
                }
            }
        });
        asc.tags.listeners.borrow_mut().push(f.clone());
        *self.f.borrow_mut() = Some(f);
        // the handler is then called for every tag of the list with its present count: the tags the unit has go on the
        // timeline, and OnGameplayTagMirrored is told for each, held or not
        for t in &self.tag_names {
            let has = asc.tags.has(*t);
            if let Some(p) = chrono_of(&self.chrono).and_then(|pc| pc.player.borrow().clone()) {
                if has && !p.tags.borrow().contains(t) {
                    p.tags.borrow_mut().push(*t);
                }
            }
            self.base.fire(w, n!("OnGameplayTagMirrored"), &[T::tag_struct(*t), b(has)]);
        }
    }
    fn cleanup(&self, _w: &World) {
        if let (Some(f), Some(asc)) = (self.f.borrow().as_ref(), self.base.ability_asc()) {
            let mut l = asc.tags.listeners.borrow_mut();
            if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, f)) {
                l.remove(p);
            }
        }
        // while the timeline lives and its task has not ended, the mirrored tags come off it
        if let Some(pc) = chrono_of(&self.chrono).filter(|pc| !pc.base.ended.get()) {
            if let Some(p) = pc.player.borrow().as_ref().filter(|p| chrono_lives(p)) {
                p.tags.borrow_mut().retain(|t| !self.tag_names.contains(t));
            }
        }
    }
}

// ---------------------------------------------------------------- projectiles
const SPEED_MODES: [&str; 7] = [
    "TFTFixedSpeedMovement",
    "TFTFixedSpeedWithHeightMovement",
    "TFTFixedSpeedSplineMovement",
    "TFTAcceleratingMovement",
    "TFTAcceleratingWithHeightMovement",
    "TFTAcceleratingSplineMovement",
    "TFTTeleportMovement",
];

fn vnum(v: &Value, key: Name, default: f64) -> f64 {
    match v.get(key) {
        Value::None => default,
        x => x.f(),
    }
}

/// A key of a movement's position curve (FInterpCurvePoint: InVal a float, the vectors doubles).
#[derive(Clone, Debug)]
pub struct SplineKey {
    x: f32,
    p: [f64; 3],
    arrive: [f64; 3],
    leave: [f64; 3],
    /// InterpMode: 0 linear, 1 curve (auto), 2 constant, 3 user, 4 break, 5 auto clamped
    how: i64,
}

/// The keys of a spline movement's SplineCurves.Position, the tangents of its automatic and linear keys worked out anew as
/// UpdateSpline does before each use (no tension, the ends included): an automatic key after an automatic or user one (next
/// - previous) / (their InVal difference, at least 1e-4), else the tangents of the key before; a linear key its steps to its
/// neighbours; a constant one none. (Mode 5's clamped tangents stay as stored: no curve of 19.2 has one.) For Heartsteel's
/// car alone this differs from the stored tangents.
pub fn spline_keys(mode: &Value) -> Vec<SplineKey> {
    let xyz = |v: &Value| [vnum(v, n!("X"), 0.0), vnum(v, n!("Y"), 0.0), vnum(v, n!("Z"), 0.0)];
    let pts = mode.get(n!("SplineCurves")).get(n!("Position")).get(n!("Points")).items();
    let mut k: Vec<SplineKey> = pts
        .iter()
        .map(|a| SplineKey {
            x: vnum(a, n!("InVal"), 0.0) as f32,
            p: xyz(&a.get(n!("OutVal"))),
            arrive: xyz(&a.get(n!("ArriveTangent"))),
            leave: xyz(&a.get(n!("LeaveTangent"))),
            how: vnum(a, n!("InterpMode"), 0.0) as i64,
        })
        .collect();
    let curved = |h: i64| matches!(h, 1 | 3 | 4 | 5);
    for i in 0..k.len() {
        let (b, f) = (i.saturating_sub(1), (i + 1).min(k.len() - 1));
        let step = |a: &SplineKey, b: &SplineKey| [b.p[0] - a.p[0], b.p[1] - a.p[1], b.p[2] - a.p[2]];
        match k[i].how {
            1 if curved(k[b].how) => {
                let inv = 1.0 / (k[f].x - k[b].x).max(0.0001) as f64;
                let (u, v) = (step(&k[b], &k[i]), step(&k[i], &k[f]));
                let t = [(u[0] + v[0]) * inv, (u[1] + v[1]) * inv, (u[2] + v[2]) * inv];
                (k[i].arrive, k[i].leave) = (t, t);
            }
            1 => (k[i].arrive, k[i].leave) = (k[b].arrive, k[b].leave),
            0 => {
                let leave = step(&k[i], &k[f]);
                k[i].arrive = if curved(k[b].how) { leave } else { step(&k[b], &k[i]) };
                k[i].leave = leave;
            }
            2 => (k[i].arrive, k[i].leave) = ([0.0; 3], [0.0; 3]),
            _ => {}
        }
    }
    k
}

/// The curve's axes' scales: those its mode stretches (bScaleX / Y / Z) by the 3-D distance from its start to its target.
pub fn spline_scale(mode: &Value, distance: f64) -> [f64; 3] {
    let sc = |k: Name| if mode.get(k).truthy() { distance } else { 1.0 };
    [sc(n!("bScaleX")), sc(n!("bScaleY")), sc(n!("bScaleZ"))]
}

fn len3(d: [f64; 3]) -> f64 {
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// USplineComponent::GetSegmentLength for the share `part` of a segment: five Legendre-Gauss points in the table's own
/// order, the sample places, the weights and the running sum single floats, the places doubles, the tangents as they stand
/// (every curve's keys lie 1 apart).
fn segment_length(a: &SplineKey, b: &SplineKey, part: f32, scale: [f64; 3]) -> f32 {
    const GAUSS: [(f32, f32); 5] = [(1.0, 0.5688889), (0.4615307, 0.47862867), (1.5384693, 0.47862867), (0.093820155, 0.23692688), (1.9061799, 0.23692688)];
    let ax = |f: &dyn Fn(usize) -> f64| [f(0) * scale[0], f(1) * scale[1], f(2) * scale[2]];
    match a.how {
        2 => return if part == 1.0 { len3(ax(&|i| b.p[i] - a.p[i])) as f32 } else { 0.0 },
        0 => return (len3(ax(&|i| b.p[i] - a.p[i])) * part as f64) as f32,
        _ => {}
    }
    let c1 = |i: usize| 6.0 * a.p[i] + 3.0 * a.leave[i] + 3.0 * b.arrive[i] - 6.0 * b.p[i];
    let c2 = |i: usize| -6.0 * a.p[i] - 4.0 * a.leave[i] - 2.0 * b.arrive[i] + 6.0 * b.p[i];
    let mut sum = 0.0f32;
    for (x, weight) in GAUSS {
        let al = (part * 0.5 * x) as f64;
        sum = (len3(ax(&|i| (c1(i) * al + c2(i)) * al + a.leave[i])) * weight as f64 + sum as f64) as f32;
    }
    part * 0.5 * sum
}

/// The whole curve's length (the last entry of its length table), a float.
pub fn spline_len(k: &[SplineKey], scale: [f64; 3]) -> f32 {
    k.windows(2).fold(0.0f32, |l, w| l + segment_length(&w[0], &w[1], 1.0, scale))
}

/// The curve's parameter at the arc length s, through the length table UpdateSpline makes (10 equal steps a segment, then
/// the end; read by straight lines).
pub fn spline_param(k: &[SplineKey], scale: [f64; 3], s: f32) -> f32 {
    let (mut far, mut last) = (0.0f32, (0.0f32, 0.0f32));
    if k.len() < 2 || s <= 0.0 {
        return k.first().map_or(0.0, |a| a.x);
    }
    let mut meet = |at: f32, u: f32| {
        let (s0, u0) = last;
        last = (at, u);
        (s < at).then(|| if at > s0 { u0 + (s - s0) / (at - s0) * (u - u0) } else { u0 })
    };
    for (i, w) in k.windows(2).enumerate() {
        for j in 0..10 {
            let part = j as f32 / 10.0;
            let at = if j == 0 { far } else { far + segment_length(&w[0], &w[1], part, scale) };
            if let Some(u) = meet(at, i as f32 + part) {
                return u;
            }
        }
        far += segment_length(&w[0], &w[1], 1.0, scale);
    }
    meet(far, (k.len() - 1) as f32).unwrap_or((k.len() - 1) as f32)
}

/// A spline mode with its curve, and for TFTRuntimeFloatTimeSplineMovement its PositionCurve (an FRuntimeFloatCurve: the
/// share of its length for the share of its time).
struct MoveCurve {
    keys: Vec<SplineKey>,
    mode: Value,
    timing: Option<Vec<(f64, f64)>>,
}

impl MoveCurve {
    fn of(mode: &ObjRef) -> MoveCurve {
        let timing = (mode.cls == n!("TFTRuntimeFloatTimeSplineMovement")).then(|| {
            let keys = mode.get_n(n!("PositionCurve")).get(n!("EditorCurveData")).get(n!("Keys")).items();
            keys.iter().map(|k| (vnum(k, n!("Time"), 0.0), vnum(k, n!("Value"), 0.0))).collect()
        });
        let mode = Value::Obj(mode.clone());
        MoveCurve { keys: spline_keys(&mode), mode, timing }
    }

    /// A time-based spline's place from the start point and its tangent at the (eased) share t of its time, for the way to
    /// the target point: at that share of its length (bUseConsistentSpeed), or at the curve's parameter t.
    fn at(&self, t: f64, way: [f64; 3]) -> ([f64; 3], [f64; 3]) {
        let (k, scale) = (&self.keys, spline_scale(&self.mode, len3(way)));
        let even = self.timing.is_some() || self.mode.get(n!("bUseConsistentSpeed")).truthy();
        let t = match self.timing.as_ref().filter(|c| !c.is_empty()) {
            Some(c) => crate::image::eval_curve(c.len(), |i| c[i], false, t).clamp(0.0, 1.0),
            None => t,
        };
        let u = if even { spline_param(k, scale, (t * spline_len(k, scale) as f64) as f32) } else { t as f32 };
        on_curve(k, scale, u, way)
    }
}

/// The curve's place and tangent at the parameter u, each axis times its scale, in the curve's own frame (X from its start
/// to its target).
fn spline_eval(k: &[SplineKey], scale: [f64; 3], u: f32) -> ([f64; 3], [f64; 3]) {
    let ax = |v: [f64; 3]| [v[0] * scale[0], v[1] * scale[1], v[2] * scale[2]];
    let Some(last) = k.last() else { return ([0.0; 3], [1.0, 0.0, 0.0]) };
    if u < k[0].x || k.len() == 1 {
        return (ax(k[0].p), ax(k[0].leave));
    }
    if u >= last.x {
        return (ax(last.p), ax(last.arrive));
    }
    let i = k.partition_point(|a| a.x <= u) - 1;
    let (a, b) = (&k[i], &k[i + 1]);
    let diff = b.x - a.x;
    if a.how == 2 || diff <= 0.0 {
        return (ax(a.p), [0.0; 3]);
    }
    let al = ((u - a.x) / diff) as f64;
    if a.how == 0 {
        let d = [b.p[0] - a.p[0], b.p[1] - a.p[1], b.p[2] - a.p[2]];
        return (ax([a.p[0] + d[0] * al, a.p[1] + d[1] * al, a.p[2] + d[2] * al]), ax(d));
    }
    // the four weights of the places and tangents are single floats
    let (al, w) = (al as f32, diff as f64);
    let al2 = al * al;
    let al3 = al * al2;
    let (k0, k1, k2, k3) = ((((al3 + al3) - al2 * 3.0) + 1.0) as f64, (al + (al3 - (al2 + al2))) as f64, (al3 - al2) as f64, (al2 * 3.0 - (al3 + al3)) as f64);
    let place = |i: usize| a.p[i] * k0 + a.leave[i] * w * k1 + b.arrive[i] * w * k2 + b.p[i] * k3;
    let slope = |i: usize| {
        let (t0, t1) = (a.leave[i] * w, b.arrive[i] * w);
        (t0 + ((t1 * 3.0 + t0 * 3.0 + a.p[i] * 6.0) - b.p[i] * 6.0) * al2 as f64 + (((a.p[i] * -6.0 + t0 * -4.0) - (t1 + t1)) + b.p[i] * 6.0) * al as f64) * (1.0 / w)
    };
    (ax([place(0), place(1), place(2)]), ax([slope(0), slope(1), slope(2)]))
}

/// Where a thing on the curve stands from its start point, and its tangent, in the world's axes: the curve's frame turned so
/// that its X axis points along `way`, the start's way to the target point (yaw and pitch, no roll): the way's angles in
/// degrees, their quaternion, the place and the tangent turned by it. The last bit counts: a curve ends a hair beside its
/// target, the next missile starts from there at that same target, and its curve lies along the hair (Ahri's spread).
pub fn on_curve(k: &[SplineKey], scale: [f64; 3], u: f32, way: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let (p, t) = spline_eval(k, scale, u);
    let yaw = crate::bionic::atan2(way[1], way[0]).to_degrees();
    let pitch = crate::bionic::atan2(way[2], (way[0] * way[0] + way[1] * way[1]).sqrt()).to_degrees();
    let q = crate::rotation::quaternion([pitch, yaw, 0.0]);
    (crate::rotation::turned_place(q, p), crate::rotation::turned_place(q, t))
}

/// How far a spline movement (TFTFixedSpeedSplineMovement) carries its thing: the length of its curve with the axes it
/// scales stretched by the distance (spline_len: a float).
pub fn spline_length(mode: &Value, distance: f64) -> f64 {
    spline_len(&spline_keys(mode), spline_scale(mode, distance)) as f64
}

/// The way along its curve of a thing that starts at v0 and gains `acc` a second for `el` seconds
/// (TFTAcceleratingSplineMovement): at `top` (when above v0) from then on, and no way back for a slowing one. The three
/// speeds are floats, all else doubles.
pub(crate) fn accelerated(el: f64, v0: f32, acc: f32, top: f32) -> f64 {
    if el <= 0.0 {
        return 0.0;
    }
    let (v, a, m) = (v0 as f64, acc as f64, top as f64);
    let stop = if v0 > 0.0 && acc < 0.0 { -v / a } else { f64::MAX };
    let t_top = if v0 < top && acc > 0.0 && top > 0.0 { (m - v) / a } else { f64::MAX };
    let t = el.min(stop).min(t_top);
    let d = t * v + t * a * 0.5 * t;
    if t < el && t_top < stop { (el - t_top) * m + d } else { d }
}

/// The same on a straight way (TFTAcceleratingMovement): the time to the top speed a float, and a slowing thing comes back
/// once its speed is used up.
pub(crate) fn accelerated_straight(el: f64, v0: f32, acc: f32, top: f32) -> f64 {
    let t_top = if acc > 0.0 && v0 < top { ((top - v0) / acc) as f64 } else { f64::MAX };
    let half = acc as f64 * 0.5;
    if t_top <= el {
        t_top * half * t_top + t_top * v0 as f64 + (el - t_top) * top as f64
    } else {
        el * half * el + el * v0 as f64
    }
}

/// The share of its way an accelerating thing has gone: the way's length and one over it are single floats.
fn gone_share(len: f64, gone: f64) -> f64 {
    let l = len as f32;
    if l <= 1e-8 { 0.0 } else { (1.0 / l) as f64 * gone.min(l as f64) }
}

/// The velocity of TFTAcceleratingWithHeightMovement `el` seconds after its start on the way `way`, at the share `s` of its
/// time: along the ground the accelerating mode's (none from the end on), up the way's height and the arc's over its time.
fn lofted_velocity(way: [f64; 3], (v0, acc, top): (f32, f32, f32), el: f64, s: f64, h: f64) -> [f64; 3] {
    let len = (way[0] * way[0] + way[1] * way[1] + way[2] * way[2]).sqrt();
    let whole = accel_time(len, (v0, acc, top));
    let t_top = if acc > 0.0 && v0 < top { ((top - v0) / acc) as f64 } else { f64::MAX };
    let v = if s >= 1.0 || len <= 1e-8 { 0.0 } else { (if t_top <= el { top as f64 } else { el * acc as f64 + v0 as f64 }) / len };
    let up = if whole > 0.0 { way[2] / whole + (4.0 - 8.0 * s) * h / whole } else { 0.0 };
    [way[0] * v, way[1] * v, up]
}

/// An accelerating straight mode's InitialMoveSpeed, Acceleration and MaxSpeed (floats).
fn line_speeds(mv: &Value) -> (f32, f32, f32) {
    let v0 = vnum(mv, n!("InitialMoveSpeed"), vnum(mv, n!("InitialSpeed"), 0.0)) as f32;
    (v0, vnum(mv, n!("Acceleration"), 0.0) as f32, vnum(mv, n!("MaxSpeed"), 0.0) as f32)
}

/// How long TFTAcceleratingMovement takes over `len` (the time to the top speed a float).
fn accel_time(len: f64, (v0, acc, top): (f32, f32, f32)) -> f64 {
    if len <= 0.0 {
        return 0.0;
    }
    if acc <= 0.0 {
        return if v0 > 0.0 { len / v0 as f64 } else { 0.0 };
    }
    if v0 < top {
        let t = ((top - v0) / acc) as f64;
        let d = v0 as f64 * t + (acc * 0.5) as f64 * t * t;
        if d < len {
            return (len - d) / top as f64 + t;
        }
    }
    let (v, half) = (v0 as f64, acc as f64 * 0.5);
    ((len * half * 4.0 + v * v).max(0.0).sqrt() - v) / (half + half)
}

/// The time a thing that accelerates so (accelerated) has gone `len` when it starts at `start`
/// (TFTAcceleratingSplineMovement): with the top speed reached on the way (start + the time to it) + what is left / the top
/// speed, else the smaller root that is not negative.
pub(crate) fn accelerated_end(start: f64, len: f64, v0: f32, acc: f32, top: f32) -> f64 {
    let (v, a, m) = (v0 as f64, acc as f64, top as f64);
    if v0 < top && acc > 0.0 && top > 0.0 {
        let t = (m - v) / a;
        let d = t * v + t * a * 0.5 * t;
        if d < len {
            return (t + start) + (len - d) / m;
        }
    }
    let t = if a.abs() <= 1e-8 {
        len / v.max(9.999999747378752e-5)
    } else {
        let q = v * v + (a + a) * len;
        if q >= 0.0 {
            let (up, down) = ((q.sqrt() - v) / a, (-v - q.sqrt()) / a);
            let up = if up >= 0.0 { up } else { f64::MAX };
            if down >= 0.0 && down < up { down } else { up }
        } else {
            f32::MAX as f64
        }
    };
    start + t
}

/// An accelerating spline mode's InitialSpeed, Acceleration and MaxSpeed.
fn spline_speeds(mv: &Value) -> (f32, f32, f32) {
    let v0 = vnum(mv, n!("InitialSpeed"), vnum(mv, n!("InitialMoveSpeed"), 0.0)) as f32;
    (v0, vnum(mv, n!("Acceleration"), 0.0) as f32, vnum(mv, n!("MaxSpeed"), 0.0) as f32)
}

/// The length a speed-based flight measures from its start point to its target point: in 3-D. TFTFixedSpeedMovement and
/// TFTFixedSpeedWithHeightMovement end at the start time + the 3-D distance / MoveSpeed (doubles; the speed a float); the
/// fixed-speed spline scales its curve by the same 3-D distance. The points carry the timeline part's Source / Target
/// Position Z. `height` is the start's height less the target's (ProjectileN::drop). TFTAcceleratingMovement's length is 3-D
/// too, and so is its child's with a height.
pub fn flight_distance(cls: &str, dx: f64, dy: f64, height: f64) -> f64 {
    if height == 0.0 || !["TFTFixedSpeedMovement", "TFTFixedSpeedWithHeightMovement", "TFTFixedSpeedSplineMovement", "TFTAcceleratingSplineMovement", "TFTAcceleratingMovement", "TFTAcceleratingWithHeightMovement"].contains(&cls) {
        return py_hypot(dx, dy);
    }
    (dx * dx + dy * dy + height * height).sqrt()
}

/// How long a thing takes to its target under one of the game's movement modes.
pub fn travel_time(mode: Option<&ObjRef>, distance: f64, window: f64) -> f64 {
    let Some(mode) = mode else { return window };
    let mv = Value::Obj(mode.clone());
    let cls = mode.cls.as_str();
    if cls == "TFTFixedSpeedSplineMovement" {
        let v = vnum(&mv, crate::n!("MoveSpeed"), 0.0);
        return if v > 0.0 { spline_length(&mv, distance) / v } else { 0.0 };
    }
    if ["TFTFixedSpeedMovement", "TFTFixedSpeedWithHeightMovement"].contains(&cls) {
        let v = vnum(&mv, crate::n!("MoveSpeed"), 0.0);
        return if v > 0.0 { distance / v } else { 0.0 };
    }
    // the curve is measured as UpdateSpline does (10 steps a segment) and its length taken as a float; the end is the start
    // time + the accelerating time over that length (InitialSpeed, Acceleration, MaxSpeed). Draven's axe (CD_Draven19_Spell)
    // thus flies its curve's length, not the straight distance.
    let distance = if cls == "TFTAcceleratingSplineMovement" { f32r(spline_length(&mv, distance)) } else { distance };
    if ["TFTAcceleratingMovement", "TFTAcceleratingWithHeightMovement"].contains(&cls) {
        return accel_time(distance, line_speeds(&mv));
    }
    if cls == "TFTAcceleratingSplineMovement" {
        let (v0, acc, top) = spline_speeds(&mv);
        return accelerated_end(0.0, distance, v0, acc, top);
    }
    if cls == "TFTTeleportMovement" {
        return 0.0;
    }
    window
}

/// Numbers added one after the other from 0.0 (Rust's f64 sum() starts at -0.0, so an empty list gives -0.0 there).
pub fn added_up(xs: impl Iterator<Item = f64>) -> f64 {
    xs.fold(0.0, |a, x| a + x)
}

/// A float made an int32: toward zero, held at the int32 ends, NaN 0, as Rust's `as` does.
pub fn int32_of(x: f64) -> i64 {
    x as i32 as i64
}

/// FMath::RoundToInt: x + 0.5 in single precision, then down.
pub fn round_to_int(x: f64) -> i64 {
    let r = f32r(x + 0.5);
    let t = int32_of(r);
    if r < f32r(t as f64) {
        t - 1
    } else {
        t
    }
}

/// A unit's collision capsule radius: 22 x the default capsule scale 2.5, whatever its star level or a timeline's scale
/// parts (chrono.rs).
pub const UNIT_RADIUS: f64 = 55.0;

/// The radius of an actor's collision capsule: one for all, an augment prop too. Every TFTCharacter, BP_AugmentProp's class
/// among them, takes the default capsule scale (2.5) on its class's own radius (22), whatever its asset's capsule says.
pub(crate) fn capsule(_u: &ObjRef) -> f64 {
    UNIT_RADIUS
}

/// Is the actor one a flight's collision meets? A unit on a hex, a benched one, one fighting off the grid (the mosh pit's
/// ghouls, Baron Nashor's instruments, Ionic Spark's fans: the unit's capsule), an augment prop. What an overlap does to it
/// its target rules decide: they take the grid's occupants, so only the lists hold those off it.
pub(crate) fn collides(u: &ObjRef) -> bool {
    let Some(e) = actor(u) else { return false };
    let a = act!(e);
    // (switched off by a script: World::collision_off)
    if u.props().contains_key(&n!("@no_collision")) {
        return false;
    }
    crate::augments::is_prop(u) || is_benched(u) || crate::world::is_loose(u) || (!a.left.get() && (a.coord.get().is_some() || crate::ride::fights_off_grid(u)))
}

/// Does an overlap target effect apply in this pass? Registering the effects applies them once (typically OnSpawn, before
/// the projectile's collision has overlapped any unit). Later overlaps, end-overlaps, level changes and army refreshes ask
/// for a refresh, which does nothing when bDoNotAutoRefreshTargets is set or the effect's DurationPolicy is Instant. That is
/// why Kennen's Instant GE_Kennen18_DashDamage_C deals nothing, while lasting effects (Ionic Spark, Evenshroud) apply as
/// units enter.
fn overlap_effect_lands(w: &World, te: &Value, is_refresh: bool) -> bool {
    if !is_refresh {
        return true;
    }
    if te.get(crate::n!("bDoNotAutoRefreshTargets")).truthy() {
        return false;
    }
    te.get(crate::n!("Effect"))
        .class_name()
        .map_or(false, |c| fnum(&w.image.class_defaults(c), n!("DurationPolicy"), asc::INSTANT as f64) as i64 != asc::INSTANT)
}

pub fn segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let nn = dx * dx + dy * dy;
    let k = if nn <= 0.0 { 0.0 } else { pmin(pmax(((p.0 - a.0) * dx + (p.1 - a.1) * dy) / nn, 0.0), 1.0) };
    py_hypot(p.0 - (a.0 + dx * k), p.1 - (a.1 + dy * k))
}

/// A rotation of a flight's root or shape: its yaw as a unit vector on the ground and its pitch (radians, up positive). No
/// flight rolls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub x: f64,
    pub y: f64,
    pub pitch: f64,
}

impl Turn {
    /// the world's axes (the identity rotation)
    pub const WORLD: Turn = Turn { x: 1.0, y: 0.0, pitch: 0.0 };
    /// FVector::ToOrientationQuat: yaw atan2(y, x), pitch atan2(z, the ground length); the zero vector gives the identity
    pub fn along(x: f64, y: f64, z: f64) -> Turn {
        let l = py_hypot(x, y);
        let pitch = if z == 0.0 { 0.0 } else { z.atan2(l) };
        if l > 0.0 { Turn { x: x / l, y: y / l, pitch } } else { Turn { x: 1.0, y: 0.0, pitch } }
    }
    /// the same rotation (Unreal's 1e-8 on the quaternion's parts)
    pub(crate) fn same(&self, o: &Turn) -> bool {
        (self.x - o.x).abs() <= 1e-8 && (self.y - o.y).abs() <= 1e-8 && (self.pitch - o.pitch).abs() <= 1e-8
    }
}

/// How far a point at p from its centre is from a rectangle of half sizes `half` (along the unit vector u, across it);
/// negative inside it, by the way out.
pub(crate) fn rect_distance(p: (f64, f64), u: (f64, f64), half: (f64, f64)) -> f64 {
    let (x, y) = ((p.0 * u.0 + p.1 * u.1).abs() - half.0, (p.1 * u.0 - p.0 * u.1).abs() - half.1);
    if x <= 0.0 && y <= 0.0 { x.max(y) } else { (x.max(0.0) * x.max(0.0) + y.max(0.0) * y.max(0.0)).sqrt() }
}

/// Where a rectangle of half sizes `half` (along the unit vector u, across it) that goes the way d (not nil) meets a point
/// at p from its centre with its corners rounded by `round`: the distance gone, the edge included, at the step's end too;
/// negative, the depth, for one it holds from the start; None: never. The point against the moving rectangle: the slabs of
/// the two rectangles widened by `round` one way each and the circles on the four corners, whichever is met first.
pub fn box_on_way(p: (f64, f64), d: (f64, f64), u: (f64, f64), half: (f64, f64), round: f64) -> Option<f64> {
    let gap = rect_distance(p, u, half) - round;
    if gap <= 0.0 {
        return Some(gap);
    }
    let q = (p.0 * u.0 + p.1 * u.1, p.1 * u.0 - p.0 * u.1);
    let v = (-(d.0 * u.0 + d.1 * u.1), -(d.1 * u.0 - d.0 * u.1));
    let mut best: Option<f64> = None;
    let mut meet = |t: f64| {
        if (0.0..=1.0).contains(&t) && best.map_or(true, |b| t < b) {
            best = Some(t);
        }
    };
    for (hx, hy) in [(half.0 + round, half.1), (half.0, half.1 + round)] {
        let (mut t0, mut t1) = (f64::NEG_INFINITY, f64::INFINITY);
        for (c, s, h) in [(q.0, v.0, hx), (q.1, v.1, hy)] {
            if s == 0.0 {
                if c.abs() > h {
                    t0 = f64::INFINITY;
                }
            } else {
                let (a, b) = ((-h - c) / s, (h - c) / s);
                t0 = t0.max(a.min(b));
                t1 = t1.min(a.max(b));
            }
        }
        if t0 <= t1 {
            meet(t0);
        }
    }
    let a = v.0 * v.0 + v.1 * v.1;
    for (cx, cy) in [(half.0, half.1), (half.0, -half.1), (-half.0, half.1), (-half.0, -half.1)] {
        let (ox, oy) = (q.0 - cx, q.1 - cy);
        let b = ox * v.0 + oy * v.1;
        let disc = b * b - a * (ox * ox + oy * oy - round * round);
        if disc >= 0.0 {
            meet((-b - disc.sqrt()) / a);
        }
    }
    best.map(|t| t * a.sqrt())
}

/// Where a ball that goes from `from` to `to` meets a point at p within `reach`: as box_on_way; its places are taken in
/// single floats (near 240,000 one steps by 1/64: units that stand mirrored to the way tie).
pub fn ball_on_way(p: (f64, f64), from: (f64, f64), to: (f64, f64), reach: f64) -> Option<f64> {
    let len = ((to.0 - from.0) * (to.0 - from.0) + (to.1 - from.1) * (to.1 - from.1)).sqrt() as f32 as f64;
    let d = ((to.0 - from.0) / len, (to.1 - from.1) / len);
    let s = ((from.0 as f32 - p.0 as f32) as f64, (from.1 as f32 - p.1 as f32) as f64);
    let (b, c) = (s.0 * d.0 + s.1 * d.1, s.0 * s.0 + s.1 * s.1 - reach * reach);
    if c <= 0.0 {
        return Some((s.0 * s.0 + s.1 * s.1).sqrt() - reach);
    }
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let t = if disc < 0.0001 { -b } else { -b - disc.sqrt() };
    (0.0..=len).contains(&t).then_some(t)
}

pub type ProjListener = Rc<dyn Fn(&World, Name, &ObjRef)>;

/// What a FireAtActor or FireAtLocation call says beside its actors (ProjectileN::fire_how, taken by the fire): the offset
/// of the start from the source's root (world axes: the two are added), the new target offset, and the height above the
/// board of the point fired at.
#[derive(Clone, Copy, Default)]
pub struct FireHow {
    pub source_offset: [f64; 3],
    pub target_offset: Option<[f64; 3]>,
    pub place_z: f64,
}

/// A thrown thing (TFTProjectile): flies at its target's position, re-planned as the target moves; arrives by time and
/// cannot miss; what it touches on the way hears OnOverlap.
pub struct ProjectileN {
    pub a: ActorN,
    pub pdata: Option<ObjRef>,
    pub task: Option<ObjRef>,
    /// Its Actor's Owner when spawned outside a timeline (TFTAbilityTask_SpawnProjectile): the spawn params' Owner when
    /// valid and unpooled, else OwningAbility->GetOwningActorFromActorInfo. Until a script fires it (fire_owner).
    pub actor_owner: RefCell<Option<ObjRef>>,
    /// a script fired it: the source of its last fire, or none (owner)
    fire_owner: RefCell<Option<Option<ObjRef>>>,
    pub src: RefCell<Option<ObjRef>>,
    pub tgt: RefCell<Option<ObjRef>>,
    pub mode: Option<ObjRef>,
    pub window: Cell<f64>,
    pub ticking: Cell<bool>,
    pub flying: Cell<bool>,
    pub arrived: Cell<bool>,
    /// its move reached its end (its instance's completed state): its evaluate of the same walk lands it (land)
    pub landing: Cell<bool>,
    /// its move was requested again for a new target actor: the first arrival the move reports is dropped
    /// (ProjectileN::retarget)
    pub retargeted: Cell<bool>,
    /// the time of its move's last update (a retarget takes the flight's fraction there)
    pub t_upd: Cell<f64>,
    pub t0: Cell<f64>,
    pub t1: Cell<f64>,
    pub p0: Cell<(f64, f64)>,
    pub p1: Cell<Option<(f64, f64)>>,
    pub listeners: RefCell<Vec<ProjListener>>,
    pub pname: Name,
    pub fixed: Cell<Option<(f64, f64)>>,
    pub t_first: Cell<Option<f64>>,
    /// Fire stores the single-precision start clock before the projectile can take its first actor tick.
    fire_clock: Cell<Option<f32>>,
    /// State 3: first_step is queued and has not yet planned the move or entered state 4.
    pending_step: Cell<bool>,
    /// where the flight started (its move's start point: a spline flight's length is measured from it)
    pub p_first: Cell<Option<(f64, f64)>>,
    /// an orbit's forward, taken when it starts (its move's start rotation)
    pub orbit_fwd: Cell<Option<(f64, f64)>>,
    pub radius: Cell<f64>,
    pub touched: RefCell<Vec<ObjRef>>,
    /// The collision primitive's own overlap list in Unreal's order (UPrimitiveComponent OverlappingComponents), what
    /// GetAllOverLappingActorsTargetData reads: a begin adds the new overlap at the end; an end is a swap removal, which
    /// moves the LAST entry into the hole. So the order is not the begin order once anything has left.
    pub overlap_order: RefCell<Vec<ObjRef>>,
    /// the frame up to which the given end + begin pairs have been taken (take_flickers)
    pub flick_upto: Cell<i64>,
    /// an overlap list of this projectile rebuilt from given begin and end rows (game_order), and how many of its rows are
    /// taken
    pub rec_list: RefCell<Vec<Name>>,
    pub rec_pos: Cell<usize>,
    /// its owner's capsule overlaps it now (the owner is in Unreal's list too, owner_overlap)
    pub owner_in: Cell<bool>,
    pub owner_tested: Cell<bool>,
    /// its owner has been inside: the order of its list is not known any more (ends_by_record)
    owner_was_in: Cell<bool>,
    /// the owner's begins and ends waiting to go into the rebuilt list after their frame's rows: (frame, begin, key, and of
    /// a begin with others in one query: how many stand before him)
    pub owner_ev: RefCell<Vec<(i64, bool, Name, usize)>>,
    /// Its root's rotation as its last evaluate left it, and its shape's place and rotation: the shape is detached from the
    /// root and follows it by a sweep of its own, before the root moves (move_shape)
    pub rot: Cell<Turn>,
    pub shape_at: Cell<(f64, f64)>,
    /// ... and its height above the board
    shape_z: Cell<f64>,
    pub shape_rot: Cell<Turn>,
    /// the rotation its move holds: the identity in a new one, then what its mode wrote last
    move_rot: Cell<Turn>,
    /// its collision is on: from its fire to its stop
    shape_on: Cell<bool>,
    /// the place, height above the board and rotation its move's last update left for its evaluate (the walk updates every
    /// mover first; the actors' places are written in the evaluates)
    next: Cell<Option<([f64; 3], Turn)>>,
    /// its move ended in this frame's walk: its evaluate tells the move's end
    walk_end: Cell<bool>,
    /// it was fired once (its spawn told, its id taken)
    fired: Cell<bool>,
    pub fire_how: Cell<FireHow>,
    /// TargetLocation: the point of its fire, its height above the board (target_root)
    fire_point: Cell<[f64; 3]>,
    /// state 7: the stop clock it lingers from; states 8 and 9: the destroy clock
    lingering: Cell<Option<f32>>,
    gone_at: Cell<Option<f32>>,
    /// its target is a timeline's TFTChronoActor (the timeline's place) and it follows it (bFollowTargetActor)
    pub follows: RefCell<Option<std::rc::Weak<crate::chrono::Player>>>,
    /// its target is another projectile (an actor without a hex) that it follows (bFollowTargetActor): Draven's rift
    /// (CD_Draven19_BladeRift, an orbit) circles the attach area of CD_Draven19_BladeRiftBase
    pub follows_flight: RefCell<Option<std::rc::Weak<ProjectileN>>>,

    /// its move has its target actor and follows it (follow_end): FireAtActor's always, a timeline part's only with
    /// bFollowTargetActor; without it the flight goes to where the target stood when it was fired. The target itself is kept
    /// for the waits, GetTarget and a retarget
    pub follow_target: Cell<bool>,
    pub current: RefCell<Option<ObjRef>>,
    pub overlap_effects: RefCell<Vec<(Vec<Value>, Option<ObjRef>)>>,
    /// how often its effects were registered anew (drop_registered): an older registration's ears are deaf
    registration: Cell<u32>,
    pub player: RefCell<Option<Rc<Player>>>,
    pub stays: Cell<bool>,
    pub given: RefCell<Vec<(usize, ObjRef, i64)>>,
    /// its overlap effects' source is told to refresh them at its attribute changes (hook_refresh)
    pub hooked: Cell<bool>,
    pub refreshing: Cell<bool>,
    /// the overlap effects' source's hex at the last look (a change refreshes them)
    pub src_coord: Cell<Option<(i32, i32)>>,
    /// its part's Target Position Z: an orbit's centre is the target actor's root raised by it
    pub tgt_off_z: Cell<f64>,
    /// its part's Target Position X, Y and PositionSpace: the target point is the target actor's root composed with the
    /// whole target offset, in the target's own axes for space 0, or whatever the space of a target it follows
    /// (target_offset, as a timeline move's). Tristana's MainBomb (CD_Tristana19_CastAnim_FinalShot) has one of (0, -35,
    /// 20).
    pub tgt_off_xy: Cell<(f64, f64, i64)>,
    /// a box wider than it is deep (CollisionShape Shape 0, BoxExtent.Y > X): its half width across the flight (0: a
    /// circle of `radius`)
    pub half_width: Cell<f64>,
    /// Its shape is a box (ProjectileData Shape 0): a rectangle of BoxExtent.X along its heading by BoxExtent.Y across, a
    /// square for the default 50 x 50 box, not a circle
    pub is_box: Cell<bool>,
    /// Its mode writes its rotation: bRotationFollowsVelocity (true by the classes' defaults), or bRotationMatchesTarget for
    /// an attached area. A projectile is spawned with its source actor's root rotation, so it lies along its source's facing
    /// at its fire; from its first step on its rotation is its move's output, the identity until the mode writes it: one
    /// that does not turn lies along the WORLD's axes whatever way it goes (turn_now), like Nunu's roaming area.
    pub turns: Cell<bool>,
    /// the id of the projectile this one stands for: its owner's next spawn row of the frame it spawned in (TickOrder
    /// spawns), 0 when there is none
    pub rec_id: Cell<u64>,
    /// its actor's number in the world's own pool, when no given row names it (ProjectilePool; 0: named by a row)
    pool_id: Cell<u64>,
    /// its actor has flown in an earlier life: the move handle still holds that life's number (retarget)
    flown: Cell<bool>,
    /// what its last fire asked (target, follow, spring) while a set-target has turned the move before it (retarget)
    asked: RefCell<Option<(Option<ObjRef>, bool, f32)>>,
    /// TargetActor where a set-target without a live move changed it alone: what scripts and waits read, while the flight's
    /// own move keeps the target it was asked with (retarget)
    named: RefCell<Option<ObjRef>>,
    /// a re-fire's new way (start, end), taken up by its step's move request (first_step): until then the old move runs on
    pub pending_way: Cell<Option<((f64, f64), Option<(f64, f64)>)>>,
    /// a re-fire's new heights (tgt_off_z, drop_base, drop), taken up by its step's move request (first_step): until then
    /// the old move keeps its 3-D slope and box pitch in the movement walk (Garen's re-fired line still flies its first move
    /// in that walk)
    pub pending_drop: Cell<Option<(f64, f64, f64)>>,
    /// a flight's drop, its start's height less its target's (a timeline started at SourceLocation; actors count at height
    /// 0), and its box's BoxExtent.Z: a flight turned along its velocity in 3-D pitches, and its box's ground footprint
    /// reaches X cos p + Z sin p along the flight (inside)
    pub drop: Cell<f64>,

    /// the flight's start height minus target local offset (without dynamic target actor pos_z), so follow_end
    /// updates drop as a followed target moves vertically (e.g. knockup)
    pub drop_base: Cell<f64>,
    pub half_height: Cell<f64>,
    /// an attached area's place against its holder, in the holder's own axes (X ahead, Y right, Z up; its module's
    /// Target / Source Position, PositionSpace 0, through the timeline's parameters)
    pub attach_offset: Cell<(f64, f64, f64)>,
    /// ... in the holder's own axes (PositionSpace 0)
    pub attach_own_axes: Cell<bool>,
    /// The guard while its first step runs: an end of its move told in it does nothing by itself.
    pub stepping: Cell<bool>,
    /// K2_DestroyActor came inside its own step (external_end)
    end_asked: Cell<bool>,
    /// TFTProjectile Linger: how long a stopped flight waits before its OnDestroy (states 6 -> 7 -> 8)
    pub linger: Cell<f64>,
    /// the data's Delay: the move's StartTime is the fire's time plus it (state 3)
    pub delay: Cell<f64>,
    /// the timeline part spawning it places it after its fire (Source offsets, SourceLocation): the fire's overlap test waits
    /// for that place (ProjectileN::fire_test at the spawn's end)
    pub spawn_hold: Cell<bool>,
    /// the fire's overlap test ran (fire_test): the first step's collision switch-on is then a no-op
    pub fire_tested: Cell<bool>,
    /// Its move's Easing (eased_percent), its params' own: every fire puts it into the move, whose update takes its time by
    /// it. Viego's swords (ExpoOut), Kayle's SwordGoesUp and four parts more have one.
    pub easing: Cell<u8>,
    /// The move's spring (ProjectileN::spring_step; the spring_ fields and mode_at below): SpringStiffness (a float; 0
    /// none), the spring's place (None until a move with a spring is requested), its velocity, the time of the move's last
    /// update and the mode's own place at that update (before the spring)
    /// the hold its part has on a phase while its flights live (gate_phase)
    gate: RefCell<Option<Rc<Cell<bool>>>>,
    /// a spline mode's curve, read once
    curve: RefCell<Option<Rc<MoveCurve>>>,
    /// a speed-based spline's curve length for its present way (curve_to_target)
    curve_len: Cell<Option<([f64; 3], f32)>>,
    pub spring_k: Cell<f32>,
    pub spring_at: Cell<Option<[f64; 3]>>,
    pub spring_v: Cell<[f64; 3]>,
    pub spring_last: Cell<f64>,
    pub mode_at: Cell<(f64, f64)>,
    /// the place and height its instance's last update wrote (None: a new instance)
    wrote: Cell<Option<((f64, f64), f64)>>,
}

impl ExtObj for ProjectileN {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "projectile"
    }
    fn actor(&self) -> Option<&ActorN> {
        Some(&self.a)
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        let system: ExtRef = self.a.asc.clone();
        t.ext(&system);
        t.held(&self.a.target);
        self.task.iter().chain(&self.mode).for_each(|x| t.obj(x));
        for x in [&self.actor_owner, &self.src, &self.tgt, &self.current, &self.named] {
            t.held(x);
        }
        if let Some(Some(x)) = self.fire_owner.borrow().as_ref() {
            t.obj(x);
        }
        self.touched.borrow().iter().chain(self.overlap_order.borrow().iter()).for_each(|x| t.obj(x));
        for (l, x) in self.overlap_effects.borrow().iter() {
            l.iter().for_each(|v| t.value(v));
            x.iter().for_each(|x| t.obj(x));
        }
        self.given.borrow().iter().for_each(|x| t.obj(&x.1));
        if let Some((Some(x), _, _)) = self.asked.borrow().as_ref() {
            t.obj(x);
        }
    }
}

impl crate::world::OverlapShape for ProjectileN {
    fn evaluated(&self, w: &World) {
        // a move's end is told at the end of the evaluate: a flight whose move ended in this frame's walk runs its state
        // machine at once, in the transform walk
        let over = self.walk_end.replace(false);
        self.evaluate(w);
        // a unit that left the board without its collision going off (World::collision_off)
        if self.touched.borrow().iter().any(|u| actor(u).map_or(true, |e| act!(e).dead()) || !collides(u)) {
            self.overlaps_here(w, None, true, false);
        }
        if !over || !self.flying.get() || self.a.destroyed.get() {
            return;
        }
        if self.pending_step.get() {
            // fired again by an overlap of this very step: the state machine finds state 3
            self.first_step(w);
        } else if self.landing.get() {
            self.land(w);
        }
    }
    fn meets(&self, w: &World, unit: &ObjRef) -> bool {
        let (at, r) = (self.shape_at.get(), self.shape_rot.get());
        self.flying.get() && !self.a.destroyed.get() && self.candidates(w, Some(unit)).iter().any(|c| self.query_finds(c, at, r))
    }
    fn unit_ends(&self, w: &World, unit: &ObjRef) {
        self.overlaps_here(w, Some(unit), true, false);
    }
    fn unit_begins(&self, w: &World, unit: &ObjRef) {
        self.overlaps_here(w, Some(unit), false, true);
    }
    fn gone(&self) -> bool {
        self.a.destroyed.get()
    }
    fn record_id(&self) -> u64 {
        self.rec_id.get()
    }
    fn collision_off(&self, w: &World, unit: &ObjRef) {
        if !self.flying.get() || self.a.destroyed.get() {
            return;
        }
        if self.touched.borrow().iter().any(|x| Rc::ptr_eq(x, unit)) {
            self.untouch(w, unit);
        } else if self.owner_in.get() && self.owner().is_some_and(|o| Rc::ptr_eq(&o, unit)) {
            self.owner_overlap(w, unit, false);
        }
    }
}

struct ProjTicker(Rc<ProjectileN>);
impl Ticker for ProjTicker {
    fn ticking(&self) -> bool {
        self.0.ticking.get()
    }
    /// the flight's move update (its movement component in the movement handler's walk)
    fn tick(&self, w: &World, dt: f64) {
        self.0.tick(w, dt)
    }
    fn label(&self) -> String {
        format!("Proj:{}", self.0.a.obj().name.as_str())
    }
    fn debug(&self) -> String {
        let p = &self.0;
        let key = |o: &ObjRef| actor(o).map(|e| act!(e).key.as_str().to_string()).unwrap_or_else(|| o.name.as_str().to_string());
        let inside: Vec<String> = p.touched.borrow().iter().map(key).collect();
        let tgt = p.tgt.borrow().as_ref().map(key).unwrap_or_default();
        format!(
            "{} data {} src {} t0 {:.4} t1 {:.4} from ({:.2}, {:.2}) to ({:.2}, {:.2}) drop {:.1} pos ({:.3}, {:.3}) r {:.1} box {:?} yaw {:.1} pitch {:.1} flying {} destroyed {} tgt {} in [{}] rec {:x}",
            p.a.obj().name.as_str(),
            p.pname.as_str(),
            p.src.borrow().as_ref().map(key).unwrap_or_default(),
            p.t0.get(),
            p.t1.get(),
            p.p0.get().0,
            p.p0.get().1,
            p.p1.get().unwrap_or_default().0,
            p.p1.get().unwrap_or_default().1,
            p.drop.get(),
            p.a.pos.get().0,
            p.a.pos.get().1,
            p.radius.get(),
            p.is_box.get().then(|| (p.radius.get(), p.half_width.get(), p.half_height.get())),
            p.shape_rot.get().y.atan2(p.shape_rot.get().x).to_degrees(),
            p.shape_rot.get().pitch.to_degrees(),
            p.flying.get(),
            p.a.destroyed.get(),
            tgt,
            inside.join(" "),
            p.rec_id.get()
        )
    }
    fn pre_physics(&self) -> bool {
        true
    }
    fn tick_key(&self) -> Option<Name> {
        Some(self.0.a.key)
    }
    /// the projectile's actor tick (TickGroup 0): an arrival no evaluate told, the Linger's end, the return to the pool
    fn actor_tick(&self, w: &World) {
        self.0.actor_step(w)
    }
}

impl ProjectileN {
    /// The board whose units its shape is tested against: its source's, else its target's; a source or target that is itself
    /// a projectile gives its own (Draven's blade rift, CD_Draven19_BladeRift, has the AttachTarget projectile for Source
    /// and Target). The overlap query itself is the world's (Unreal's): any actor's shape meets the fight's units; the
    /// engine's units are on boards. So one whose source and target stand on none meets those of the board it flies over
    /// (World::board_at): Heartsteel's car, a prop a script puts in the arena's middle, whose hit box drives over the enemy
    /// half (CD_Heartsteel19_PrismaticCarEntry).
    fn flight_board(&self, w: &World) -> Option<Rc<crate::world::Board>> {
        fn of(x: &Option<ObjRef>, depth: u8) -> Option<Rc<crate::world::Board>> {
            let o = x.as_ref()?;
            if let Some(b) = actor(o).and_then(|e| act!(e).board()) {
                return Some(b);
            }
            if depth > 0 {
                if let Some(p) = o.ext::<ProjectileN>() {
                    let (s, t) = (p.src.borrow().clone(), p.tgt.borrow().clone());
                    return of(&s, depth - 1).or_else(|| of(&t, depth - 1));
                }
            }
            None
        }
        of(&self.src.borrow().clone(), 3).or_else(|| of(&self.tgt.borrow().clone(), 3)).or_else(|| w.board_at(self.a.pos.get()))
    }

    /// Its collision shape at its set-up from the params it is spawned with: ONE shape, whole. The params' own when any
    /// field of it is another than the default (a box of 50 x 50 x 50, SphereRadius 50, a capsule of 50 and 100), else the
    /// data asset's, without one the default. Olaf's empowered throw (CD_Olaf19_Spell_HeroAugment) names
    /// DA_Olaf19_EmpoweredProjectile_HeroAugment, a box of 10 x 10 x 10. A box can be wider than deep: Qiyana's wave, 50 x
    /// 220. `ball`: the params' SphereRadius.
    fn take_shape(&self, own: &Value, ball: f64) {
        let side = |s: &Value, k: Name| vnum(&s.get(n!("BoxExtent")), k, 50.0);
        let sides = |s: &Value| [side(s, n!("X")), side(s, n!("Y")), side(s, n!("Z"))];
        let kind = |s: &Value| vnum(s, n!("Shape"), 0.0) as i64;
        let plain = kind(own) == 0 && sides(own) == [50.0; 3] && ball == 50.0 && vnum(own, n!("CapsuleRadius"), 50.0) == 50.0 && vnum(own, n!("CapsuleHalfHeight"), 100.0) == 100.0;
        let asset = self.pdata.as_ref().map(|d| Value::Obj(d.clone()).get(n!("CollisionShape"))).filter(|s| plain && s.truthy());
        let (s, ball) = asset.as_ref().map_or((own, ball), |s| (s, vnum(s, n!("SphereRadius"), 50.0)));
        let [x, y, z] = sides(s);
        let boxed = kind(s) == 0;
        self.is_box.set(boxed);
        self.radius.set(if boxed { x } else { ball });
        self.half_width.set(if boxed { y } else { 0.0 });
        self.half_height.set(z);
    }

    /// its source's key (the event stream names a flight's events by it)
    fn src_key(&self) -> String {
        if let Some(owner) = self
            .task
            .as_ref()
            .and_then(|t| t.ext_ref())
            .and_then(|e| e.as_task())
            .and_then(|t| t.base().ability_asc())
            .map(|a| a.owner())
        {
            if let Some(e) = actor(&owner) {
                return act!(e).key.as_str().to_string();
            }
        }
        self.spawn_owner().as_ref().and_then(actor).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default()
    }

    pub fn new(w: &World, cls: Name, data: Option<ObjRef>, task: Option<ObjRef>, mode: Option<ObjRef>, window: f64, name: Name) -> (ObjRef, Rc<ProjectileN>) {
        crate::vm::note_live("projectile", cls.as_str());
        if let Some(m) = &mode {
            crate::vm::note_live("movement mode", m.cls.as_str());
        }
        let key = Name::new(&format!("{}_{}", cls, w.handle()));
        let (obj, a) = ActorN::make(w, cls, key);
        let dv = data.clone().map(Value::Obj).unwrap_or(Value::None);
        let mode = match mode {
            Some(m) => Some(m),
            None => dv.get(crate::n!("MovementMode")).as_obj().cloned(),
        };
        obj.set(n!("ProjectileName"), Value::Str(name));
        let turns = match mode.as_ref().map(|md| md.get_n(if md.cls == n!("TFTAttachedMovement") { n!("bRotationMatchesTarget") } else { n!("bRotationFollowsVelocity") })) {
            Some(Value::Bool(b)) => b,
            _ => true,
        };
        let shape = dv.get(crate::n!("CollisionShape"));
        let radius = if vnum(&shape, crate::n!("Shape"), 1.0) as i64 != 0 { vnum(&shape, crate::n!("SphereRadius"), 0.0) } else { vnum(&shape.get(crate::n!("BoxExtent")), crate::n!("X"), 0.0) };
        let box_y = if vnum(&shape, crate::n!("Shape"), 1.0) as i64 == 0 { vnum(&shape.get(crate::n!("BoxExtent")), crate::n!("Y"), 0.0) } else { 0.0 };
        let p = Rc::new(ProjectileN {
            a,
            pdata: data,
            task,
            actor_owner: RefCell::new(None),
            fire_owner: RefCell::new(None),
            src: RefCell::new(None),
            tgt: RefCell::new(None),
            mode,
            window: Cell::new(window),
            ticking: Cell::new(false),
            flying: Cell::new(false),
            arrived: Cell::new(false),
            landing: Cell::new(false),
            retargeted: Cell::new(false),
            t_upd: Cell::new(0.0),
            t0: Cell::new(0.0),
            t1: Cell::new(0.0),
            p0: Cell::new((0.0, 0.0)),
            p1: Cell::new(None),
            listeners: RefCell::new(Vec::new()),
            pname: name,
            fixed: Cell::new(None),
            t_first: Cell::new(None),
            fire_clock: Cell::new(None),
            pending_step: Cell::new(false),
            p_first: Cell::new(None),
            orbit_fwd: Cell::new(None),
            radius: Cell::new(radius),
            touched: RefCell::new(Vec::new()),
            overlap_order: RefCell::new(Vec::new()),
            flick_upto: Cell::new(i64::MIN),
            rec_list: RefCell::new(Vec::new()),
            rec_pos: Cell::new(usize::MAX),
            owner_in: Cell::new(false),
            owner_tested: Cell::new(false),
            owner_was_in: Cell::new(false),
            owner_ev: RefCell::new(Vec::new()),
            rot: Cell::new(Turn::WORLD),
            shape_at: Cell::new((0.0, 0.0)),
            shape_z: Cell::new(0.0),
            shape_rot: Cell::new(Turn::WORLD),
            move_rot: Cell::new(Turn::WORLD),
            shape_on: Cell::new(false),
            next: Cell::new(None),
            walk_end: Cell::new(false),
            fired: Cell::new(false),
            fire_how: Cell::default(),
            fire_point: Cell::default(),
            lingering: Cell::new(None),
            gone_at: Cell::new(None),
            follows: RefCell::new(None),
            follows_flight: RefCell::new(None),

            follow_target: Cell::new(true),
            current: RefCell::new(None),
            overlap_effects: RefCell::new(Vec::new()),
            registration: Cell::new(0),
            player: RefCell::new(None),
            stays: Cell::new(false),
            given: RefCell::new(Vec::new()),
            hooked: Cell::new(false),
            refreshing: Cell::new(false),
            src_coord: Cell::new(None),
            tgt_off_z: Cell::new(0.0),
            tgt_off_xy: Cell::new((0.0, 0.0, 0)),
            half_width: Cell::new(box_y),
            is_box: Cell::new(vnum(&shape, crate::n!("Shape"), 1.0) as i64 == 0),
            turns: Cell::new(turns),
            rec_id: Cell::new(0),
            pool_id: Cell::new(0),
            flown: Cell::new(false),
            asked: RefCell::new(None),
            named: RefCell::new(None),
            pending_way: Cell::new(None),
            pending_drop: Cell::new(None),
            drop: Cell::new(0.0),

            drop_base: Cell::new(0.0),
            half_height: Cell::new(vnum(&shape.get(crate::n!("BoxExtent")), crate::n!("Z"), 50.0)),
            attach_offset: Cell::new((0.0, 0.0, 0.0)),
            attach_own_axes: Cell::new(false),
            stepping: Cell::new(false),
            end_asked: Cell::new(false),
            linger: Cell::new(vnum(&dv, crate::n!("Linger"), 0.0)),
            delay: Cell::new(vnum(&dv, crate::n!("Delay"), 0.0)),
            spawn_hold: Cell::new(false),
            fire_tested: Cell::new(false),
            // the move's SpringStiffness is the params' own, with no fall back to the data asset (Linger and Delay have
            // one): the spring is the spawning part's (module_projectile sets it from the part's ProjectileData).
            gate: RefCell::new(None),
            curve: RefCell::new(None),
            curve_len: Cell::new(None),
            easing: Cell::new(0),
            spring_k: Cell::new(0.0),
            spring_at: Cell::new(None),
            spring_v: Cell::new([0.0; 3]),
            spring_last: Cell::new(0.0),
            mode_at: Cell::new((0.0, 0.0)),
            wrote: Cell::new(None),
        });
        obj.set_ext(p.clone());
        (obj, p)
    }

    pub fn obj(&self) -> ObjRef {
        self.a.obj()
    }

    /// The overlap log (OVL_LOG), when on.
    fn log_overlap(&self, w: &World, unit: &ObjRef, begin: bool) {
        OVL_LOG.with(|l| {
            if let Some(v) = l.borrow_mut().as_mut() {
                let key = actor(unit).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default();
                v.push((w.now.get(), self.src_key(), key, begin, format!("{} {}", self.pname.as_str(), self.a.obj().name.as_str())));
            }
        });
    }

    /// The projectile stops flying (it arrived, was destroyed, its area ended): logged as an end of life (actor "*"), so a
    /// reader of the log does not count it inside a unit it never left by an end overlap.
    fn log_end(&self, w: &World) {
        OVL_LOG.with(|l| {
            if let Some(v) = l.borrow_mut().as_mut() {
                v.push((w.now.get(), self.src_key(), "*".to_string(), false, format!("{} {}", self.pname.as_str(), self.a.obj().name.as_str())));
            }
        });
    }

    fn touch(&self, w: &World, unit: &ObjRef) {
        self.log_overlap(w, unit, true);
        self.touched.borrow_mut().push(unit.clone());
        self.overlap_order.borrow_mut().push(unit.clone());
        w.unit_overlap_begin(unit, self.a.key);
        // (a given order has a row of a begin nobody hears too: it is taken before the test below)
        if self.rec_id.get() != 0 {
            if let Some(e) = actor(unit) {
                let (order, key) = (w.part::<crate::world::TickOrder>("tick order"), act!(e).key);
                if !order.flight_met(self.rec_id.get(), key) {
                    order.unmet.borrow_mut().push(crate::world::Unmet { frame: order.cur.get(), flight: self.rec_id.get(), unit: key, by: Name::new(&self.src_key()), what: Name::new(self.pname.as_str()), depth: self.depth_of(unit) });
                }
            }
        }
        if crate::world::is_loose(unit) {
            // (World::stands_loose: nothing is done to it; the zone's effects on the others are put on anew by its coming
            // too, as by anybody's: any actor but the flight's owner refreshes every registered effect. A new ghoul that
            // stands in Taric's Evenshroud gives a unit there whose sunder had gone the sunder again)
            self.put_on_entering(w, unit);
            return;
        }
        *self.current.borrow_mut() = Some(unit.clone());
        self.tell(w, n!("OnOverlap"));
        *self.current.borrow_mut() = None;
        self.put_on_entering(w, unit);
    }

    /// A unit that begins to overlap the flight gets its overlap effects that last (HasDuration) at once: each registered
    /// overlap effect gets a refresh request at a begin and at an end, and a refresh skips Instant ones. Kennen's dash
    /// (GE_Kennen18_DashDamage_C, Instant) deals nothing though it flies through enemies.
    fn put_on_entering(&self, w: &World, _unit: &ObjRef) {
        // the overlap handler adds the actor to its overlapping set and asks for a refresh of each of its overlap
        // registrations: a unit walking in gets the effects then (Evenshroud's sunder, Ionic Spark's shred).
        if self.refreshing.get() || self.a.destroyed.get() || self.overlap_effects.borrow().is_empty() || !self.hooked.get() {
            return;
        }
        self.refresh(w);
    }

    /// The owner's own capsule in the collision primitive's list. The begin-overlap handler skips the projectile's owner
    /// before it adds the actor to the projectile's own lists and broadcasts OnOverlap, but Unreal's component list
    /// (OverlappingComponents) has the owner's capsule like any other, so the owner takes a place in it and its leaving
    /// moves the last entry (swap removal) with no broadcast. The owner's overlap is found by the same test as any unit's
    /// and goes into both lists.
    fn owner_overlap(&self, w: &World, u: &ObjRef, now_in: bool) {
        let first = !self.owner_tested.replace(true);
        if self.owner_in.replace(now_in) == now_in {
            return;
        }
        let key = actor(u).map(|e| act!(e).key);
        // his capsule's list takes the flight and loses it as any unit's does (no test of the owner)
        if now_in {
            self.owner_was_in.set(true);
            w.unit_overlap_begin(u, self.a.key);
        } else {
            w.unit_overlap_end(u, self.a.key);
        }
        // the given rows of the frames before this one come first
        let cur = w.part::<crate::world::TickOrder>("tick order").cur.get();
        if crate::env_once!("FC_BEGINS").is_some() {
            eprintln!("OWNER f{} {} {} {}", cur, if now_in { "begin" } else { "end" }, self.a.obj().name.as_str(), self.pname.as_str());
        }
        // The update begins what the query found in the query's order, less those in the list already: he comes where the
        // walk of the scene's tree meets him, among the others that begin with him (overlap_tree, by_record), and goes to
        // the list's end like any; an end moves the last entry into the hole. His own begin and end are never broadcast, so
        // no given row has them: in the rebuilt list he stands behind as many as stand before him in ours, once his frame's
        // rows are in it.
        let before = self.overlap_order.borrow().len();
        if now_in {
            self.overlap_order.borrow_mut().push(u.clone());
        } else {
            swap_out(&mut self.overlap_order.borrow_mut(), u);
        }
        if let Some(k) = key {
            // (into the rebuilt list after this frame's rows: rec_advance)
            self.owner_ev.borrow_mut().push((cur, now_in, k, if first { before } else { usize::MAX }));
        }
    }

    /// The rebuilt list (rec_list) taken forward through the given rows of this projectile up to frame upto: a begin adds at
    /// the end, an end moves the last entry into the hole. False: no rows.
    fn rec_advance(&self, w: &World, upto: i64) -> bool {
        let id = self.rec_id.get();
        if id == 0 {
            return false;
        }
        let order = w.part::<crate::world::TickOrder>("tick order");
        let all = order.ovl.borrow();
        let Some(rows) = all.get(&id) else { return false };
        let mut pos = self.rec_pos.get();
        if pos == usize::MAX {
            let cur = order.cur.get();
            pos = rows.iter().position(|r| r.0 >= cur).unwrap_or(rows.len());
        }
        // a row of the current frame is taken only when the simulation itself has got there: an end of an actor it still has
        // inside, or a begin of one of the fight's actors it does not have yet, comes later in that frame than this moment,
        // and the rows after it wait with it. Actors that are not known here (another board's, props) are taken as they
        // come.
        let cur = order.cur.get();
        let mine: Vec<Name> = self.overlap_order.borrow().iter().filter_map(|u| actor(u).map(|e| act!(e).key)).collect();
        let known: Vec<Name> = self.flight_board(w).map(|b| b.all_units().iter().filter_map(|u| actor(u).map(|e| act!(e).key)).collect()).unwrap_or_default();
        let mut list = self.rec_list.borrow_mut();
        let mut held = false;
        while pos < rows.len() && rows[pos].0 <= upto {
            let (f, who, begin) = &rows[pos];
            Self::owner_into(&mut list, &mut self.owner_ev.borrow_mut(), *f - 1);
            if *f == cur && known.contains(who) && (*begin != mine.contains(who)) {
                held = true;
                break;
            }
            let at = list.iter().position(|x| x == who);
            match (begin, at) {
                (true, None) => list.push(*who),
                (false, Some(i)) => {
                    list.swap_remove(i);
                }
                _ => {}
            }
            pos += 1;
        }
        if !held {
            Self::owner_into(&mut list, &mut self.owner_ev.borrow_mut(), upto);
        }
        self.rec_pos.set(pos);
        true
    }

    /// The owner's waiting begins and ends of frames up to upto go into the rebuilt list.
    fn owner_into(list: &mut Vec<Name>, ev: &mut Vec<(i64, bool, Name, usize)>, upto: i64) {
        while ev.first().is_some_and(|e| e.0 <= upto) {
            let (_, begin, k, before) = ev.remove(0);
            let at = list.iter().position(|x| *x == k);
            match (begin, at) {
                (true, None) => list.insert(before.min(list.len()), k),
                (false, Some(i)) => {
                    list.swap_remove(i);
                }
                _ => {}
            }
        }
    }

    /// The overlap list in a given order. The order of Unreal's list comes from every begin and end there was (the swap
    /// removal, ProjectileN::overlap_order), actors of other boards and props among them, and from the physics query's order
    /// at each begin. When rows of those are given for this projectile, the list is rebuilt from them up to this frame (a
    /// begin adds at the end, an end moves the last entry into the hole), and the members here are put in that order; a
    /// member the rebuilt list lacks keeps its place after them. WHO is in the list does not change. None: no rows.
    pub fn game_order(&self, w: &World) -> Option<Vec<ObjRef>> {
        let id = self.rec_id.get();
        if id == 0 {
            return None;
        }
        let cur = w.part::<crate::world::TickOrder>("tick order").cur.get();
        if !self.rec_advance(w, cur) {
            return None;
        }
        let list = self.rec_list.borrow();
        let mut mine: Vec<(usize, usize, ObjRef)> = self
            .overlap_order
            .borrow()
            .iter()
            .enumerate()
            .map(|(i, u)| {
                let k = actor(u).map(|e| act!(e).key);
                (k.and_then(|k| list.iter().position(|x| *x == k)).unwrap_or(usize::MAX), i, u.clone())
            })
            .collect();
        mine.sort_by_key(|x| (x.0, x.1));
        Some(mine.into_iter().map(|x| x.2).collect())
    }

    /// The given "end, then begin" pairs of this projectile up to this frame (TickOrder::flickers, FC_FLICKER): each actor
    /// still in the list is taken out (the last one moves into its place) and added at the end. A diagnostic.
    pub fn take_flickers(&self, w: &World) {
        let id = self.rec_id.get();
        if id == 0 {
            return;
        }
        let order = w.part::<crate::world::TickOrder>("tick order");
        let cur = order.cur.get();
        // a first look takes this frame's pairs only (the id had other lives before)
        let from = match self.flick_upto.replace(cur) {
            i64::MIN => cur - 1,
            x => x,
        };
        if from >= cur {
            return;
        }
        let all = order.flickers.borrow();
        if all.is_empty() {
            return;
        }
        let mut frames: Vec<i64> = all.keys().copied().filter(|f| *f > from && *f <= cur).collect();
        frames.sort();
        for f in frames {
            for (pid, who) in &all[&f] {
                if *pid != id {
                    continue;
                }
                let mut list = self.overlap_order.borrow_mut();
                if let Some(i) = list.iter().position(|u| actor(u).is_some_and(|e| act!(e).key == *who)) {
                    let u = list.swap_remove(i);
                    list.push(u);
                }
            }
        }
    }

    /// A unit is no longer inside an area (what the overlap effects put on it comes off at the next refresh).
    fn untouch(&self, w: &World, unit: &ObjRef) {
        self.log_overlap(w, unit, false);
        self.touched.borrow_mut().retain(|u| !Rc::ptr_eq(u, unit));
        swap_out(&mut self.overlap_order.borrow_mut(), unit);
        w.unit_overlap_end(unit, self.a.key);
        *self.current.borrow_mut() = Some(unit.clone());
        self.tell(w, n!("OnEndOverlap"));
        *self.current.borrow_mut() = None;
        // the end of an overlap refreshes the registrations too: what they put on the unit comes off
        if !self.refreshing.get() && !self.a.destroyed.get() && !self.overlap_effects.borrow().is_empty() && self.hooked.get() {
            self.refresh(w);
        }
    }

    /// The overlap effects' source: the script's override, else the flight's own.
    fn effects_source(&self) -> Option<ObjRef> {
        self.overlap_effects.borrow().iter().find_map(|(_, s)| s.clone()).or_else(|| self.src.borrow().clone())
    }

    /// The overlap effects are target effects (RegisterOverlapEffects: each one's rules get one more, which takes out the
    /// actors the flight does not overlap), so they reach the units inside when the registration is made and when it
    /// refreshes: at kind 1, the SOURCE's Level changing (target_effects::hook_level), and kind 2, the source's army
    /// refreshing (World::refresh_army); every one of these names kinds 3. A refresh puts the effects on the units inside
    /// that lack them and takes them off those gone out; an Instant one never lands (overlap_effect_lands).
    pub fn refresh(&self, w: &World) {
        self.apply_overlap(w, true);
    }

    pub fn apply_overlap(&self, w: &World, is_refresh: bool) {
        if self.refreshing.get() || self.a.destroyed.get() || self.overlap_effects.borrow().is_empty() {
            return;
        }
        // one registration's refresh (its first application is the same without the holders): the effect's own rules pick,
        // those the flight does not overlap taken out (the rule the registration adds, the last); of those who carry it a
        // picked one gets the level of now, one whose effect is gone by itself is forgotten, any other loses it; then each
        // picked one without it gets it, one that had lost it too. Registration by registration. A unit in Vi's Evenshroud
        // area whose sunder has run out gets it anew when another one there dies.
        self.refreshing.set(true);
        let effects: Vec<(Vec<Value>, Option<ObjRef>)> = self.overlap_effects.borrow().clone();
        // (a first application is the last registration's alone)
        let first = if is_refresh { 0 } else { effects[..effects.len() - 1].iter().map(|x| x.0.len()).sum() };
        let each = effects.iter().flat_map(|(effs, source)| effs.iter().map(move |te| (te, source)));
        for (nth, (te, source)) in each.enumerate() {
            if nth < first || !overlap_effect_lands(w, te, is_refresh) {
                continue;
            }
            let Some(src) = source.clone().or_else(|| self.src.borrow().clone()).filter(is_actor) else { continue };
            let inside: Vec<ObjRef> = self.touched.borrow().clone();
            let among = |l: &[ObjRef], u: &ObjRef| l.iter().any(|x| Rc::ptr_eq(x, u));
            let picked: Vec<ObjRef> = crate::traits::target_effect_picks(w, &src, te).into_iter().filter(|u| is_actor(u) && among(&inside, u)).collect();
            let level = crate::traits::target_effect_level(w, &src, te).trunc();
            let held: Vec<(usize, ObjRef, i64)> = self.given.borrow().iter().filter(|g| g.0 == nth).cloned().collect();
            for (_, u, h) in held {
                let eff = asc::asc_of(&u).and_then(|s| s.effects.borrow().get(&h).cloned());
                let stays = eff.is_some() && among(&picked, &u);
                if !stays {
                    self.given.borrow_mut().retain(|g| !(g.0 == nth && g.2 == h && Rc::ptr_eq(&g.1, &u)));
                }
                match eff {
                    Some(eff) if stays => {
                        asc::set_effect_level(w, &eff, level as i64);
                    }
                    Some(eff) => remove_effect(w, &eff, false),
                    None => {}
                }
            }
            for unit in &picked {
                if self.given.borrow().iter().any(|g| g.0 == nth && Rc::ptr_eq(&g.1, unit)) || actor(unit).map_or(true, |e| act!(e).dead() || act!(e).left.get()) {
                    continue;
                }
                if let Some(h) = crate::traits::target_effect_put(w, &src, te, unit) {
                    if asc::asc_of(unit).map_or(false, |s| s.effects.borrow().contains_key(&h)) {
                        self.given.borrow_mut().push((nth, unit.clone(), h));
                    }
                }
            }
        }
        self.refreshing.set(false);
    }

    /// Its registered overlap effects come off: those on the units, then the registration and what it listens to.
    fn drop_registered(&self, w: &World) {
        self.release(w);
        self.overlap_effects.borrow_mut().clear();
        self.hooked.set(false);
        self.registration.set(self.registration.get() + 1);
    }

    /// The registration's refresh events (the effects' source is its owner and source; every overlap effect names
    /// AutomaticRefreshEvents 3): the source's level (the attribute "Level" of the source, when it changes) and its army
    /// (refreshed, World::refresh_army). Once a source is known.
    fn hook_refresh(self: &Rc<Self>, w: &World) {
        if self.hooked.get() || self.overlap_effects.borrow().is_empty() {
            return;
        }
        let Some(src) = self.effects_source() else { return };
        let Some(s) = asc::asc_of(&src) else { return };
        self.hooked.set(true);
        let (me, mine) = (Rc::downgrade(self), self.registration.get());
        s.attr_listeners.borrow_mut().entry(n!("Level")).or_default().push(Rc::new(move |w: &World, _n: Name, old: f64, new: f64| {
            if old != new {
                if let Some(p) = me.upgrade().filter(|p| p.registration.get() == mine) {
                    p.refresh(w);
                }
            }
        }));
        let Some(army) = crate::natives_board::army_of(w, &src) else { return };
        let me2 = Rc::downgrade(self);
        let f: Rc<dyn Fn(&World) -> bool> = Rc::new(move |w: &World| match me2.upgrade() {
            Some(p) if !p.a.destroyed.get() && p.registration.get() == mine => {
                p.refresh(w);
                true
            }
            _ => false,
        });
        w.army_refresh.borrow_mut().push((army, f));
    }

    /// The flight is gone: its registration goes, and with it what its overlap effects still have on anyone, in the order it was
    /// put on.
    fn release(&self, w: &World) {
        for (_, u, h) in std::mem::take(&mut *self.given.borrow_mut()) {
            let eff = asc::asc_of(&u).and_then(|s| s.effects.borrow().get(&h).cloned());
            if let Some(eff) = eff {
                remove_effect(w, &eff, false);
            }
        }
    }

    /// An area held on its holder (TFTAttachedMovement's update, in the movement walk like any move's): while its target
    /// actor is valid and not pooled the place is that actor's root as its last evaluate left it, with the target offset in
    /// the actor's own axes, and it never arrives; a dead unit is still a valid actor: the area stays on its body. The
    /// rotation is the actor's when bRotationMatchesTarget is set (Akali K/DA's skateboard, 200 x 190), else the world's
    /// axes. (Its timeline's end takes it out of the world: no end is told.)
    fn area_update(&self, w: &World) {
        let holder = match self.tgt.borrow().clone() {
            Some(t) if is_actor(&t) => Some(t),
            _ => self.src.borrow().clone(),
        };
        let he = holder.as_ref().and_then(actor);
        // (a timeline asked to stop waits for the flights of its persisting parts, Player::end: an area never arrives, so it
        // stays on its holder, dead too, until the instance goes: the attack areas of Nunu's roam lie on his body and hit
        // whoever walks past)
        let player_off = self.player.borrow().as_ref().map_or(false, |p| !p.playing.get() && !p.lingering.get());
        let holder_gone = he.as_ref().map_or(false, |e| act!(e).destroyed.get());
        // (no time ends it: the request's Duration, LifeSpan 30, is the timed modes' alone, and this mode asks its target
        // only. Gwen's mist and the areas of Evenshroud and Ionic Spark last however long their holder stands on the board)
        if player_off {
            self.destroy(w);
            return;
        }
        if holder_gone {
            // its holder gone or pooled, the attached move is over where it stands: it lands (OnArrived, its overlaps ended,
            // OnStopped, OnDestroy) in this frame's evaluate
            self.landing.set(true);
            self.walk_end.set(true);
            return;
        }
        let Some(e) = he else { return };
        // the holder's root as its last evaluate left it
        let at = w.walk_place(act!(e).key, act!(e).pos.get());
        let f = w.walk_forward(act!(e).key, act!(e).forward.get());
        let (ox, oy, oz) = self.attach_offset.get();
        // (its target point is the holder's root and the offset through its whole rotation: a tilted holder's own axes;
        // attach_offset has X and Y only where the offset is in them)
        let r = match w.walk_tilt(act!(e).key, act!(e).tilt.get()).filter(|_| self.attach_own_axes.get()) {
            Some(q) => crate::rotation::turned_place(q, [ox, oy, oz]),
            None => [ox * f.0 - oy * f.1, ox * f.1 + oy * f.0, oz],
        };
        let place = [at.0 + r[0], at.1 + r[1], act!(e).pos_z.get() + r[2]];
        // the moving step's spring follows the mode's place (ProjectileN::spring_step)
        let turn = if self.turns.get() { Turn::along(f.0, f.1, 0.0) } else { Turn::WORLD };
        self.next.set(Some((self.spring_step(w, place), turn)));
    }

    /// The units its shape can meet (all, or one), each with its place now and whether it is the flight's owner, whose
    /// overlaps the handlers skip but Unreal's list holds. A flight thrown from a place has no source unit: the board is its
    /// target's (flight_board). A flight nobody listens to has them too: every fired flight's shape is on, and its begins
    /// and ends stand in the unit's own list: one that leaves takes the list's last entry into its hole, so it moves the
    /// order in which a jump or a death ends the areas the unit stands in.
    fn candidates(&self, w: &World, only: Option<&ObjRef>) -> Vec<(ObjRef, (f64, f64), bool)> {
        let Some(board) = self.flight_board(w) else { return Vec::new() };
        let owner = self.owner();
        let place = |u: &ObjRef| act!(actor(u).unwrap()).pos.get();
        let units = board.overlap_candidates(w).into_iter().filter(collides).map(|u| (place(&u), u));
        units
            .chain(crate::augments::board_props(w, &board))
            .filter(|(_, u)| only.map_or(true, |x| Rc::ptr_eq(x, u)))
            .map(|(at, u)| {
                let own = owner.as_ref().is_some_and(|s| Rc::ptr_eq(s, &u));
                (u, at, own)
            })
            .collect()
    }

    fn holds(&self, u: &ObjRef, own: bool) -> bool {
        if own { self.owner_in.get() } else { self.touched.borrow().iter().any(|x| Rc::ptr_eq(x, u)) }
    }

    /// One begin or end, told as it happens.
    fn overlap_change(&self, w: &World, u: &ObjRef, own: bool, begin: bool) {
        // FC_BEGINS=OWNER (stderr, a diagnostic): each begin (and end) of a flight of that owner
        static BEGINS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        if let Some(k) = BEGINS.get_or_init(|| std::env::var("FC_BEGINS").ok()) {
            if self.src_key() == *k {
                let key = actor(u).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default();
                eprintln!("BEGIN {:.6} {} {} {} {}", w.now.get(), if begin { "begin" } else { "end" }, self.a.obj().name.as_str(), key, self.pname.as_str());
            }
        }
        if own {
            self.owner_overlap(w, u, begin);
        } else if begin {
            self.touch(w, u);
        } else {
            self.untouch(w, u);
        }
    }

    /// Begins that no way puts in order (the fire, a turn, a unit's own move, exact ties): the given order when there is one
    /// for this frame's begins of this flight (TickOrder::order_begins_of) or, for one whose id is not known, of the
    /// projectile's owner (TickOrder::order_begins; a lone begin only takes its row), else as they come: a query's in the
    /// order of its walk (overlap_tree), exact ties of a sweep in the board's.
    fn by_record(&self, w: &World, seen: &[(ObjRef, (f64, f64), bool)], order: &mut [usize]) {
        let slots: Vec<usize> = (0..order.len()).filter(|&k| !seen[order[k]].2).collect();
        if slots.is_empty() {
            return;
        }
        let keys: Vec<Name> = slots.iter().map(|&k| actor(&seen[order[k]].0).map_or(Name::new(""), |e| act!(e).key)).collect();
        // (the owner's rows are taken either way: a flight without an id goes by those left)
        let record = w.part::<crate::world::TickOrder>("tick order");
        let by_owner = record.order_begins(Name::new(&self.src_key()), &keys);
        let perm = if self.rec_id.get() == 0 { by_owner } else { record.order_begins_of(self.rec_id.get(), &keys) };
        // FC_TREE (stderr, a diagnostic): several begins in one query, and what put them in order
        if order.len() > 1 && crate::env_once!("FC_TREE").is_some() {
            let by = if perm.is_some() { "given order" } else { "tree" };
            eprintln!("TREE {:?} f{} {} {} by the {by}{}: {}", std::thread::current().id(), record.cur.get(), self.src_key(), self.pname.as_str(), if slots.len() < order.len() { ", the owner's place by the tree" } else { "" }, keys.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(" "));
        }
        if let Some(perm) = perm {
            let taken: Vec<usize> = perm.iter().map(|&k| order[slots[k]]).collect();
            for (&s, i) in slots.iter().zip(taken) {
                order[s] = i;
            }
        }
    }

    /// Ends told in one update of a flight that has given rows. Their order is the component's own list's
    /// (world::overlap_diff), and actors of other boards and props stand in it, so it is worked out on the rebuilt list
    /// (rec_list): its members less those that end now. Where the rows have no begin of one that is in it or ends now, the
    /// list is not known: then the order is the given ends'. That is one there since before the first frame, and the
    /// flight's owner, of whom no begin is told and whose place at the first update is ours (owner_overlap). Nor is it known
    /// once he has left: his hole has taken the last entry.
    fn ends_by_record(&self, w: &World, left: &mut [&ObjRef]) {
        let order = w.part::<crate::world::TickOrder>("tick order");
        let cur = order.cur.get();
        if left.len() < 2 || self.rec_id.get() == 0 || !self.rec_advance(w, cur - 1) {
            return;
        }
        let key = |u: &ObjRef| actor(u).map(|e| act!(e).key);
        let all = order.ovl.borrow();
        let Some(rows) = all.get(&self.rec_id.get()) else { return };
        let of_frame = |r: &&(i64, Name, bool)| r.0 == cur;
        let rows = &rows[self.rec_pos.get().min(rows.len())..];
        let ours: Vec<Name> = left.iter().filter_map(|u| key(u)).collect();
        // the run of ends in which the first of ours stands: other boards' may come before it
        let Some(first) = rows.iter().take_while(of_frame).position(|r| !r.2 && ours.contains(&r.1)) else { return };
        let from = rows[..first].iter().rposition(|r| r.2 || self.known_here(w, r.1)).map_or(0, |i| i + 1);
        let mut list = self.rec_list.borrow().clone();
        for r in &rows[..from] {
            match (r.2, list.iter().position(|k| *k == r.1)) {
                (true, None) => list.push(r.1),
                (false, Some(i)) => {
                    list.swap_remove(i);
                }
                _ => {}
            }
        }
        let ends: Vec<Name> = rows[from..].iter().take_while(|r| r.0 == cur && !r.2).map(|r| r.1).collect();
        let past = &all[&self.rec_id.get()][..self.rec_pos.get() + from];
        // (a begin of its own and no end since: the id had flights before)
        let begun = |k: &Name| past.iter().rev().find(|r| r.1 == *k).is_some_and(|r| r.2);
        let told = if !self.owner_was_in.get() && list.iter().all(begun) && ours.iter().all(|k| list.contains(k)) {
            let stay = list.iter().filter(|k| !ends.contains(k) && !ours.contains(k)).copied().collect();
            crate::world::overlap_diff(list, stay).0
        } else {
            ends
        };
        left.sort_by_key(|u| key(u).and_then(|k| told.iter().position(|x| *x == k)).unwrap_or(usize::MAX));
    }

    /// Does it stand in this flight?
    fn has_inside(&self, k: Name) -> bool {
        self.overlap_order.borrow().iter().any(|u| actor(u).is_some_and(|e| act!(e).key == k))
    }

    /// Is this one of the fight's own actors?
    fn known_here(&self, w: &World, k: Name) -> bool {
        self.flight_board(w).is_some_and(|b| b.all_units().iter().any(|u| actor(u).is_some_and(|e| act!(e).key == k)))
    }

    /// How much thinner the unit would have to be to stand out of the shape where that lies now (a diagnostic).
    fn depth_of(&self, u: &ObjRef) -> f64 {
        let (at, r, whole) = (self.shape_at.get(), self.shape_rot.get(), capsule(u));
        let Some(p) = actor(u).map(|e| act!(e).pos.get()).filter(|&p| self.meets_at(p, whole, at, r)) else { return 0.0 };
        let (mut out, mut inn) = (0.0, whole);
        for _ in 0..24 {
            let mid = (out + inn) / 2.0;
            if self.meets_at(p, mid, at, r) { inn = mid } else { out = mid }
        }
        whole - inn
    }

    /// Does the fresh query find this candidate in the shape at `at`, lying as `r`? (A dead owner's capsule is off.)
    fn query_finds(&self, c: &(ObjRef, (f64, f64), bool), at: (f64, f64), r: Turn) -> bool {
        let Some(e) = actor(&c.0) else { return self.meets_at(c.1, capsule(&c.0), at, r) && !c.2 };
        let u = act!(e);
        let met = match u.capsule_axis.get() {
            Some(axis) => self.meets_tilted([c.1.0, c.1.1, u.pos_z.get()], capsule(&c.0), axis, at, r),
            // (an upright one too, where a pitched box reaches past its ends)
            None => {
                let p = [c.1.0, c.1.1, u.pos_z.get()];
                self.meets_at(c.1, capsule(&c.0), at, r)
                    && (!self.past_core(r, self.shape_z.get(), p[2], capsule(&c.0)) || self.meets_tilted(p, capsule(&c.0), [0.0, 0.0, 1.0], at, r))
            }
        };
        met && !(c.2 && u.dead())
    }

    /// meets_at for a capsule that lies along `axis` (capsule.rs): now the heights count, and a box's third side.
    fn meets_tilted(&self, p: [f64; 3], unit: f64, axis: [f64; 3], at: (f64, f64), r: Turn) -> bool {
        let tall = 750.0 / UNIT_RADIUS * unit;
        let q = [at.0 - p[0], at.1 - p[1], self.shape_z.get() - p[2]];
        let (gap, reach, side) = match self.footprint(r) {
            Some(_) => {
                let (axes, size) = self.box_lying(r);
                (crate::capsule::box_from_core(q, axes, size, axis, tall - unit), unit, 2.0 * size.into_iter().fold(0.0, f64::max))
            }
            None => (crate::capsule::from_core(q, axis, tall - unit), self.radius.get() + unit, 2.0 * self.radius.get()),
        };
        (gap as f32) < (reach + 1e-6 * side.max(2.0 * tall)) as f32
    }

    /// Its box's axes and half sizes, lying as `r`.
    fn box_lying(&self, r: Turn) -> ([[f64; 3]; 3], [f64; 3]) {
        let (s, c) = r.pitch.sin_cos();
        ([[c * r.x, c * r.y, s], [-r.y, r.x, 0.0], [-s * r.x, -s * r.y, c]], [self.radius.get(), self.half_width.get(), self.half_height.get()])
    }

    /// Does its shape, lying as `r` and its middle at height `z`, reach past the ends of the core of an upright capsule (radius
    /// `unit`, its middle at `p`)? Its outline on the ground is all there is to it otherwise: what reaches furthest ahead does so
    /// at a height where the core still is. (A unit high up is met by nothing on the ground: ghouls thrown 1500 up, a champion coming
    /// down.)
    fn past_core(&self, r: Turn, z: f64, p: f64, unit: f64) -> bool {
        let tall = 750.0 / UNIT_RADIUS * unit;
        let up = if self.is_box.get() { self.half_height.get() * r.pitch.cos().abs() + self.radius.get() * r.pitch.sin().abs() } else { self.radius.get() };
        (z - p).abs() + up > tall - unit
    }

    /// The overlap update with a fresh query (UPrimitiveComponent::UpdateOverlaps): the shape where it stands against the
    /// units (or one) where they stand. First the ends of what it holds and no longer meets, then the begins, both in the
    /// order world::overlap_diff gives (each end's own swap removal on the component's list stays).
    fn overlaps_here(&self, w: &World, only: Option<&ObjRef>, ends: bool, begins: bool) {
        if !self.flying.get() || self.a.destroyed.get() {
            return;
        }
        let (at, r) = (self.shape_at.get(), self.shape_rot.get());
        let seen = self.candidates(w, only);
        if only.is_some() && seen.is_empty() {
            return; // a unit that is no candidate (off its hex in a leap): its own move ends nothing
        }
        let id = |u: &ObjRef| Rc::as_ptr(u) as usize;
        let held: Vec<ObjRef> = self.overlap_order.borrow().iter().filter(|u| only.map_or(true, |x| Rc::ptr_eq(x, u))).cloned().collect();
        let found: Vec<usize> = seen.iter().filter(|c| self.query_finds(c, at, r)).map(|c| id(&c.0)).collect();
        let (gone, news) = crate::world::overlap_diff(held.iter().map(id).collect(), found);
        if ends {
            // (one the query cannot find any more, dead, gone or off its hex, is among them)
            let mut left: Vec<&ObjRef> = gone.iter().filter_map(|g| held.iter().find(|u| id(u) == *g)).collect();
            self.ends_by_record(w, &mut left);
            for u in left {
                let own = !self.holds(u, false);
                if self.holds(u, own) {
                    self.overlap_change(w, u, own, false);
                    if self.a.destroyed.get() {
                        return;
                    }
                }
            }
        }
        if begins {
            let mut news: Vec<usize> = news.iter().filter_map(|g| seen.iter().position(|c| id(&c.0) == *g)).filter(|&i| !self.holds(&seen[i].0, seen[i].2)).collect();
            if let Some(board) = self.flight_board(w).filter(|_| news.len() > 1) {
                let found: Vec<&ObjRef> = news.iter().map(|&i| &seen[i].0).collect();
                news = crate::overlap_tree::order(w, &board, &found).into_iter().map(|k| news[k]).collect();
            }
            self.by_record(w, &seen, &mut news);
            for i in news {
                if !self.holds(&seen[i].0, seen[i].2) {
                    self.overlap_change(w, &seen[i].0, seen[i].2, true);
                    if self.a.destroyed.get() {
                        return;
                    }
                }
            }
        }
        self.owner_tested.set(true);
    }

    /// A flight's step is a SWEPT move of its shape. The shape's primitive is detached from the root; at each evaluate it is
    /// laid on the new root transform and moved there with a sweep, before the root moves. Nothing at all for a step of
    /// 0.0004 or less (squared 1.6e-7, a single float) with the same rotation: the shape stays where it was. A longer one is
    /// swept with the OLD rotation from the old place to the new; then, the shape at its new place and rotation, each unit
    /// met on the way and not on the list yet begins, in the order of the way, a unit passed again by the step's end
    /// included; then a fresh query ends what it no longer meets (the units only grazed among them) and begins what only the
    /// query found (a box that turned onto a unit). No handler asks a state: only a flight taken out of the world by one of
    /// them tells no more. Nothing defers any of it. The way's order is the distance gone, a single float; those the shape
    /// held from the start stand first, the deepest first; equal ones as the scene met them (by_record).
    fn move_shape(&self, w: &World, to: (f64, f64), z: f64, r: Turn) {
        let (from, old) = (self.shape_at.get(), self.shape_rot.get());
        // (the whole way, its height too: Kayle's swords go straight up, and Vayne tumbles under them)
        let (dx, dy, dz) = (to.0 - from.0, to.1 - from.1, z - self.shape_z.get());
        let long = (dx * dx + dy * dy + dz * dz) as f32 > 1.5999998e-7;
        if !long && old.same(&r) {
            return;
        }
        let seen = if long { self.candidates(w, None) } else { Vec::new() };
        let mut hits: Vec<(f32, usize)> = seen.iter().enumerate().filter(|(_, x)| !self.holds(&x.0, x.2)).filter_map(|(i, x)| self.meets_on_way(&x.0, x.1, from, (to, z), old).map(|t| (t, i))).collect();
        hits.sort_by(|x, y| x.0.total_cmp(&y.0));
        self.shape_at.set(to);
        self.shape_z.set(z);
        self.shape_rot.set(r);
        let mut order: Vec<usize> = hits.iter().map(|h| h.1).collect();
        let mut k = 0;
        while k < hits.len() {
            let n = hits[k..].iter().take_while(|h| h.0 == hits[k].0).count();
            self.by_record(w, &seen, &mut order[k..k + n]);
            k += n;
        }
        for i in order {
            if !self.holds(&seen[i].0, seen[i].2) {
                self.overlap_change(w, &seen[i].0, seen[i].2, true);
                if self.a.destroyed.get() {
                    return;
                }
            }
        }
        self.overlaps_here(w, None, true, true);
    }

    /// Its box on the ground, lying as `r`: the half sizes along its heading (BoxExtent.X, a pitched one X cos p + Z sin p)
    /// and across it (BoxExtent.Y); None: a ball. A unit's capsule (its radius: capsule; 750 half height) is so tall that
    /// height decides nothing but where a tall pitched box reaches past its ends (past_core).
    fn footprint(&self, r: Turn) -> Option<(f64, f64)> {
        (self.is_box.get() && self.half_width.get() > 0.0).then(|| (self.radius.get() * r.pitch.cos().abs() + self.half_height.get() * r.pitch.sin().abs(), self.half_width.get()))
    }

    /// Does the shape at `at`, lying as `r`, hold a unit of capsule radius `unit` standing at p? Closer than the reach +
    /// 0.000001 of the longest side of the two shapes' boxes (a unit's is 1500 tall at its own size), single floats.
    fn meets_at(&self, p: (f64, f64), unit: f64, at: (f64, f64), r: Turn) -> bool {
        let q = (p.0 - at.0, p.1 - at.1);
        let (gap, reach, side) = match self.footprint(r) {
            Some(half) => (rect_distance(q, (r.x, r.y), half), unit, 2.0 * self.radius.get().max(self.half_width.get()).max(self.half_height.get())),
            None => ((q.0 * q.0 + q.1 * q.1).sqrt(), self.radius.get() + unit, 2.0 * self.radius.get()),
        };
        (gap as f32) < (reach + 1e-6 * side.max(1500.0 / UNIT_RADIUS * unit)) as f32
    }

    /// Where on its way from `a` to `b`, lying as `r`, the shape meets a unit standing at p: the distance gone as a single
    /// float (box_on_way, ball_on_way), negative for one it held from the start; None: it does not. (b: with its height.) A
    /// box that reaches past the ends of the unit's capsule meets it later than its outline does (Sona's wave, 700 up, its
    /// nose slightly down).
    fn meets_on_way(&self, u: &ObjRef, p: (f64, f64), a: (f64, f64), (b, bz): ((f64, f64), f64), r: Turn) -> Option<f32> {
        let unit = capsule(u);
        match self.footprint(r) {
            Some(half) => {
                let d = (b.0 - a.0, b.1 - a.1);
                let flat = box_on_way((p.0 - a.0, p.1 - a.1), d, (r.x, r.y), half, unit)?;
                let (z, up) = (self.shape_z.get(), actor(u).map_or(0.0, |e| act!(e).pos_z.get()));
                let (axes, size) = self.box_lying(r);
                let (q, core) = ([a.0 - p.0, a.1 - p.1, z - up], 750.0 / UNIT_RADIUS * unit - unit);
                const UP: [f64; 3] = [0.0, 0.0, 1.0];
                let near = !self.past_core(r, z, up, unit) && !self.past_core(r, bz, up, unit);
                if near && (r.pitch == 0.0 || flat > 0.0) {
                    Some(flat)
                } else {
                    match crate::capsule::box_on_way_to_core(q, [d.0, d.1, bz - z], axes, size, UP, core, unit)? {
                        t if t > 0.0 => Some(t * (d.0 * d.0 + d.1 * d.1).sqrt()),
                        _ => Some(crate::capsule::box_and_core(q, axes, size, UP, core) - unit),
                    }
                }
            }
            None => {
                let flat = ball_on_way(p, a, b, self.radius.get() + unit)?;
                let (z, up) = (self.shape_z.get(), actor(u).map_or(0.0, |e| act!(e).pos_z.get()));
                if !self.past_core(r, z, up, unit) && !self.past_core(r, bz, up, unit) {
                    return Some(flat as f32);
                }
                let (d, core) = ([b.0 - a.0, b.1 - a.1, bz - z], 750.0 / UNIT_RADIUS * unit - unit);
                let q = [a.0 - p.0, a.1 - p.1, z - up];
                let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
                match crate::capsule::box_on_way_to_core(q, d, axes, [0.0; 3], [0.0, 0.0, 1.0], core, self.radius.get() + unit)? {
                    t if t > 0.0 => Some(t * (d[0] * d[0] + d[1] * d[1]).sqrt()),
                    _ => Some(crate::capsule::from_core(q, [0.0, 0.0, 1.0], core) - self.radius.get() - unit),
                }
            }
        }
        .map(|t| t as f32)
    }

    /// Its evaluate: the shape moves first (move_shape), then the root takes the place and the rotation its move's update
    /// left (`next`). A root moved without its shape leaves the shape beside it: it is laid on the new root as it lay on the
    /// old one.
    fn evaluate(&self, w: &World) {
        let Some(([x, y, z], r)) = self.next.take() else { return };
        let to = (x, y);
        let (shape, root) = (self.shape_at.get(), self.a.pos.get());
        let goal = if shape == root { to } else { (shape.0 + (to.0 - root.0), shape.1 + (to.1 - root.1)) };
        let high = if shape == root { z } else { self.shape_z.get() + (z - self.a.pos_z.get()) };
        self.move_shape(w, goal, high, r);
        // the root's own setter drops what is no other place and rotation
        let angles = |t: Turn| [t.pitch, t.y.atan2(t.x), 0.0];
        let turned = crate::world::turned_from(angles(r), angles(self.rot.get()));
        if turned || crate::world::moved_from([x, y, z], [root.0, root.1, self.a.pos_z.get()]) {
            self.a.pos.set(to);
            self.a.pos_z.set(z);  // its root's own height, as its mode has it
        }
        if turned {
            self.set_turn(r);
        }
    }

    /// The root's rotation as written.
    fn set_turn(&self, r: Turn) {
        self.rot.set(r);
        self.a.forward.set((r.x, r.y, 0.0));
    }

    /// Its height above the board at the share `a` of its straight way (an arc's own height left out).
    pub fn height_at(&self, a: f64) -> f64 {
        self.drop_base.get() + self.tgt_off_z.get() - self.drop.get() * a
    }

    /// The arc of the modes with a height at the share `a` of their time: H - 4 H (a - 0.5)^2, none from the end on.
    fn arc_at(&self, a: f64) -> f64 {
        let Some(m) = self.mode.as_ref().filter(|m| a < 1.0 && ["TFTFixedSpeedWithHeightMovement", "TFTFixedTimeWithHeightMovement", "TFTAcceleratingWithHeightMovement"].contains(&m.cls.as_str())) else { return 0.0 };
        let h = vnum(&Value::Obj(m.clone()), n!("Height"), 0.0) as f32 as f64;
        h - 4.0 * h * (a - 0.5) * (a - 0.5)
    }

    /// The rotation its move holds after an update that put it at `at`, at the share `a` of its time (`before`: the place
    /// its update before wrote): what its mode writes with bRotationFollowsVelocity, else the identity a new move has.
    fn turn_now(&self, at: (f64, f64), a: f64, before: Option<((f64, f64), f64)>) -> Turn {
        if !self.turns.get() {
            return Turn::WORLD;
        }
        let (s0, s1) = (self.p0.get(), self.p1.get().unwrap_or(self.p0.get()));
        let r = match self.mode.as_ref().map_or("", |m| m.cls.as_str()) {
            // toward the target from the new place; nothing written when every axis is within 1e-4 (the arrival keeps the
            // last one)
            "TFTFixedSpeedMovement" => {
                let d = (s1.0 - at.0, s1.1 - at.1, -self.drop.get() * (1.0 - a));
                if d.0.abs() <= 9.9999997e-05 && d.1.abs() <= 9.9999997e-05 && d.2.abs() <= 9.9999997e-05 {
                    return self.move_rot.get();
                }
                Turn::along(d.0, d.1, d.2)
            }
            // toward the target from the place its last update wrote (the zero vector in a new move, so one step of facing
            // away from the world's origin), no small-vector test
            "TFTFixedTimeMovement" => {
                let (p, z) = before.unwrap_or(((0.0, 0.0), -crate::natives_board::BOARD_Z));
                Turn::along(s1.0 - p.0, s1.1 - p.1, self.height_at(1.0) - z)
            }
            // along the velocity (E - S) / Duration, its Z with the arc's (4 - 8 t) H / Duration; the zero vector for a
            // Duration of 1e-4 or less
            "TFTFixedSpeedWithHeightMovement" | "TFTFixedTimeWithHeightMovement" => {
                if self.t1.get() - self.t0.get() <= 0.0001 {
                    Turn::WORLD
                } else {
                    let h = vnum(&Value::Obj(self.mode.clone().unwrap()), n!("Height"), 0.0) as f32 as f64;
                    Turn::along(s1.0 - s0.0, s1.1 - s0.1, -self.drop.get() + (4.0 - 8.0 * a) * h)
                }
            }
            // along the velocity, when an axis of it is above 1e-4; else along the way
            "TFTAcceleratingWithHeightMovement" => {
                let mv = Value::Obj(self.mode.clone().unwrap());
                let way = [s1.0 - s0.0, s1.1 - s0.1, -self.drop.get()];
                let v = lofted_velocity(way, line_speeds(&mv), a * (self.t1.get() - self.t0.get()), a, vnum(&mv, n!("Height"), 0.0) as f32 as f64);
                let d = if v.iter().any(|x| x.abs() > 9.999999747378752e-5) { v } else { way };
                Turn::along(d[0], d[1], d[2])
            }
            _ => Turn::along(s1.0 - s0.0, s1.1 - s0.1, -self.drop.get()),
        };
        self.move_rot.set(r);
        r
    }

    /// Its Actor's Owner: what its begin-overlap handler skips and the source of the target data its overlap queries build.
    /// A timeline part's flight takes the timeline instance's Owner: the actor the play named as Owner (the play task's
    /// source actor; the subsystem params' Owner). It stays that actor when a place replaces the instance's SourceActor. The
    /// player keeps one actor, its source. For a SpawnProjectile task (no timeline) it is the spawn params' Owner or the
    /// owning ability's OwnerActor.
    /// Every fire sets it anew: the projectile subsystem's own to the same Owner, a script's FireAtActor and FireAtLocation
    /// to the call's Source, or to nobody. A bounce (GA_Trickshot19_HandleAutoAttackBounce_C: Source = BouncingFrom) is told
    /// of the units beside the one it leaves, never of that one.
    pub fn owner(&self) -> Option<ObjRef> {
        if let Some(o) = &*self.fire_owner.borrow() {
            return o.clone();
        }
        self.spawn_owner()
    }

    /// A script fires it: the source is its owner. Who stands in it stays in the component's list: the old owner is one like the
    /// others from now on, and the new one is told of no more.
    fn owned_by_source(&self, source: Option<ObjRef>) {
        let was = self.owner();
        let is = |x: &ObjRef, o: &Option<ObjRef>| o.as_ref().is_some_and(|o| Rc::ptr_eq(o, x));
        *self.fire_owner.borrow_mut() = Some(source.clone());
        if was.as_ref().map_or(source.is_none(), |x| is(x, &source)) {
            return;
        }
        let old_in = self.owner_in.replace(false);
        let mut touched = self.touched.borrow_mut();
        if let Some(i) = touched.iter().position(|x| is(x, &source)) {
            touched.remove(i);
            self.owner_in.set(true);
        }
        touched.extend(was.filter(|_| old_in));
    }

    /// The end of a script's spawn: the subsystem tells OnSpawn, where the script may fire it (the source its owner for that
    /// fire), then fires it itself with the spawn's Owner, who has it from there on. So a bounce's source is told of its
    /// leaving, never of its being in it at the fire, and the thrower of nothing.
    pub fn spawner_has_it(&self) {
        let thrower = self.actor_owner.borrow().clone();
        if thrower.is_some() && self.fire_owner.borrow().is_some() {
            self.owned_by_source(thrower);
        }
    }

    fn spawn_owner(&self) -> Option<ObjRef> {
        self.player
            .borrow()
            .as_ref()
            .and_then(|pl| pl.source.as_obj().filter(|o| is_actor(o)).cloned())
            .or_else(|| self.actor_owner.borrow().clone())
            .or_else(|| self.src.borrow().clone())
    }

    /// Is its flight as long as its timeline part's window (a fixed-time movement)?
    pub fn by_window(&self) -> bool {
        match &self.mode {
            None => true,
            Some(m) => !SPEED_MODES.contains(&m.cls.as_str()),
        }
    }

    pub fn tell(&self, w: &World, event: Name) {
        // the step's delegate broadcasts: the event stream's projectile broadcast
        if matches!(event.as_str(), "OnFired" | "OnFire" | "OnArrived" | "OnStopped" | "OnDestroy" | "OnDestroyed") {
            crate::events::emit(|| crate::events::Ev::new(w.now.get(), &self.src_key(), crate::events::BROADCAST, crate::events::delegate_of(event.as_str()), 0.0, 0.0, ""));
        }
        let me = self.obj();
        if let Some(t) = self.task.as_ref().and_then(|t| t.ext_ref()).and_then(|e| e.as_task()) {
            t.base().fire(w, event, &[Value::Obj(me.clone())]);
        }
        let __held2: Vec<_> = self.listeners.borrow().clone();
        for f in __held2 {
            f(w, event, &me);
        }
        let list = me.get(event).unwrap_or(Value::None);
        w.fire(&list, &[Value::Obj(me)]);
    }

    pub fn fire_at(self: &Rc<Self>, w: &World, source: Option<ObjRef>, target: Option<ObjRef>, location: Option<(f64, f64)>) {
        self.fire_at_from(w, source, target, location, None)
    }

    /// fire_at, with the place a timeline started at a place (its source a location, not an actor) has it begin
    pub fn fire_at_from(self: &Rc<Self>, w: &World, source: Option<ObjRef>, target: Option<ObjRef>, location: Option<(f64, f64)>, start: Option<(f64, f64)>) {
        self.fire_at_opts(w, source, target, location, start, true)
    }

    pub fn fire_at_opts(self: &Rc<Self>, w: &World, source: Option<ObjRef>, target: Option<ObjRef>, location: Option<(f64, f64)>, start: Option<(f64, f64)>, start_at_source: bool) {
        // was_flying: it was fired before (a re-fire: its spawn is told, its id taken; FireAtLocation asks no state: it
        // fires an arrived or lingering one again too)
        let was_flying = self.fired.replace(true);
        if was_flying && self.a.destroyed.get() {
            return;
        }
        let pending = self.pending_step.get();
        // the fire clock is stored even if fired again while still in state 3 (pending first_step); keep a pre-populated
        // module_projectile backdated clock on the initial fire.
        if pending || (!was_flying && self.fire_clock.get().is_none()) {
            self.fire_clock.set(Some(w.now.get() as f32));
        }
        // a new fire is a new move request: a retarget's dropped first arrival does not carry into it
        self.retargeted.set(false);
        *self.src.borrow_mut() = source.clone();
        if !was_flying {
            // its actor tick stands in the world's set from its spawn to its return to the pool (its ability system never
            // does)
            w.tick_place_take(crate::world::TickKey::Flight(self.a.key));
            // the given id of this spawn: its owner's next untaken spawn row of the frame (TickOrder spawns)
            let order = w.part::<crate::world::TickOrder>("tick order");
            let key = Name::new(&self.src_key());
            let id = order.spawns.borrow().get(&order.cur.get()).and_then(|l| l.iter().find(|x| !x.2.get() && x.0 == key).map(|x| {
                x.2.set(true);
                x.1
            }));
            self.rec_id.set(id.unwrap_or(0));
            // whether that actor flew before this fight is in no row. It keeps the name of the part it was made for: another
            // part's name, or an earlier life in this fight, says it did; else it is taken for new
            let before = id.is_some_and(|id| {
                let named_for = order.proj_names.borrow().get(&id).copied();
                w.part::<PoolLives>("pool lives").0.borrow().contains_key(&id) || named_for.is_some_and(|x| !x.as_str().contains(&format!("-{}-", self.pname.as_str())))
            });
            self.flown.set(before);
            if id.is_none() {
                let a = w.part::<RefCell<ProjectilePool>>("projectile pool").borrow_mut().take(w.frame.get());
                self.pool_id.set(a);
                self.flown.set(w.part::<PoolLives>("pool lives").0.borrow_mut().insert(a, Rc::downgrade(self)).is_some());
            }
            // the rebuilt list of this life starts at its spawn's frame (game_order): the id's earlier rows are of earlier
            // lives
            if let Some(id) = id {
                // the id's latest life (PoolLives): a script holding an earlier life's object sees this one
                w.part::<PoolLives>("pool lives").0.borrow_mut().insert(id, Rc::downgrade(self));
                let cur = order.cur.get();
                let at = order.ovl.borrow().get(&id).map(|rows| rows.iter().position(|r| r.0 >= cur).unwrap_or(rows.len()));
                if let Some(at) = at {
                    self.rec_pos.set(at);
                    self.rec_list.borrow_mut().clear();
                }
            }
            // FC_RECID=OWNER (stderr, a diagnostic): the id each of that owner's projectiles takes at its spawn
            static RECID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
            if RECID.get_or_init(|| std::env::var("FC_RECID").ok()).as_deref() == Some(key.as_str()) {
                eprintln!("RECID f{} {} {:x}", order.cur.get(), self.a.obj().name.as_str(), id.unwrap_or(0));
            }
            // the projectile subsystem's spawn: the event stream's projectile spawn
            crate::events::emit(|| {
                let key = |o: &Option<ObjRef>| o.as_ref().and_then(actor).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default();
                let data = self.pdata.as_ref().map(|d| d.name.as_str().to_string()).unwrap_or_default();
                // a flight aimed at another flight (Draven's blades at their rift): that one's given name
                let rift = self.follows_flight.borrow().as_ref().and_then(|p| p.upgrade()).and_then(|p| order.proj_names.borrow().get(&p.rec_id.get()).copied());
                // (the request names a target actor only when the move has one: a part without bFollowTargetActor, Elise's web, none)
                let to = if target.is_some() && self.follow_target.get() { key(&target) } else { rift.map(|n| n.as_str().to_string()).unwrap_or_default() };
                crate::events::Ev::new(w.now.get(), &self.src_key(), crate::events::SPAWN, &data, 0.0, 0.0, &to)
            });
        }
        *self.tgt.borrow_mut() = target.clone();
        *self.named.borrow_mut() = None;
        self.asked.take();
        // the overlap effects' own source is known from here (registered at OnSpawn, before the flight is fired)
        self.hook_refresh(w);
        // the way and heights it flew before this fire (a re-fire tests its overlaps with the box still pitched and turned
        // along the old move, and the old move runs on in the movement walk until first_step's move request)
        let old_drop = (self.tgt_off_z.get(), self.drop_base.get(), self.drop.get());
        let how = self.fire_how.take();
        if let Some([x, y, z]) = how.target_offset {
            self.tgt_off_z.set(z);
            self.tgt_off_xy.set((x, y, 0));
        }
        if !was_flying {
            // it is spawned with its source actor's root rotation
            let f = source.as_ref().and_then(actor).map_or((1.0, 0.0, 0.0), |e| act!(e).forward.get());
            self.set_turn(Turn::along(f.0, f.1, 0.0));
        }
        if start_at_source || !was_flying {
            // the flight starts at a full 3-D point (the fire's start, or the root's location when that is zero). With
            // start_at_source (FireAtActor, FireAtLocation) that is the source's root + the source offset (the call's, else
            // the data asset's SourceOffset: Jhin's attack starts 200 below him, Nidalee's 20), its height included: a
            // bounce between two units knocked up has the short way between them in the air. Without it the projectile's own
            // root place. A timeline's flight sets its places after this (PlayChrono's projectile part: the Source / Target
            // Positions).
            let at = source.as_ref().and_then(actor).map(|e| (act!(e).pos.get(), act!(e).pos_z.get()));
            let o = if start_at_source { how.source_offset } else { [0.0; 3] };
            let (p, z) = at.unwrap_or((start.unwrap_or(location.unwrap_or((0.0, 0.0))), 0.0));
            self.a.pos.set((p.0 + o[0], p.1 + o[1]));
            self.a.pos_z.set(z + o[2]);
        }
        // its heights: from its root's to the target point's: the target actor's root (else the point fired at) with the
        // target offset
        let to = target.as_ref().and_then(actor).map(|e| (act!(e).pos.get(), act!(e).pos_z.get()));
        let off_z = self.tgt_off_z.get();
        self.drop_base.set(self.a.pos_z.get() - off_z);
        self.drop.set(self.a.pos_z.get() - to.map_or(how.place_z, |t| t.1) - off_z + self.target_sag(w, target.as_ref()));
        let point = to.unwrap_or((location.unwrap_or(self.a.pos.get()), how.place_z));
        self.fire_point.set([point.0.0, point.0.1, point.1]);
        // the way it flew before this fire (a re-fire tests its overlaps with the box still turned along it, below)
        let old_way = (self.p0.get(), self.p1.get());
        self.p0.set(self.a.pos.get());
        self.fixed.set(location);
        let tpos = target.as_ref().filter(|t| actor(t).is_some()).map(|t| self.target_point(w, t));
        self.p1.set(Some(tpos.unwrap_or(location.unwrap_or(self.a.pos.get()))));
        // a fire of a flight already stepped (a re-fire: FireAtLocation / FireAtActor on a flying projectile) is the same
        // fire: its clock stored, the state back to 3; its move request and OnFire are the next step's, the projectile's
        // next actor tick (the next frame's for a re-fire made in or after its tick). Garen's GA_Garen19_Spell re-fires its
        // line projectile from its OnFired: the second OnFire and his timeline's move (its SetTargetLocation) come a frame
        // later, and his spin's hits follow that flight.
        let refire = was_flying && !pending;
        // a second re-fire before that step: the way the step will request is this one's; the old move runs on until then
        if pending && self.pending_way.get().is_some() {
            self.pending_way.set(Some((self.p0.get(), self.p1.get())));
            self.pending_drop.set(Some((self.tgt_off_z.get(), self.drop_base.get(), self.drop.get())));
            self.p0.set(old_way.0);
            self.p1.set(old_way.1);
            self.tgt_off_z.set(old_drop.0);
            self.drop_base.set(old_drop.1);
            self.drop.set(old_drop.2);
            self.fire_clock.set(Some(w.now.get() as f32));
        }
        if refire {
            let new_drop = (self.tgt_off_z.get(), self.drop_base.get(), self.drop.get());
            self.tgt_off_z.set(old_drop.0);
            self.drop_base.set(old_drop.1);
            self.drop.set(old_drop.2);
            // the fire places the flight at its start and, its collision on, updates its overlaps there: a unit no longer
            // inside ends, and may begin again as the flight comes back over it (Garen's line hits a unit twice)
            // the fire sets the place only, no rotation, and the box turns along the new way only in the move's evaluate
            // (bRotationFollowsVelocity): this test keeps the old heading and pitch.
            // (the shape keeps its rotation: shape_rot)
            if self.arrived.replace(false) {
                self.t_first.set(None); // its move is over: none runs on
            }
            self.lingering.set(None);
            self.gone_at.set(None);
            self.flying.set(true);
            if self.shape_on.get() {
                self.shape_at.set(self.a.pos.get());
                self.shape_z.set(self.a.pos_z.get());
                self.overlaps_here(w, None, true, true);
                if self.a.destroyed.get() {
                    return;
                }
            }
            // the old move runs on until the step's move request replaces it: the fire set the place only. So Garen's line
            // still flies its old move, with the old heading and slope, in the walk, and turns to the new way in the step.
            self.pending_way.set(Some((self.p0.get(), self.p1.get())));
            self.pending_drop.set(Some(new_drop));
            self.p0.set(old_way.0);
            self.p1.set(old_way.1);
            self.fire_clock.set(Some(w.now.get() as f32));
            self.pending_step.set(true);
            let me = self.clone();
            w.next_pre_physics.borrow_mut().push(Box::new(move |w: &World| me.first_step(w)));
        }
        self.flying.set(true);
        self.landing.set(false);
        if pending && self.shape_on.get() {
            // fired again before its first step: placed at the new start, its collision on
            self.shape_at.set(self.a.pos.get());
            self.shape_z.set(self.a.pos_z.get());
            self.overlaps_here(w, None, true, true);
            if self.a.destroyed.get() {
                return;
            }
        }
        if !self.ticking.get() {
            self.ticking.set(true);
            w.add_ticker(Rc::new(ProjTicker(self.clone())));
        }
        if !was_flying {
            // the fire keeps the source, target and places and sets the state to 3 (fired); the flight's move request and
            // the OnFire broadcast are the projectile's step's (state 3 -> 4), run by its actor tick (TickGroup 0). A
            // projectile taken from the pool in a tick group ticks first in Unreal's newly spawned group after it (the
            // timeline pass's fires: after every unit's timelines, in fire order); fired after the tick groups (a timer, the
            // combat update), at the same frame's end (World::first_tick).
            // Mark state 3 pending before synchronous OnOverlap callbacks can re-fire the projectile.
            self.pending_step.set(true);
            let me = self.clone();
            w.first_tick(Box::new(move |w: &World| me.first_step(w)));
            self.fire_tested.set(false);
        }
        // the units standing in it are met by the fire's own test; one fired again after its stop has its collision switched
        // on again
        if !self.shape_on.get() && !self.spawn_hold.get() {
            self.fire_test(w);
        }
    }

    /// The fire's overlap test: the state is 3, the flight stands at its start and its collision goes on, so the units
    /// standing in the shape begin to overlap inside the fire (a timeline's part: in the timeline pass), before the first
    /// step's move request and OnFire (newly spawned group). The shape is registered from here (a unit moving into it before
    /// the first step meets it). The first step then changes nothing: the collision is on already.
    pub fn fire_test(self: &Rc<Self>, w: &World) {
        if !self.flying.get() {
            return;
        }
        self.fire_tested.set(true);
        self.shape_on.set(true);
        let me: std::rc::Weak<dyn crate::world::OverlapShape> = Rc::downgrade(&(self.clone() as Rc<dyn crate::world::OverlapShape>));
        w.overlap_register(self.a.key, me);
        // it lies as its root does: along its source's facing; one fired again keeps the rotation it has until its next step
        self.shape_at.set(self.a.pos.get());
        self.shape_z.set(self.a.pos_z.get());
        self.shape_rot.set(self.rot.get());
        self.overlaps_here(w, None, true, true);
    }

    /// State 3: request the flight's move from its saved fire clock, then broadcast OnFire; then, in the same call, state
    /// 4's arrival test: a move already over arrives (OnArrived) at once. A flight cancelled before its step (state 8) never
    /// fires.
    fn first_step(&self, w: &World) {
        if !self.flying.get() || !self.pending_step.replace(false) {
            return;
        }
        self.stepping.set(true);
        self.end_asked.set(false);
        // its movement component joins the movement list here, at its first request, in the first slot free NOW, or where a
        // given list has it. One fired again is on the list already.
        match w.part::<crate::world::TickOrder>("tick order").proj_names.borrow().get(&self.rec_id.get()).copied() {
            Some(rn) if self.rec_id.get() != 0 => w.move_register_named(self.a.key, rn),
            _ => w.move_register(self.a.key),
        }
        // told a target since its fire: that one stays its TargetActor in name, the move goes to the fire's (retarget)
        if let Some((t, follow, spring)) = self.asked.take() {
            let told = std::mem::replace(&mut *self.tgt.borrow_mut(), t);
            *self.named.borrow_mut() = told;
            self.follow_target.set(follow);
            self.spring_k.set(spring);
        }
        let source = self.src.borrow().clone();
        let target = self.tgt.borrow().clone();
        // the move's StartTime is the fire clock + Delay (a float): a delayed flight stands where it is for Delay, then
        // flies its whole time (CD_Ahri19_FoxFireAtTarget: Delay 0.1). The fire clock is stored as a float, Delay is added
        // in float, and only then is it widened to double: rounding up can push an otherwise exact-frame flight into the
        // next frame.
        let fire = self.fire_clock.take().unwrap_or(w.now.get() as f32);
        if let Some((a, b)) = self.pending_way.take() {
            self.p0.set(a);
            self.p1.set(b);
        }
        if let Some((toz, db, d)) = self.pending_drop.take() {
            self.tgt_off_z.set(toz);
            self.drop_base.set(db);
            self.drop.set(d);
        }
        // a new request is a new move: its start point, its times and what its mode keeps are taken anew; its mark for a
        // dropped arrival is the fire's, off, whatever a target told before this step did to the old move; and the actor's
        // handle holds a number from here on (retarget)
        self.retargeted.set(false);
        self.flown.set(true);
        // (fired again in the air: its old move runs until this request)
        let runs = self.t_first.take().is_some();
        self.orbit_fwd.set(None);
        self.spring_at.set(None);
        self.move_rot.set(Turn::WORLD);
        self.wrote.set(None);
        self.next.set(None);
        self.landing.set(false);
        self.plan(w, Some((fire + self.delay.get() as f32) as f64));
        self.emit_flight(w, &source, &target);
        // the request updates the new move and evaluates it at once: the flight stands at its first place, turned as its
        // mode writes, its shape swept there from where the fire put it and its begins and ends told here, before OnFire.
        // Its collision is on since the fire (fire_test).
        if self.stays.get() {
            self.area_update(w);
        } else {
            self.update_move(w);
        }
        self.evaluate(w);
        if runs {
            self.old_move_cancelled(w);
        }
        if !self.flying.get() || self.a.destroyed.get() {
            self.stepping.set(false);
            return;
        }
        self.tell(w, n!("OnFired"));
        self.stepping.set(false);
        if self.end_asked.replace(false) {
            self.external_end(w);
            return;
        }
        // a move over at its request told its end inside this tick, whose guard dropped it: the same tick finds it arrived
        // (state 4)
        if self.flying.get() && self.landing.get() && !self.pending_step.get() {
            self.land(w);
        }
    }

    fn emit_flight(&self, w: &World, source: &Option<ObjRef>, target: &Option<ObjRef>) {
        w.emit("projectile", || {
            let key = |o: &Option<ObjRef>| o.as_ref().and_then(actor).map(|e| act!(e).key.as_str().to_string());
            serde_json::json!({"name": self.pname.as_str(), "source": key(source), "target": key(target),
                "from": [self.p0.get().0, self.p0.get().1], "to": self.p1.get().map(|p| vec![p.0, p.1]),
                "radius": self.radius.get(), "until": self.t1.get()})
        });
    }

    /// Where a thing on a circle (circle_at) stands at the share `t` of its time, and the rotation it is given: along its
    /// way (Rell's speakers: GA_Rell19_Spell aims each cone 300 against the speaker's right vector, outward). The circle's
    /// centre is the target point; its start rotation is taken once, at the move's start (orbit_forward): the identity for a
    /// thing thrown at its own source, so Rell's speakers and Aphelios' chakrams do not turn with their caster's yaw.
    fn orbit_at(&self, t: f64) -> ((f64, f64), Turn) {
        let m = Value::Obj(self.mode.clone().unwrap());
        let centre = self.p1.get().unwrap_or((0.0, 0.0));
        let f = self.orbit_fwd.get().unwrap_or_else(|| orbit_forward(&m, self.p0.get(), centre, self.drop.get()));
        self.orbit_fwd.set(Some(f));
        let (at, way) = circle_at(&m, f, centre, t, self.t1.get() - self.t_first.get().unwrap_or(self.t0.get()));
        (at, Turn::along(way.0, way.1, 0.0))
    }

    /// The flight's forward (Unreal's GetActorForwardVector of its root): the root's rotation as its last evaluate left it
    /// (Turn). GA_Xayah19_Spell_C::GetRearMissileLocations sends the rear feather from the target to its place + this
    /// forward x 300 (400 on wave 2).
    pub fn forward(&self) -> (f64, f64, f64) {
        let r = self.rot.get();
        if r.pitch == 0.0 {
            return (r.x, r.y, 0.0);
        }
        (r.x * r.pitch.cos(), r.y * r.pitch.cos(), r.pitch.sin())
    }

    /// TargetActor, as scripts and waits read it.
    pub fn target_actor(&self) -> Option<ObjRef> {
        self.named.borrow().clone().or_else(|| self.tgt.borrow().clone())
    }

    /// GetTargetLocation: the root of its target actor now, no offset added, while that is there and not pooled, else the
    /// point of its fire; X, Y and the height above the board. The target actor of a flight that follows a timeline's place
    /// or another flight is that.
    pub fn target_root(&self) -> [f64; 3] {
        let named = self.named.borrow().clone();
        let tgt = named.or_else(|| self.tgt.borrow().clone().filter(|_| self.follow_target.get())).filter(|t| !crate::natives_more::pooled(t));
        let flight = self.follows_flight.borrow().as_ref().and_then(|p| p.upgrade()).filter(|p| !p.a.destroyed.get());
        if let Some(e) = tgt.as_ref().and_then(actor) {
            let (p, z) = (act!(e).pos.get(), act!(e).pos_z.get());
            return [p.0, p.1, z];
        }
        if let Some(q) = flight {
            return [q.a.pos.get().0, q.a.pos.get().1, q.a.pos_z.get()];
        }
        let place = self.follows.borrow().as_ref().and_then(|p| p.upgrade()).and_then(|p| p.location.get().map(|l| [l.0, l.1, p.place_height()]));
        place.unwrap_or(self.fire_point.get())
    }

    pub fn is_orbit(&self) -> bool {
        self.mode.as_ref().map_or(false, |m| m.cls == n!("TFTFixedTimeOrbitalMovement") || m.cls == n!("TFTOrbitalMovement"))
    }

    /// The projectile's set-target, for a flight with a live move: TargetActor is the new actor and the move is requested
    /// again for it, from a copy of the old one whose end is the new actor's place and which the mode's retarget has
    /// re-based. After it the move follows the new actor as any following move does (ProjectileN::follow_end); the source is
    /// no longer followed. A flight not stepped yet, or landed, takes the new target in name at most.
    /// The re-base: t is the fraction at the move's last update (1 or 0 when start and end time are within 1e-8, clamped to
    /// 0..1).
    /// TFTFixedSpeedMovement and TFTFixedSpeedWithHeightMovement (its arc height taken off the place first): when t < 1 the
    /// start becomes (place - end x t) / (1 - t) (the place keeps its fraction on the line to the new end), L = |end -
    /// start|, StartTime = then - t x L / MoveSpeed, EndTime = StartTime + L / MoveSpeed: from the place the flight flies on
    /// at its speed to the new end; when t >= 1 the start is the place and the times stay.
    /// TFTFixedTimeMovement: the start is end - (end - place) / (1 - t) (the place when 1 - t <= 0), the times kept.
    /// TFTFixedTimeWithHeightMovement: when t >= 1 the start is the place; else the start is the place (its arc height 4 h t
    /// (1 - t) taken off, height only) keeping its fraction to the new end when 1 - t is above 1e-4, the place itself
    /// otherwise; the times stay, except for a move not started, which starts at then.
    /// These four also drop the first arrival the move reports: a retargeted flight arrives one update after its end. The
    /// spline, accelerating, orbital and attached modes have an empty retarget: no re-base, no dropped arrival. The re-plan
    /// itself is the move update's (tick: a new end place).
    pub fn retarget(&self, w: &World, target: &ObjRef) {
        self.retarget_to(w, Aim::At(target));
    }

    /// The same for no actor at all (ChangeTargetActor(none)): TargetActor is none, and the move is asked again with the
    /// target point it had last and nobody to follow. It is a request like any other: a flight that stood at its end, its
    /// first arrival dropped by an earlier retarget, arrives in the call. Ashe's script asks so when an arrow's target dies
    /// and no enemy is left.
    /// Limit: a flight without a live move keeps its target's name (no script of 19.2 asks for it then).
    pub fn retarget_nobody(&self, w: &World) {
        self.retarget_to(w, Aim::Nobody);
    }

    /// The same for whoever the timeline's reference is: none is its own place (its TFTChronoActor), which has moved. Every
    /// flight is handed the reference's actor whichever that is, so the move is asked again as for a new unit, and its first
    /// arrival is dropped: True Damage Akali dashes to another unit, her timeline's place with her, and the bomb in the air
    /// lands a frame after its time.
    fn retarget_to(&self, w: &World, aim: Aim) {
        let target = aim.actor();
        // the setter asks only whether its move handle was ever used and its actor is there and not pooled. Then TargetActor
        // is written at once, and the move is asked again where there is one. Neither the stop nor the pool's reset clears
        // that handle. So a flight that has landed takes the new target until it is pooled, and one whose actor has flown
        // before takes it before its first step: both in name only (named), nothing flies otherwise. A new actor's before
        // its first step takes nothing
        if self.a.destroyed.get() {
            return;
        }
        if !self.flying.get() || self.arrived.get() || self.t_first.get().is_none() {
            if self.t_first.get().is_some() || self.flown.get() {
                *self.named.borrow_mut() = target.cloned();
            }
            return;
        }
        *self.named.borrow_mut() = None;
        // fired again in the air and not stepped yet: the move told is the old one, the next step asks the fire's own
        if self.pending_step.get() && self.asked.borrow().is_none() {
            *self.asked.borrow_mut() = Some((self.tgt.borrow().clone(), self.follow_target.get(), self.spring_k.get()));
        }
        self.rebase(w, aim);
        // the re-requested move is updated and evaluated in the call: a flight takes its new heading there, its overlaps
        // with it (Viego's swords turning toward a new target end on units no longer at the box's corner), an area stands on
        // its new holder
        // (the copy that is re-based gets one update of its own before the new move's: an arrival it reports is the one that
        // is dropped)
        if self.stays.get() {
            self.area_update(w);
        } else {
            self.update_move(w);
            self.landing.set(false);
            self.move_rot.set(Turn::WORLD);
            self.wrote.set(None);
            self.update_move(w);
        }
        self.evaluate(w);
        // a move over at its request tells its end inside the call, so its state machine runs and lands it there. Only its
        // own actor tick (first_step) holds that back and lands it itself. A spline whose nearer new target is already
        // behind its clock is such a case: Seraphine's notes thrown at a dead unit hit their new target in the frame they
        // are told
        if self.landing.get() && self.flying.get() && !self.a.destroyed.get() && !self.pending_step.get() && !self.stepping.get() {
            self.land(w);
        }
        self.old_move_cancelled(w);
    }

    /// A move asked over a live move of the same handle ends by cancelling that one, which updates and evaluates the
    /// component once more. The new move now has a place of its own: a TFTFixedTimeMovement, turned away from the world's
    /// origin by its first update, faces its target in the same call. So Viego's blade, told a new target, can let a unit go
    /// and have it again, nothing told in between. (An area stands where it stood: it is not asked.)
    fn old_move_cancelled(&self, w: &World) {
        if self.stays.get() || !self.flying.get() || self.a.destroyed.get() || self.landing.get() || self.pending_step.get() {
            return;
        }
        self.update_move(w);
        self.evaluate(w);
    }

    /// The set-target's own part: the new target actor and its mode's retarget (ProjectileN::retarget).
    fn rebase(&self, w: &World, aim: Aim) {
        let target = aim.actor();
        let stood = self.target_root();
        *self.tgt.borrow_mut() = target.cloned();
        let last = match aim {
            Aim::At(_) => None,
            Aim::Place => {
                *self.follows.borrow_mut() = self.player.borrow().as_ref().map(Rc::downgrade);
                None
            }
            Aim::Nobody => {
                *self.follows.borrow_mut() = None;
                *self.follows_flight.borrow_mut() = None;
                self.fire_point.set(stood);
                self.p1.get()
            }
        };
        // the re-requested move has no spring, whatever the old one had. Its place is the mode's from then on (Draven's rift
        // base jumps to its new holder after a death while the Blade, never retargeted, eases after it). The fraction below
        // is measured at the mode's own place, not the spring's.
        self.spring_at.set(None);
        self.spring_k.set(0.0);
        // the new actor is the move's target actor: a retargeted flight follows it, bFollowTargetActor or not
        self.follow_target.set(!matches!(aim, Aim::Nobody));
        let cls = self.mode.as_ref().map_or("", |m| m.cls.as_str());
        let speed = cls == "TFTFixedSpeedMovement" || cls == "TFTFixedSpeedWithHeightMovement";
        let timed = cls == "TFTFixedTimeMovement";
        let timed_height = cls == "TFTFixedTimeWithHeightMovement";
        if !(speed || timed || timed_height) {
            return;
        }
        self.retargeted.set(true);
        let (t0, t1, then) = (self.t0.get(), self.t1.get(), self.t_upd.get());
        let t = if (t1 - t0).abs() <= 1e-8 { if then < t1 { 0.0 } else { 1.0 } } else { ((then - t0) / (t1 - t0)).min(1.0).max(0.0) };
        // all in 3-D. The place its last update wrote, the arc's height off; the heights of the start and of the target
        // point above the board (drop: the start's less the target point's)
        let at = self.mode_at.get();
        let off_z = self.tgt_off_z.get();
        let at_z = self.drop_base.get() + off_z - self.drop.get() * t;
        // the new end: the new actor's root composed with the target offset
        let [x, y, z] = self.target_root();
        let end = last.unwrap_or_else(|| target.map_or_else(|| target_offset(w, None, (x, y), self.tgt_off_xy.get()), |t| self.target_point(w, t)));
        let end_z = target.and_then(actor).map_or(z, |e| act!(e).pos_z.get()) + off_z - self.target_sag(w, target);
        self.p1.set(Some(end));
        let left = 1.0 - t;
        let (start, start_z) = if left <= if timed_height { 9.999999747378752e-5 } else { 0.0 } {
            (at, at_z)
        } else {
            let k = 1.0 / left;
            if timed {
                ((end.0 - (end.0 - at.0) * k, end.1 - (end.1 - at.1) * k), end_z - (end_z - at_z) * k)
            } else {
                (((at.0 - end.0 * t) * k, (at.1 - end.1 * t) * k), (at_z - end_z * t) * k)
            }
        };
        self.p0.set(start);
        self.drop_base.set(start_z - off_z);
        self.drop.set(start_z - end_z);
        if left <= 0.0 {
            // its landing is cleared and the dropped arrival set, so a projectile retargeted on its arrival frame (e.g.
            // Viego's 4th sword when the 3rd sword kills the target on the same frame) continues flying to the new target.
            // The times are kept; a fixed-speed class's next pre-update makes EndTime = StartTime + the new way / MoveSpeed.
            self.landing.set(false);
            if speed {
                self.follow_end(w, end);
            }
            return;
        }
        if timed {
            return;
        }
        let span = if timed_height { t1 - t0 } else { pmax(travel_time(self.mode.as_ref(), flight_distance(cls, end.0 - start.0, end.1 - start.1, self.drop.get()), 0.0), 0.0) };
        let s = then - t * span;
        self.t0.set(s);
        self.t1.set(span + s);
    }

    /// A following move's update: a move with a target actor (a timeline part's with bFollowTargetActor; FireAtActor's)
    /// takes the actor's place (its root composed with the target offset) as its end point at every update; then the mode's
    /// end time and its place are worked out from the start point and StartTime as they are: the start moves only with a
    /// retarget. FixedSpeed / FixedSpeedWithHeight: EndTime = StartTime + |end - start| / MoveSpeed, the place the lerp from
    /// the start at (now - StartTime) / (EndTime - StartTime); FixedTime: the times kept, the place the same lerp; the
    /// splines rebuild their curve from the start to the new end (plan). The flight is never re-based from where it is.
    /// The target point on an actor: its place with the part's Target Position X, Y (tgt_off_xy, target_offset).
    fn target_point(&self, w: &World, t: &ObjRef) -> (f64, f64) {
        let base = actor(t).map(|e| act!(e).pos.get()).unwrap_or((0.0, 0.0));
        if let Some(r) = self.tilted_target(w, t) {
            return (base.0 + r[0], base.1 + r[1]);
        }
        target_offset(w, Some(&Value::Obj(t.clone())), base, self.tgt_off_xy.get())
    }


    /// The part's Target Position in the axes of a target whose root is tilted (the target's whole rotation, not its yaw
    /// alone); None: it stands level.
    fn tilted_target(&self, w: &World, t: &ObjRef) -> Option<[f64; 3]> {
        let (x, y, space) = self.tgt_off_xy.get();
        let q = actor(t).filter(|_| space == 0).and_then(|e| e.actor().and_then(|a| w.walk_tilt(a.key, a.tilt.get())))?;
        Some(crate::rotation::turned_place(q, [x, y, self.tgt_off_z.get()]))
    }

    /// How much lower than on a level target its target point stands.
    fn target_sag(&self, w: &World, t: Option<&ObjRef>) -> f64 {
        t.and_then(|t| self.tilted_target(w, t)).map_or(0.0, |r| self.tgt_off_z.get() - r[2])
    }

    fn follow_end(&self, w: &World, end: (f64, f64)) {
        self.p1.set(Some(end));
        let cls = self.mode.as_ref().map_or("", |m| m.cls.as_str());
        match cls {
            "TFTFixedSpeedSplineMovement" | "TFTAcceleratingSplineMovement" => self.plan(w, Some(self.t0.get())),
            // the accelerating mode's end time is worked out from the unchanged start too
            "TFTFixedSpeedMovement" | "TFTFixedSpeedWithHeightMovement" | "TFTAcceleratingMovement" | "TFTAcceleratingWithHeightMovement" => {
                let p0 = self.p0.get();
                let d = flight_distance(cls, end.0 - p0.0, end.1 - p0.1, self.drop.get());
                self.t1.set(self.t0.get() + pmax(travel_time(self.mode.as_ref(), d, 0.0), 0.0));
            }
            _ => {}
        }
    }

    fn plan(&self, w: &World, since: Option<f64>) {
        let (p0, p1) = (self.p0.get(), self.p1.get().unwrap_or((0.0, 0.0)));
        let cls = self.mode.as_ref().map_or("", |m| m.cls.as_str());
        let d = flight_distance(cls, p1.0 - p0.0, p1.1 - p0.1, self.drop.get());
        // a re-plan in a delayed flight's wait starts no sooner than its StartTime
        let s0 = since.unwrap_or(w.now.get());
        self.t0.set(match self.t_first.get() {
            Some(tf) if s0 < tf => tf,
            _ => s0,
        });
        if self.t_first.get().is_none() {
            self.t_first.set(Some(self.t0.get()));
            self.p_first.set(Some(p0));
            self.t_upd.set(self.t0.get());
            // the request's first update: the spring's place is the move's start, the last update's time is now, its
            // velocity is zero
            if self.spring_k.get() > 0.0 {
                self.spring_at.set(Some([self.a.pos.get().0, self.a.pos.get().1, self.a.pos_z.get()]));
                self.spring_v.set([0.0; 3]);
                self.spring_last.set(w.now.get());
            }
        }
        // what is left of a timed flight's window, from the time the flight is planned from (a re-plan for a moved target
        // starts at the frame before: from `now` the end would come a frame early). Diana's orbits follow her as she walks
        // and are planned again every frame.
        let left = self.window.get() - (self.t0.get() - self.t_first.get().unwrap());
        // the two spline modes: the curve of now decides (spline_end)
        if let Some(end) = self.spline_end() {
            self.t1.set(end);
            return;
        }
        self.t1.set(self.t0.get() + pmax(travel_time(self.mode.as_ref(), d, pmax(left, 0.0)), 0.0));
    }

    /// A speed-based spline mode's curve from the start point to the target point of now: the curve, the way in 3-D (the
    /// heights under a knock-up included), its axes' scales and its length, a float. The end time and the arrival take their
    /// length here, one number: with a bit between them a flight that is over would never report it. None for any other
    /// mode.
    fn curve_to_target(&self) -> Option<(Rc<MoveCurve>, [f64; 3], [f64; 3], f32)> {
        let md = self.mode.as_ref().filter(|m| m.cls == n!("TFTFixedSpeedSplineMovement") || m.cls == n!("TFTAcceleratingSplineMovement"))?;
        let curve = self.curve.borrow_mut().get_or_insert_with(|| Rc::new(MoveCurve::of(md))).clone();
        let (s, e) = (self.p0.get(), self.p1.get().unwrap_or(self.p0.get()));
        let way = [e.0 - s.0, e.1 - s.1, -self.drop.get()];
        let scale = spline_scale(&curve.mode, len3(way));
        let len = match self.curve_len.get().filter(|x| x.0 == way) {
            Some(x) => x.1,
            None => spline_len(&curve.keys, scale),
        };
        self.curve_len.set(Some((way, len)));
        Some((curve, way, scale, len))
    }

    /// The two spline modes' end time: StartTime + the present curve's length / max(MoveSpeed, 0.0001), for the accelerating
    /// one StartTime + the time it takes over it.
    fn spline_end(&self) -> Option<f64> {
        let (curve, _, _, len) = self.curve_to_target()?;
        let (mv, t0) = (&curve.mode, self.t0.get());
        if self.mode.as_ref().is_some_and(|m| m.cls == n!("TFTFixedSpeedSplineMovement")) {
            return Some(t0 + len as f64 / (vnum(mv, n!("MoveSpeed"), 0.0) as f32).max(0.0001) as f64);
        }
        let (v0, acc, top) = spline_speeds(mv);
        Some(accelerated_end(t0, len as f64, v0, acc, top))
    }

    /// The move's place after its spring, from the mode's place `target` at this update. With SpringStiffness k (a float) >
    /// 0 and dt = now - the last update's time > 0, a critically damped spring: d = 1 / (dt k + 1)^2, c = dt x (k x k, in
    /// float); velocity := (velocity - (place - target) c) d; step = velocity dt; the place := place + step, or the target
    /// itself when the step is at least as long as the distance left (3-D lengths). With k = 0 or dt = 0 it is the mode's
    /// place itself; the time is kept either way. A retarget re-requests the move with no spring (ProjectileN::retarget).
    /// Each axis follows the same formula alone: in 19.2's spring flights the height has no error of its own or one parallel
    /// to the way (Smeech's beat), so the length test falls in the same frame.
    fn spring_step(&self, w: &World, target: [f64; 3]) -> [f64; 3] {
        self.mode_at.set((target[0], target[1]));
        let Some(cur) = self.spring_at.get() else { return target };
        let k = self.spring_k.get();
        let now = w.now.get();
        let dt = now - self.spring_last.get();
        self.spring_last.set(now);
        if !(k > 0.0 && dt > 0.0) {
            return target;
        }
        let (new, v) = spring_update3(cur, self.spring_v.get(), target, k, dt);
        self.spring_v.set(v);
        self.spring_at.set(Some(new));
        new
    }

    /// Its actor tick, after the movement handler's walks (TickGroup 0). A flight that lands does so in its own evaluate;
    /// what is left here: a move that was over at a request (an arrival no evaluate told: state 4 polls its move), the
    /// Linger's end (state 7: now, a float, past the stop clock + Linger) and the return to the pool (state 9: now past the
    /// destroy clock + POOL_DELAY).
    fn actor_step(&self, w: &World) {
        if self.a.destroyed.get() {
            return;
        }
        if self.flying.get() {
            if self.landing.get() && !self.pending_step.get() {
                self.land(w);
            }
            return;
        }
        let now = w.now.get() as f32;
        if let Some(stop) = self.lingering.get() {
            if now > stop + self.linger.get() as f32 {
                self.lingering.set(None);
                self.end_of_life(w);
            }
        } else if self.gone_at.get().is_some_and(|t| now > t + POOL_DELAY) {
            // the return to the pool: the event stream's
            crate::events::emit(|| crate::events::Ev::new(w.now.get(), &self.src_key(), crate::events::RETURN, "projectile", 0.0, 0.0, ""));
            self.to_pool(w);
        }
    }

    /// Back in the pool: a pooled actor reads as gone everywhere, and its component's EndPlay takes it off the movement
    /// list.
    fn to_pool(&self, w: &World) {
        self.a.destroyed.set(true);
        self.ticking.set(false);
        w.tick_place_free(&crate::world::TickKey::Flight(self.a.key));  // (taken at its spawn)
        self.gone_at.set(None);
        self.lingering.set(None);
        w.shape_off(self.a.key);
        w.move_unregister(self.a.key);
        if self.pool_id.get() != 0 {
            w.part::<RefCell<ProjectilePool>>("projectile pool").borrow_mut().waiting.push((self.pool_id.get(), w.frame.get()));
        }
    }

    /// Is it on its timeline part's list (from its spawn to its OnDestroy, the Linger included)?
    pub fn on_part(&self) -> bool {
        !self.a.destroyed.get() && (self.flying.get() || self.lingering.get().is_some())
    }

    /// Its move's update in the movement handler's walk: the place and rotation it leaves (`next`) are written by its
    /// evaluate (World::tick), after every mover's update.
    fn tick(&self, w: &World, _dt: f64) {
        // not flying (lingering, or waiting for its pool), its move over already, or not stepped yet (state 3 requests the
        // move): no move to update
        if !self.flying.get() || self.landing.get() || self.t_first.get().is_none() {
            return;
        }
        if self.stays.get() {
            self.area_update(w);
            return;
        }
        // (A wait on its target, WaitForCombatProjectileTargetabilityChanged, ticks with its ability system, after the
        // projectiles' group: a target that died before that is heard in the same frame, one that dies later, by a timer or
        // a latent action, only after the flight's next move: World::tick, tick_tasks.)
        self.update_move(w);
        self.walk_end.set(self.landing.get());
    }

    /// One update of its move: the target point read again, the mode's end time and place, the arrival.
    fn update_move(&self, w: &World) {
        // a followed target's place, read at each update (its place of the last evaluate): the end point only
        // (ProjectileN::follow_end)
        let tgt = self.tgt.borrow().clone().filter(|_| self.follow_target.get());
        if let Some(e) = tgt.as_ref().and_then(actor) {
            let x = act!(e);
            let new_drop = self.drop_base.get() - x.pos_z.get() + self.target_sag(w, tgt.as_ref());
            let point = self.target_point(w, tgt.as_ref().unwrap());
            // the target point follows a target that is valid and not pooled with the follow flag, alive or not: a unit
            // killed mid-step goes on to where its step takes it and the flight follows it there (a dead unit is not pooled
            // while its fight runs).
            if !x.destroyed.get() && (Some(point) != self.p1.get() || (new_drop - self.drop.get()).abs() > 1e-6) {
                self.drop.set(new_drop);
                self.follow_end(w, point);
            }
        } else if let Some((l, z)) = self.follows_flight.borrow().as_ref().and_then(|p| p.upgrade()).filter(|p| !p.a.destroyed.get()).map(|p| (p.a.pos.get(), p.a.pos_z.get())) {
            // a followed projectile's place, read each update as a unit's (its actor place; it has no hex): where its last
            // evaluate left it. Draven's Blade (CD_Draven19_BladeRift, TFTOrbitalMovement around the rift it follows) orbits
            // the rift's place of the frame before.
            // FC_FOLLOW=NAME (stderr, a diagnostic): the followed flight's place read at this flight's update
            if std::env::var("FC_FOLLOW").ok().as_deref() == Some(self.a.obj().name.as_str()) {
                eprintln!("FOLLOW {:.6} centre ({:.3}, {:.3}) in_walk {}", w.now.get(), l.0, l.1, w.in_movement.get());
            }
            let new_drop = self.drop_base.get() - z;
            if Some(l) != self.p1.get() || (new_drop - self.drop.get()).abs() > 1e-6 {
                self.drop.set(new_drop);
                self.follow_end(w, l);
            }
        } else if let Some((l, z)) = self.follows.borrow().as_ref().and_then(|p| p.upgrade()).and_then(|p| p.location.get().map(|l| (l, p.place_height()))) {
            let new_drop = self.drop_base.get() - z;
            if Some(l) != self.p1.get() || (new_drop - self.drop.get()).abs() > 1e-6 {
                self.drop.set(new_drop);
                self.follow_end(w, l);
                self.fixed.set(Some(l));
            }
        }
        // the move's time at this update (what a retarget measures its fraction at): StartTime + the eased share of its time
        // x (EndTime - StartTime), taken after the mode's end-time step and before its update; the share is (now -
        // StartTime) / (EndTime - StartTime) clamped to 0..1, 1 or 0 when the two are within 1e-8. Every speed-based mode
        // has that end-time step, the two splines too (spline_end, run by follow_end), so the time is always taken against
        // the end of the way as it is now: a flight whose target walks away lands in the first update whose time has reached
        // the present curve's end.
        let t_end = self.t1.get();
        // the update's time is StartTime + the clamped share * (EndTime - StartTime) for every movement mode, not raw now.
        // When a delayed projectile (now < StartTime) is retargeted before it begins flying, that time is StartTime, so the
        // retarget preserves the remaining Delay instead of resetting StartTime to now (e.g. Xayah Wave 1 feathers, Delay
        // 0.88s, retargeted on target death).
        let t_upd = if (t_end - self.t0.get()).abs() <= 1e-8 {
            if w.now.get() < t_end { self.t0.get() } else { t_end }
        } else {
            self.t0.get() + pmax(pmin((w.now.get() - self.t0.get()) / (t_end - self.t0.get()), 1.0), 0.0) * (t_end - self.t0.get())
        };
        // (every mode reads this time and none the clock: mode_share; an eased move's is its eased share of the way)
        let t_upd = match self.easing.get() {
            0 => t_upd,
            e => self.t0.get() + eased_percent(w.now.get(), self.t0.get(), t_end, e) * (t_end - self.t0.get()),
        };
        let now = t_upd;
        self.t_upd.set(t_upd);
        let span = self.t1.get() - self.t0.get();
        let mut a = if span <= 0.0 { 1.0 } else { pmin(pmax((now - self.t0.get()) / span, 0.0), 1.0) };
        let (p0, p1) = (self.p0.get(), self.p1.get().unwrap_or((0.0, 0.0)));
        // FC_PTICK=PROJECTILE (stderr, a diagnostic): each update of that flight: the clock, the start and end times, the update's time, its share and the end point
        static PTICK: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        if PTICK.get_or_init(|| std::env::var("FC_PTICK").ok()).as_deref() == Some(self.a.obj().name.as_str()) {
            eprintln!("PTICK now {:.6} t0 {:.6} t1 {:.6} t_upd {:.6} a {:.6} p1 ({:.2}, {:.2}) drop {:.2}", w.now.get(), self.t0.get(), self.t1.get(), t_upd, a, p1.0, p1.1, self.drop.get());
        }
        let mut turn = None;
        // its place is the mode's in 3-D: the straight modes' height runs with their way, the circles stand at the target
        // point's, the splines have their curve's, the modes with a height their arc on top
        let (at, z) = if self.is_orbit() {
            let first = self.t_first.get().unwrap_or(self.t0.get());
            let whole = self.t1.get() - first;
            let f = if whole <= 1e-8 { if w.now.get() >= self.t1.get() { 1.0 } else { 0.0 } } else { ((w.now.get() - first) / whole).clamp(0.0, 1.0) };
            let (at, r) = self.orbit_at(f);
            turn = Some(r);
            (at, self.height_at(1.0))
        } else if let Some((at, z, r, over)) = self.spline_step(now, a) {
            a = if over { 1.0 } else { a.min(0.999) };
            if self.turns.get() {
                turn = Some(r);
            }
            (at, self.height_at(0.0) + z)
        } else if let Some(f) = self.accel_fraction(now) {
            // the one with a height goes up by the share of its time
            let lofted = self.mode.as_ref().is_some_and(|m| m.cls == n!("TFTAcceleratingWithHeightMovement"));
            ((p0.0 + (p1.0 - p0.0) * f, p0.1 + (p1.1 - p0.1) * f), if lofted { self.height_at(a) + self.arc_at(a) } else { self.height_at(f) })
        } else {
            ((p0.0 + (p1.0 - p0.0) * a, p0.1 + (p1.1 - p0.1) * a), self.height_at(a) + self.arc_at(a))
        };
        let at = self.spring_step(w, [at.0, at.1, z]);
        // its evaluate writes them (World::tick, OverlapShape::evaluated)
        let before = self.wrote.replace(Some((self.mode_at.get(), self.height_at(a))));
        self.next.set(Some((at, turn.unwrap_or_else(|| self.turn_now(self.mode_at.get(), a, before)))));
        // a retargeted move's first arrival is dropped: it stands at its end and arrives at its next update
        // a free circle never arrives; its part's stop takes it away in the Chrono pass, told to nobody (Draven's Blade goes
        // straight back to the pool)
        let circles_on = self.mode.as_ref().is_some_and(|m| m.cls == n!("TFTOrbitalMovement"));
        if a >= 0.99999999 && !circles_on && !self.retargeted.replace(false) {
            self.landing.set(true);
        }
    }

    /// A spline mode's step at its time `now`: the ground place, the height above its start, the rotation its tangent gives,
    /// and whether it is at its end. TFTFixedSpeedSplineMovement and TFTAcceleratingSplineMovement: the curve is rebuilt
    /// from the start point to the target point of now, its flagged axes stretched by their 3-D distance, its length L a
    /// float; the way flown (now - StartTime) x MoveSpeed, a double (the accelerating one: v0 t + a t^2 / 2 up to MaxSpeed,
    /// then on at it; a slowing one stops), is asked of the length table as a float, L at most; the place is the start plus
    /// the curve's place in the frame pointing to the target; over when the way flown is within 1e-8 of L.
    /// TFTFixedTimeSplineMovement: the same curve at the share `a` of its time, through the length table with
    /// bUseConsistentSpeed, else the share is the curve's own parameter. None for any other mode.
    fn spline_step(&self, now: f64, a: f64) -> Option<((f64, f64), f64, Turn, bool)> {
        let md = self.mode.as_ref().filter(|m| ["TFTFixedSpeedSplineMovement", "TFTAcceleratingSplineMovement", "TFTFixedTimeSplineMovement", "TFTRuntimeFloatTimeSplineMovement"].contains(&m.cls.as_str()))?;
        let (s, e) = (self.p0.get(), self.p1.get().unwrap_or(self.p0.get()));
        if md.cls == n!("TFTFixedTimeSplineMovement") || md.cls == n!("TFTRuntimeFloatTimeSplineMovement") {
            let curve = self.curve.borrow_mut().get_or_insert_with(|| Rc::new(MoveCurve::of(md))).clone();
            let (p, t) = curve.at(a, [e.0 - s.0, e.1 - s.1, -self.drop.get()]);
            return Some(((s.0 + p[0], s.1 + p[1]), p[2], Turn::along(t[0], t[1], t[2]), a >= 0.99999999));
        }
        let (curve, way, scale, len) = self.curve_to_target()?;
        let (mv, keys, len) = (&curve.mode, &curve.keys, len as f64);
        let el = now - self.t0.get();
        let flown = if md.cls == n!("TFTFixedSpeedSplineMovement") {
            el * vnum(mv, n!("MoveSpeed"), 0.0) as f32 as f64
        } else {
            let (v0, acc, top) = spline_speeds(mv);
            accelerated(el.max(0.0), v0, acc, top)
        };
        let asked = if len <= flown { len as f32 } else { flown as f32 };
        let (p, t) = on_curve(keys, scale, spline_param(keys, scale, asked), way);
        Some(((s.0 + p[0], s.1 + p[1]), p[2], Turn::along(t[0], t[1], t[2]), flown >= len - 1e-8))
    }

    /// An accelerating flight's share of its way at time `now` (InitialMoveSpeed, Acceleration, MaxSpeed, floats): the
    /// distance flown d = v0 t + a t^2 / 2 until the top speed (t_top = (max - v0) / a), then on at the top speed; held at
    /// the 3-D length, along the 3-D direction. From 1e-8 s before its end time on it stands on its target, a slowing one
    /// that never got there too. None for any other mode.
    fn accel_fraction(&self, now: f64) -> Option<f64> {
        let md = self.mode.as_ref().filter(|m| m.cls == n!("TFTAcceleratingMovement") || m.cls == n!("TFTAcceleratingWithHeightMovement"))?;
        let mv = Value::Obj(md.clone());
        // (CD_Garen19_Spell: 1700, Acceleration 100, MaxSpeed 2200)
        let (v0, acc, top) = line_speeds(&mv);
        let (p0, p1) = (self.p0.get(), self.p1.get().unwrap_or((0.0, 0.0)));
        let len = flight_distance(md.cls.as_str(), p1.0 - p0.0, p1.1 - p0.1, self.drop.get());
        if len <= 0.0 || self.t1.get() - 1e-8 <= now {
            return Some(1.0);
        }
        Some(gone_share(len, accelerated_straight((now - self.t0.get()).max(0.0), v0, acc, top)))
    }

    /// TFTActorSubsystem::DestroyActor on a flight, or its timeline part's clean-up: it stops where it is, with no
    /// OnArrived, its overlap effects come off, and it overlaps nobody more. GA_Gromp18_Spell's bubble pops on the first
    /// enemy it overlaps (OnOverlap: IsOverlappingTargetRules, then the primary damage on that enemy and DestroyActor(the
    /// projectile)).
    pub fn destroy(&self, w: &World) {
        if self.a.destroyed.get() {
            return;
        }
        // straight back to the pool, the flight's step never runs again: no OnStopped, no OnDestroy (Viego's ten swords),
        // and no OnEndOverlap: its primitives go off with their bindings gone
        crate::events::emit(|| crate::events::Ev::new(w.now.get(), &self.src_key(), crate::events::RETURN, "projectile", 0.0, 0.0, ""));
        // The return to the pool switches the active shape's collision off with its handlers still bound, so the component
        // ends its overlaps one by one in its list's order. The end's handler takes that unit out of the flight's set and
        // asks a refresh of every registration: what stands on the unit goes, and one still inside that had lost it by
        // itself gets it anew until its own end. Only then the registrations go. So a unit in Taric's Evenshroud whose
        // sunder was cleansed can get it and lose it as the area ends.
        let held: Vec<ObjRef> = std::mem::take(&mut *self.overlap_order.borrow_mut());
        let mut left: Vec<&ObjRef> = held.iter().collect();
        self.ends_by_record(w, &mut left);
        for u in left {
            w.unit_overlap_end(u, self.a.key);
            self.touched.borrow_mut().retain(|x| !Rc::ptr_eq(x, u));
            if self.hooked.get() {
                self.refresh(w);
            }
        }
        self.touched.borrow_mut().clear();
        if self.owner_in.replace(false) {
            if let Some(o) = self.owner() {
                w.unit_overlap_end(&o, self.a.key);
            }
        }
        if self.flying.replace(false) {
            self.log_end(w);
        }
        self.landing.set(false);
        self.pending_step.set(false);
        self.release(w);
        self.to_pool(w);
        self.end_task(w);
    }

    /// Its part's hold on a phase is off (gate_phase).
    pub fn open_gate(&self) {
        if let Some(g) = self.gate.borrow().as_ref() {
            g.set(true);
        }
    }

    /// A SpawnProjectile task ends with its projectile.
    fn end_task(&self, w: &World) {
        if let Some(t) = &self.task {
            if t.cls == n!("TFTAbilityTask_SpawnProjectile") {
                if let Some(tk) = t.ext_ref().and_then(|e| e.as_task()) {
                    task_end(w, &*tk);
                }
            }
        }
    }

    /// Its move is over (states 4 to 6): OnArrived, told with its overlaps still there; an OnArrived that fired it again
    /// (FireAtLocation: state 3) stops the tick here. Else it stops.
    pub fn land(&self, w: &World) {
        self.landing.set(false);
        self.arrived.set(true);
        self.tell_guarded(w, n!("OnArrived"));
        if self.a.destroyed.get() || self.pending_step.get() {
            return;
        }
        self.stop(w);
    }

    /// A broadcast of states 5, 6 and 8: the step holds its guard, and the state it writes next (6, 7 or 8, 9) takes the
    /// place of an 8 that external_end wrote meanwhile.
    fn tell_guarded(&self, w: &World, event: Name) {
        let was = self.stepping.replace(true);
        self.tell(w, event);
        self.stepping.set(was);
        self.end_asked.set(false);
    }

    /// Actor::K2_DestroyActor on a flight: not pooled, state 8, then the step at once: its move is cancelled, OnDestroy
    /// told, its overlap effects go, and POOL_DELAY later it is back in its pool, never garbage. A step that runs already
    /// lets no second one in: asked from OnArrived the flight still stops and tells OnStopped, then OnDestroy
    /// (tell_guarded); asked from OnFire it goes at that step's end. The coins of GA_DrMundo19_3StarSpell_C, destroyed as
    /// they arrive, tell all three.
    pub fn external_end(&self, w: &World) {
        if self.a.destroyed.get() {
            return;
        }
        if self.stepping.get() {
            self.end_asked.set(true);
            return;
        }
        if self.flying.replace(false) {
            self.log_end(w);
        }
        self.landing.set(false);
        self.pending_step.set(false);
        self.next.set(None);
        self.lingering.set(None);
        self.end_of_life(w);
    }

    /// State 6: it stays where it is, its move cancelled; its collision goes off, which ends every overlap it has, in its
    /// list's order, each told with its refresh; then OnStopped, and with Linger > 0 state 7 waits for it (actor_step),
    /// touching nothing; else state 8 follows in the same step.
    fn stop(&self, w: &World) {
        w.shape_off(self.a.key);
        self.next.set(None);
        let held: Vec<ObjRef> = self.overlap_order.borrow().clone();
        let mut left: Vec<&ObjRef> = held.iter().collect();
        self.ends_by_record(w, &mut left);
        for u in left {
            let own = !self.holds(u, false);
            if self.holds(u, own) {
                self.overlap_change(w, u, own, false);
                if self.a.destroyed.get() {
                    return;
                }
            }
        }
        self.shape_on.set(false);
        self.flying.set(false);
        self.log_end(w);
        self.tell_guarded(w, n!("OnStopped"));
        if self.a.destroyed.get() {
            return;
        }
        if self.linger.get() > 0.0 {
            self.lingering.set(Some(w.now.get() as f32));
        } else {
            self.end_of_life(w);
        }
    }

    /// States 8 and 9: OnDestroy, then its overlap effects' registrations go (what they put on anyone comes off); POOL_DELAY
    /// later its actor goes back to the pool (actor_step).
    fn end_of_life(&self, w: &World) {
        self.gone_at.set(Some(w.now.get() as f32));
        self.open_gate();
        self.tell_guarded(w, n!("OnDestroy"));
        if self.a.destroyed.get() {
            return;
        }
        self.release(w);
        self.end_task(w);
    }
}

/// Unreal's removal of one overlap from a component's list: the last entry moves into the place of the one taken out
/// (ProjectileN::overlap_order).
pub fn swap_out(list: &mut Vec<ObjRef>, unit: &ObjRef) {
    if let Some(i) = list.iter().position(|u| Rc::ptr_eq(u, unit)) {
        list.swap_remove(i);
    }
}

/// One update of the moving step's spring (ProjectileN::spring_step): from the spring's place `cur` and velocity `v` toward
/// the mode's place `target`, stiffness `k` (a float), `dt` > 0 since the last update. Returns the new place and velocity: d
/// = 1 / (dt k + 1)^2 (in double from the float k), c = dt x (k x k in float); v := (v - (cur - target) c) d; the place
/// moves by v dt, or onto the target when that step is at least as long as the distance left (the velocity kept).
pub fn spring_update(cur: (f64, f64), v: (f64, f64), target: (f64, f64), k: f32, dt: f64) -> ((f64, f64), (f64, f64)) {
    let (p, v) = spring_update3([cur.0, cur.1, 0.0], [v.0, v.1, 0.0], [target.0, target.1, 0.0], k, dt);
    ((p[0], p[1]), (v[0], v[1]))
}

/// The same with the height (a unit's move).
pub fn spring_update3(cur: [f64; 3], v: [f64; 3], target: [f64; 3], k: f32, dt: f64) -> ([f64; 3], [f64; 3]) {
    let h = dt * k as f64 + 1.0;
    let d = 1.0 / (h * h);
    let c = dt * (k * k) as f64;
    let e = [cur[0] - target[0], cur[1] - target[1], cur[2] - target[2]];
    let v = [(v[0] - e[0] * c) * d, (v[1] - e[1] * c) * d, (v[2] - e[2] * c) * d];
    let s = [v[0] * dt, v[1] * dt, v[2] * dt];
    let new = if len3(s) >= len3(e) { target } else { [cur[0] + s[0], cur[1] + s[1], cur[2] + s[2]] };
    (new, v)
}

/// A benched unit: an actor outside the fight that flights overlap (Board::bench, a given one; Board::live_bench, a match's,
/// which has its seat until it stands on a board).
pub fn is_benched(o: &ObjRef) -> bool {
    let p = o.props();
    p.get(&n!("@benched")).is_some_and(|v| v.truthy()) || p.contains_key(&n!("@bench_seat"))
}

pub fn projectile_of(v: &Value) -> Option<Rc<ProjectileN>> {
    v.as_obj().and_then(|o| o.ext::<ProjectileN>())
}


/// The forward an orbit's angle counts from: from the centre E to the start point S (`dz` higher), the world's X axis when
/// the two are one (squared distance under 9.9999997e-05) or with bUseWorldForward.
fn orbit_forward(mode: &Value, s: (f64, f64), e: (f64, f64), dz: f64) -> (f64, f64) {
    let d = (s.0 - e.0, s.1 - e.1);
    let l2 = d.0 * d.0 + d.1 * d.1 + dz * dz;
    if l2 < 9.9999997e-05 || mode.get(n!("bUseWorldForward")).truthy() {
        return (1.0, 0.0);
    }
    (d.0 / l2.sqrt(), d.1 / l2.sqrt())
}

/// The place on a circle round `centre` and the tangent there, for the angle of this update: `t` the share of its time,
/// `span` EndTime - StartTime. TFTFixedTimeOrbitalMovement: TotalRotations x 360 x t + StartingAngle degrees;
/// TFTOrbitalMovement: t x span x (float)(MoveSpeed x 360) + StartingAngle (MoveSpeed in turns a second: it stops turning at
/// EndTime); about the up axis, its sign by bRotateClockwise, from `f` (orbit_forward). Both write the tangent s Up x (P -
/// E) as the rotation, whatever flag.
fn circle_at(m: &Value, f: (f64, f64), centre: (f64, f64), t: f64, span: f64) -> ((f64, f64), (f64, f64)) {
    let s = if m.get(n!("bRotateClockwise")).truthy() { 1.0 } else { -1.0 };
    let free = m.as_obj().is_some_and(|x| x.cls == n!("TFTOrbitalMovement"));
    let turns = if free {
        t * span * f32r(vnum(m, n!("MoveSpeed"), 0.0) * 360.0)
    } else {
        vnum(m, n!("TotalRotations"), 0.0) * 360.0 * t
    };
    let th = (turns + f32r(vnum(m, n!("StartingAngle"), 0.0))) * (std::f64::consts::PI / 180.0);
    let (c, sn) = (th.cos(), th.sin());
    let r = vnum(m, n!("Radius"), 0.0);
    let at = (centre.0 + r * (c * f.0 - s * sn * f.1), centre.1 + r * (s * sn * f.0 + c * f.1));
    (at, (-s * (at.1 - centre.1), s * (at.0 - centre.0)))
}

/// A part's movement mode with its ParameterBindings applied (PREFIX + the mode's number fields: MoveSpeed, Radius,
/// StartingAngle, Height, bRotateClockwise as 0 / 1): a copy of the mode object when a binding changes one.
fn bound_mode(w: &World, player: &Rc<Player>, part: &ObjRef, mode: Option<ObjRef>, prefix: &str) -> Option<ObjRef> {
    let md = mode?;
    crate::vm::note_live("movement mode", md.cls.as_str());
    if !part.get_n(crate::n!("ParameterBindings")).truthy() {
        return Some(md);
    }
    let mut changed: Vec<(Name, Value)> = Vec::new();
    for f in ["MoveSpeed", "Radius", "StartingAngle", "Height", "bRotateClockwise"] {
        let path = format!("{prefix}{f}");
        let cur = md.get_n(Name::new(f));
        let base = match &cur {
            Value::Bool(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            Value::None => continue,
            v => v.f(),
        };
        let v = player.bound(part, &path, base);
        if v != base {
            changed.push((Name::new(f), if matches!(cur, Value::Bool(_)) { Value::Bool(v != 0.0) } else { Value::Float(v) }));
        }
    }
    if changed.is_empty() {
        return Some(md);
    }
    let copy = w.make_obj(md.cls, md.name, md.defaults(), md.outer());
    for (k, v) in md.props().iter() {
        copy.set(*k, v.clone());
    }
    for (k, v) in changed {
        copy.set(k, v);
    }
    Some(copy)
}

/// The throw of a timeline's projectile part; true when a flight was made (the part's loop count is written then:
/// Player::last_spawned).
pub fn module_projectile(w: &World, player: &Rc<Player>, m: &Rc<Module>, window: f64, age: f32) -> bool {
    let o = &m.obj;
    let data = o.get_n(crate::n!("ProjectileData"));
    let who = |r: i64| -> Option<Value> {
        match r {
            1 => Some(player.source.clone()),
            // a part takes reference 2 from the sequencer's references (`ref_target`), not from the instance (`target`):
            // SetTargetActor writes the instance only, and the reference follows at the next instance update
            // (Player::tell_target).
            2 => Some(player.ref_target.borrow().clone()),
            // (what the timeline's own spawn parts made)
            _ => Some(player.reference(r)),
        }
    };
    let src_ref = vnum(&o.get_n(crate::n!("Source")).get(crate::n!("Mesh")), crate::n!("TargetReference"), 1.0) as i64;
    let tgt_ref = vnum(&o.get_n(crate::n!("Target")).get(crate::n!("Mesh")), crate::n!("TargetReference"), 2.0) as i64;
    let mut src = who(src_ref).unwrap_or(player.source.clone());
    let mut tgt = who(tgt_ref).unwrap_or(player.ref_target.borrow().clone());
    // nothing is thrown when the Target reference gives no live, unpooled actor (the timeline's place is one: its
    // TFTChronoActor); its count stays, and the part's target-changed handler throws as soon as a SetTargetActor gives it
    // one, the part's age of that moment behind the fire clock.
    let at_place = match tgt_ref {
        1 => player.source_location.get().is_some(),
        2 => player.location.get().is_some(),
        _ => false,
    };
    let nobody = !at_place && !matches!(&tgt, Value::Obj(t) if !crate::natives_more::pooled(t));
    // only a part with bFollowTargetActor asks for a live target actor. Without it the place comes from the reference's
    // component, and a reference that names nobody falls back to reference 1's root, the source: Elise's web with no enemy
    // left is thrown at her own place
    if nobody && !o.get_n(crate::n!("bFollowTargetActor")).truthy() {
        tgt = Value::None;
    } else if nobody {
        if tgt_ref == 2 {
            let (pw, mw) = (Rc::downgrade(player), Rc::downgrade(m));
            player.retarget.borrow_mut().push((m.clone(), Rc::new(move |w: &World, t: &Value| {
                let (Some(pl), Some(m)) = (pw.upgrade(), mw.upgrade()) else { return };
                let thrown = pl.last_spawned.borrow().get(&(Rc::as_ptr(&m) as usize)).copied();
                if thrown == Some(pl.loops_here.get()) || !matches!(t, Value::Obj(t) if !crate::natives_more::pooled(t)) {
                    return;
                }
                let age = pl.part_age(&m);
                module_projectile(w, &pl, &m, window, age);
            })));
        }
        return false;
    }
    if !src.as_obj().map_or(false, is_actor) {
        src = if player.source.as_obj().map_or(false, is_actor) { player.source.clone() } else { Value::None };
    }
    let name = match data.get(crate::n!("Name")) {
        Value::Str(s) if !s.as_str().is_empty() => s,
        _ => n!("None"),
    };
    let mode = bound_mode(w, player, o, soft(w, &data.get(crate::n!("MovementMode"))).as_obj().cloned(), "ProjectileData.MovementMode.");
    let attached = mode.as_ref().map_or(false, |md| md.cls == n!("TFTAttachedMovement"));
    let key = Rc::as_ptr(m) as usize;
    let mut window = window;
    if attached {
        let old = player.kept.borrow().get(&key).cloned();
        if vnum(&Value::Obj(o.clone()), crate::n!("ReentryBehavior"), 0.0) as i64 == 1 {
            if let Some(old) = &old {
                if old.ext::<ProjectileN>().map_or(false, |p| p.flying.get()) {
                    return false;
                }
            }
        }
    }
    let pdata = data.get(crate::n!("ProjectileDataAsset")).as_obj().cloned();
    let (pobj, p) = ProjectileN::new(w, n!("TFTProjectile"), pdata, None, mode, window, name);
    *p.player.borrow_mut() = Some(player.clone());
    // the part's fire clock is (float)(clock - (double)age), the part's age clamped to its window, as the movement part's
    // StartTime
    p.fire_clock.set(Some((w.now.get() - age as f64) as f32));
    player.made.borrow_mut().entry(key).or_default().push(pobj.clone());
    // the part's active projectiles: what the instance's end destroys and what a persisting part holds its timeline with
    // (Player::holds_flights); the flights already over are dropped here
    {
        let mut all = player.flights.borrow_mut();
        all.retain(|(_, f)| f.ext::<ProjectileN>().is_some_and(|x| x.on_part()));
        all.push((o.get_n(crate::n!("bPersist")).truthy(), pobj.clone()));
    }
    // the part's LifeSpan, Delay and Linger go to the projectile together: Linger and Delay are the params' when not 0, else
    // the data asset's, each at most 30 (floats); LifeSpan is the params' unless it is the default 30, then the asset's, at
    // most 30. The flight's move lasts LifeSpan - Linger - Delay, from StartTime + Delay (state 3, first_step). LifeSpan is
    // the part's window (StopTime - PlayTime, floats) unless its movement mode is speed-based. So a fixed-time flight
    // arrives Linger before its part's stop, as Viego's sword spawns do (CD_Viego19_SwordSpawn_Mis, Linger 0.5).
    let pick = |k: Name, asset: f64| {
        let v = data.get(k).f();
        if v != 0.0 { v } else { asset }
    };
    let linger = (pick(crate::n!("Linger"), p.linger.get()) as f32).min(30.0);
    let delay = (pick(crate::n!("Delay"), p.delay.get()) as f32).min(30.0);
    p.linger.set(linger as f64);
    p.delay.set(delay as f64);
    // the move's spring is the params' SpringStiffness, the asset has none (ProjectileN::new)
    p.spring_k.set(data.get(crate::n!("SpringStiffness")).f() as f32);
    p.easing.set(data.get(crate::n!("Easing")).i() as u8);
    if !attached && p.by_window() {
        let rate = player.rate.get();
        let life = ((if rate > 0.0 { window * rate } else { window }) as f32).min(30.0);
        let flight = (life - linger) - delay;
        // Of 19.2's 439 projectile parts 22 fly by time and have a Linger or a Delay; each one's window is longer (Rell's
        // three speakers 0.5 s of 60, Kayle's 18 swords 0.05 of 5, Viego's sword 0.5 of 1.3), so the time left is always
        // above 0. (Those that fly by speed are not timed here: Camille's hook has a Linger of 5 s.)
        if flight > 0.0 {
            p.window.set(flight as f64);
        }
    }
    let shape = data.get(crate::n!("Shape"));
    if shape.truthy() {
        // (a timeline's parameter can set the ball's radius)
        p.take_shape(&shape, player.bound(o, "ProjectileData.Shape.SphereRadius", vnum(&shape, crate::n!("SphereRadius"), 50.0)));
    }
    if attached {
        p.stays.set(true);
        player.kept.borrow_mut().insert(key, pobj.clone());
        // the area's place against its holder: the part's reference for the holder (Target when it is an actor, else Source)
        // and its Position in the holder's space (PositionSpace 0), with the timeline's vector parameters bound to it.
        // GA_Nunu19_Passive sets "Position" (bound to Source.Position and Target.Position) to GetSnowballHitboxTransform:
        // 220-400 ahead of Nunu by the ball's size. The area stands on its target point: the holder's root composed with the
        // Target Position in the holder's axes; all 19.2 attached parts follow their Target actor with PositionSpace 0.
        let refname = if tgt.as_obj().is_some_and(|t| is_actor(t)) { "Target" } else { "Source" };
        let rdef = o.get_n(crate::n!(refname));
        let pos = rdef.get(crate::n!("Position"));
        let base = (vnum(&pos, crate::n!("X"), 0.0), vnum(&pos, crate::n!("Y"), 0.0), vnum(&pos, crate::n!("Z"), 0.0));
        let v = player.bound_vec(o, &format!("{refname}.Position"), base);
        let own_axes = vnum(&rdef, crate::n!("PositionSpace"), 0.0) as i64 == 0;
        p.attach_offset.set(if own_axes { v } else { (0.0, 0.0, v.2) });
        p.attach_own_axes.set(own_axes);
    }
    // the part's target-changed handler: when the timeline's reference that is the part's Target reference changes to a live
    // actor (not pooled), every missile the part has in flight is given it; no flag gates it. A fixed-speed flight keeps its
    // speed from where it is. Yunara's orb turns to her new target when the old one dies (GA_Yunara19_Passive
    // OnTargetInvalid: SetTargetActor(the new AA target)).
    // The new target actor is the move's before the mode's own retarget, which is empty for TFTAttachedMovement: so attached
    // areas (such as Draven's CD_Draven19_BladeRiftBase) follow the new target actor too.
    if tgt_ref == 2 {
        let pw = Rc::downgrade(&p);
        player.retarget.borrow_mut().push((m.clone(), Rc::new(move |w: &World, t: &Value| {
            let Some(p) = pw.upgrade() else { return };
            // an attached area follows a retarget whether or not its holder lives: it follows any valid, unpooled target,
            // and a dead unit is not pooled. Draven's rift moves to the nearest enemy GA_Draven19_Spell picks when its
            // holder dies (OnTargetInvalid): the base jumps to it, the Blade (SpringStiffness 10) eases after it.
            // The part tells the flights on its list only, in the order they came: one is taken off at its OnDestroy, long
            // before the pool takes its actor
            if p.gone_at.get().is_some() {
                return;
            }
            if let Some(o) = t.as_obj().filter(|o| is_actor(o) && actor(o).map_or(false, |e| !act!(e).destroyed.get())) {
                p.retarget(w, o);
            } else if p.player.borrow().as_ref().is_some_and(|x| x.relocating.get()) {
                p.retarget_to(w, Aim::Place);
            }
        })));
    }
    // the list is walked from its end: the wait bound last hears the spawn first
    let __held3: Vec<_> = player.listeners.borrow().clone();
    for f in __held3.into_iter().rev() {
        f(w, "projectile", name, &pobj);
    }
    p.tell(w, n!("OnSpawn"));
    let src_o = src.as_obj().cloned();
    let tgt_o = tgt.as_obj().filter(|t| is_actor(t)).cloned();
    // a grid slot as the target: a TFTGridSlot actor standing on its hex, so the flight goes to the slot's place
    // (GA_Lux19_Spell_C plays CD_Lux19_Spell_new with TargetActor = GetGridSlotForActor(its AA target): its projectile part,
    // MoveSpeed 0.1, never arrives)
    // a projectile as the part's target (an actor with no hex), followed (bFollowTargetActor): its place is the target
    // point, read again each update as for a unit
    // the move is given the Target reference's actor only when the part has bFollowTargetActor; without it the flight goes
    // to where the target stood (CD_Elise19_Cast, CD_Teemo19_SpellProjectile, CD_Teemo19_ShroomBounce)
    p.follow_target.set(o.get_n(crate::n!("bFollowTargetActor")).truthy());
    if tgt_ref == 2 && o.get_n(crate::n!("bFollowTargetActor")).truthy() {
        if let Some(fp) = tgt.as_obj().and_then(|t| t.ext::<ProjectileN>()) {
            *p.follows_flight.borrow_mut() = Some(Rc::downgrade(&fp));
        }
    }
    // the heights the part's Source / Target Position give its start and target points (the start: the source reference's
    // transform composed with Position; the target: its root composed with Target Position; a Socket resolves to the root):
    // a speed-based flight's length is 3-D (flight_distance). Xayah's CD_Xayah19_SpellMis starts 220 up, Neeko's projectiles
    // 100 up, at their targets' feet.
    let pos_z = |side: Name| vnum(&o.get_n(side).get(crate::n!("Position")), crate::n!("Z"), 0.0);
    let off_dz = if attached { 0.0 } else { pos_z(crate::n!("Source")) - pos_z(crate::n!("Target")) };
    // an area fixed to its holder (TFTAttachedMovement) is not a flight from one height to another: its Target Position
    // height lifts it and gives no drop, and it is never pitched along a velocity (Nunu's roaming
    // CD_RoamingMovement_LaunchAttackAreaTrigger, box 50 x 50 x 200, Target Position Z 100).
    p.tgt_off_z.set(if attached { 0.0 } else { pos_z(crate::n!("Target")) });
    {
        let t = o.get_n(crate::n!("Target"));
        let pos = t.get(crate::n!("Position"));
        // the flight's params take the Position alone beside a followed target, its PositionSpace is not asked, and the
        // moving step turns it with the target's root (module_movement has the same rule for a unit's move). A place that is
        // not followed is composed by the space. CD_Kayle19_RotatingSwordBase: 18 swords, 120 above her, space 1.
        let space = if p.follow_target.get() { 0 } else { vnum(&t, crate::n!("PositionSpace"), 0.0) as i64 };
        p.tgt_off_xy.set((vnum(&pos, crate::n!("X"), 0.0), vnum(&pos, crate::n!("Y"), 0.0), space));
    }
    let slot_pos = tgt.as_obj().and_then(crate::natives_board::slot_of).map(|s| s.pos);
    // the fire's overlap test waits for the start place set below (fire_test at the end)
    p.spawn_hold.set(true);
    match &tgt_o {
        // the flight's params name the target actor only with bFollowTargetActor; without it they hold its place alone, and
        // nobody is the flight's target (GetTarget: Elise's web) until the part's handler gives it one
        Some(t) if !p.follow_target.get() && !attached => {
            let at = p.target_point(w, t);
            p.fire_at(w, src_o.clone(), None, Some(at));
            p.fire_point.set([at.0, at.1, lift_of(&Value::Obj(t.clone()))]);
        }
    // the part's start asks the target for no hex: a unit dead earlier in the frame (not pooled: GA_Death_C never pools) is
    // a valid fire target.
    // (so too one that stands on no hex: a mount, a benched unit, a prop. A flight as the target is followed: follows_flight)
        Some(t) if !crate::natives_more::pooled(t) && t.ext::<ProjectileN>().is_none() => p.fire_at(w, src_o.clone(), Some(t.clone()), None),
        _ if slot_pos.is_some() && player.location.get().is_none() => p.fire_at(w, src_o.clone(), None, slot_pos),
        _ => {
            if player.location.get().is_some() || tgt_o.is_some() {
                let loc = player.location.get().or_else(|| tgt_o.as_ref().and_then(actor).map(|e| act!(e).pos.get()));
                p.fire_at(w, src_o.clone(), None, loc);
                // the timeline's place is its TFTChronoActor (reference 2): a flight following its target actor follows
                // that actor when SetTargetLocation moves it (Player::tell_location)
                if tgt_ref == 2 && tgt_o.is_none() && player.location.get().is_some() && o.get_n(crate::n!("bFollowTargetActor")).truthy() {
                    *p.follows.borrow_mut() = Some(Rc::downgrade(player));
                }
            } else {
                let at = src_o.as_ref().and_then(actor).map(|e| act!(e).pos.get()).unwrap_or((0.0, 0.0));
                p.fire_at(w, src_o.clone(), None, Some(at));
            }
        }
    }
    // The part's Source puts the start in the source's own space (PositionSpace 0; Unreal's local axes: X ahead, Y to its
    // right): Hecarim's riders start 500 behind him (CD_18_Hecarim_Projectile, X -500).
    // An area fixed to a unit follows it until the unit is gone (area_update).
    // A timeline started at a place (PlayChronoWithSourceLocationAndTargetActor, PlayChronoWithSourceAndTargetLocation: a
    // TFTChronoActor stands at SourceLocation as the source, while the Owner stays the ability's owner) throws from that
    // place: Diana's damage missiles leave from where each orb ended its orbit.
    // Its heights above the board: the start's (the source's root or the SourceLocation, with the Source Position Z) and the
    // target point's (the target actor's root or the timeline's place, with the Target Position Z)
    let tgt_z = tgt_o.as_ref().and_then(actor).map_or_else(|| player.place_height(), |e| act!(e).pos_z.get());
    if p.flying.get() && !attached {
        let src_z = src_o.as_ref().and_then(actor).map_or(0.0, |e| act!(e).pos_z.get());
        p.drop_base.set(src_z + off_dz);
        p.drop.set(src_z + off_dz - tgt_z + p.target_sag(w, tgt_o.as_ref()));
    }
    if let Some(start) = player.source_location.get() {
        if p.flying.get() && !attached {
            p.a.pos.set(start);
            p.p0.set(start);
            // its drop: SourceLocation's height less the target's (TargetLocation's or the target actor's), with the parts'
            // Position heights.
            let board_z = crate::natives_board::BOARD_Z;
            p.drop_base.set(player.source_z.get().unwrap_or(board_z) - board_z + off_dz);
            p.drop.set(p.drop_base.get() - tgt_z + p.target_sag(w, tgt_o.as_ref()));
            // a flight not stepped yet is planned by its first step (the move requested then, its StartTime that time +
            // Delay); a plan here would stamp its start at the fire, so a flight stepped in the next frame (fired outside
            // the tick groups) would move before its step and lose a frame of a timed window
            if p.t_first.get().is_some() {
                p.plan(w, None);
            }
        }
    }
    // the start point of EVERY flight, whatever moves it, takes the Position the timeline's parameters gave, composed with
    // the reference's transform, in its own axes, or added in the world's with PositionSpace 1. An area fixed to a unit too:
    // Nunu's ball is fired 235 ahead of him, where it hangs from its first step on.
    let sdef = o.get_n(crate::n!("Source"));
    let off = sdef.get(crate::n!("Position"));
    let (ox, oy, oz) = player.bound_vec(o, "Source.Position", (vnum(&off, crate::n!("X"), 0.0), vnum(&off, crate::n!("Y"), 0.0), vnum(&off, crate::n!("Z"), 0.0)));
    if attached && p.flying.get() {
        p.a.pos_z.set(src_o.as_ref().and_then(actor).map_or(0.0, |e| act!(e).pos_z.get()) + oz);
    }
    // ... in the axes of a tilted root too, one that leaps or was struck down in his leap: Sett's hit box starts 100 along
    // the body's own up, not 100 above it
    let space = vnum(&sdef, crate::n!("PositionSpace"), 0.0) as i64;
    let tilted = src_o.as_ref().filter(|_| !attached && p.flying.get() && player.source_location.get().is_none()).and_then(|s| tilted_offset(s, [ox, oy, oz], space));
    // ... and in those of a place whose rotation is pitched (GA_Zoe19_Spell_C sends her orb back with the rotation of the
    // way from its goal to the place it is sent to, up or down where the two are not level; CD_Zoe19_RedirectProjectile
    // starts it 100 along that up)
    let pitch = player.source_pitch.get();
    let leans = src_ref == 1 && player.source_location.get().is_some() && !attached && p.flying.get() && space == 0 && pitch != 0.0;
    let tilted = tilted.or_else(|| leans.then(|| crate::rotation::turned_place(crate::rotation::quaternion([pitch, player.source_yaw.get(), 0.0]), [ox, oy, oz])));
    if let Some(r) = tilted {
        let at = p.a.pos.get();
        p.a.pos.set((at.0 + r[0], at.1 + r[1]));
        p.p0.set(p.a.pos.get());
        p.drop_base.set(p.drop_base.get() + r[2] - oz);
        p.drop.set(p.drop.get() + r[2] - oz);
        // (as above: only a flight already stepped is planned again here)
        if p.t_first.get().is_some() {
            p.plan(w, None);
        }
    } else if (ox != 0.0 || oy != 0.0) && p.flying.get() {
        if let Some(e) = src_o.as_ref().and_then(actor) {
            // the reference's axes: a timeline's place is its own actor, turned as the play gave (Teemo's bouncing orb, 150 behind
            // the place with SourceRotation 0: the world's axes, whatever way he faces)
            let f = if vnum(&sdef, crate::n!("PositionSpace"), 0.0) as i64 != 0 {
                (1.0, 0.0, 0.0)
            } else if src_ref == 1 && player.source_location.get().is_some() {
                let yaw = player.source_yaw.get().to_radians();
                (yaw.cos(), yaw.sin(), 0.0)
            } else {
                act!(e).forward.get()
            };
            let at = if attached { act!(e).pos.get() } else { p.a.pos.get() };
            let start = (at.0 + ox * f.0 - oy * f.1, at.1 + ox * f.1 + oy * f.0);
            p.a.pos.set(start);
            p.p0.set(start);
            // (as above: only a flight already stepped is planned again here)
            if p.t_first.get().is_some() {
                p.plan(w, None);
            }
        }
    }
    if src_ref == 1 && player.source_location.get().is_some() {
        // thrown from a place: its source is the place's TFTChronoActor, turned as the play gave
        let yaw = player.source_yaw.get().to_radians();
        p.set_turn(Turn { pitch: pitch.to_radians(), ..Turn::along(yaw.cos(), yaw.sin(), 0.0) });
    }
    if p.flying.get() && !attached {
        // its root at its start, and TargetLocation: the target reference's point with its Position
        p.a.pos_z.set(p.height_at(0.0));
        let to = p.p1.get().unwrap_or(p.a.pos.get());
        p.fire_point.set([to.0, to.1, p.height_at(1.0)]);
    }
    // the fire's overlap test where the part put it, before its first step
    p.spawn_hold.set(false);
    if !p.shape_on.get() {
        p.fire_test(w);
    }
    player.last_spawned.borrow_mut().insert(key, player.loops_here.get());
    gate_phase(player, o, key, &p);
    true
}

/// A flight of a part with bGatePhaseOnMovementComplete holds the part's GatedPhase from its spawn, unless a flight of the
/// part holds it already, until the first of the part's flights is destroyed (its OnDestroy, state 8, after its stop and
/// Linger) or the part takes them out of the world. The player sees it from its next step on; a flight's end comes in the
/// movement walk, before the timelines, so the held phase ends in the frame the flight does. A flight a script destroys goes
/// straight to the pool: its OnDestroy finds it pooled, the gate stays and the phase is held until the timeline ends
/// otherwise.
fn gate_phase(player: &Rc<Player>, part: &ObjRef, key: usize, p: &Rc<ProjectileN>) {
    if !part.get_n(crate::n!("bGatePhaseOnMovementComplete")).truthy() || !p.on_part() {
        return;
    }
    let Value::Str(phase) = part.get_n(crate::n!("GatedPhase")) else { return };
    if phase.as_str().is_empty() || phase.as_str() == "None" {
        return;
    }
    let held = player.made.borrow().get(&key).and_then(|v| v.iter().filter_map(|x| x.ext::<ProjectileN>()).find_map(|x| x.gate.borrow().clone().filter(|g| !g.get())));
    let gate = held.unwrap_or_else(|| {
        let g = Rc::new(Cell::new(false));
        player.gates.borrow_mut().push((phase, g.clone()));
        g
    });
    *p.gate.borrow_mut() = Some(gate);
}

/// The share a mode works out for itself: the update writes the eased share back as a time, StartTime + share x (EndTime -
/// StartTime), and the mode divides anew ((that time - StartTime) / (EndTime - StartTime), at most 1). An eased move can
/// lose a last bit by it; one without an easing gets its share back whole at a fight's clock.
pub(crate) fn mode_share(share: f64, t0: f64, t1: f64) -> f64 {
    let span = t1 - t0;
    let t = t0 + share * span;
    let k = if span.abs() > 1e-8 {
        (t - t0) / span
    } else if t < t1 {
        0.0
    } else {
        1.0
    };
    k.min(1.0)
}

/// The eased share of a move's time on the segment `[t0, t1]`.
pub(crate) fn eased_percent(now: f64, t0: f64, t1: f64, easing: u8) -> f64 {
    let span = t1 - t0;
    let d = if span.abs() > 1e-8 {
        (now - t0) / span
    } else if now < t1 {
        0.0
    } else {
        1.0
    };
    let d = d.min(1.0).max(0.0);
    let f = d as f32;
    let hp = std::f32::consts::FRAC_PI_2;
    match easing {
        0 => d,
        1 => (((d * 5.0) as i64) as f64 / 5.0).min(1.0).max(0.0),
        2 => (1.0f32 - (f * hp).cos()) as f64,
        3 => (f * hp).sin() as f64,
        4 => {
            if f < 0.5 {
                ((1.0f32 - (2.0f32 * f * hp).cos()) * 0.5f32) as f64
            } else {
                (((2.0f32 * f - 1.0f32) * hp).sin() * 0.5f32 + 0.5f32) as f64
            }
        }
        5 => (f * f) as f64,
        6 => (1.0f32 - (1.0f32 - f) * (1.0f32 - f)) as f64,
        7 => {
            if f < 0.5 {
                let t = f + f;
                (t * t * 0.5f32) as f64
            } else {
                let u = 1.0f32 - (f + f - 1.0f32);
                ((1.0f32 - u * u) * 0.5f32 + 0.5f32) as f64
            }
        }
        8 => {
            if f == 0.0 {
                0.0
            } else {
                ((f - 1.0f32) * 10.0f32).exp2() as f64
            }
        }
        9 => {
            if f == 1.0 {
                1.0
            } else {
                (1.0f32 - (f * -10.0f32).exp2()) as f64
            }
        }
        10 => {
            let t = f + f;
            if f < 0.5 {
                if t == 0.0 {
                    0.0
                } else {
                    (((t - 1.0f32) * 10.0f32).exp2() * 0.5f32) as f64
                }
            } else {
                let s = t - 1.0f32;
                if s == 1.0 {
                    1.0
                } else {
                    ((1.0f32 - (s * -10.0f32).exp2()) * 0.5f32 + 0.5f32) as f64
                }
            }
        }
        11 => (-(1.0f32 - f * f).sqrt() + 1.0f32) as f64,
        12 => (1.0f32 - (f - 1.0f32) * (f - 1.0f32)).sqrt() as f64,
        13 => {
            let t = f + f;
            if f < 0.5 {
                ((-(1.0f32 - t * t).sqrt() + 1.0f32) * 0.5f32) as f64
            } else {
                let u = t - 2.0f32;
                ((1.0f32 - u * u).sqrt() * 0.5f32 + 0.5f32) as f64
            }
        }
        _ => d,
    }
}

/// How a unit's timeline move works out its place (its movement mode).
#[derive(Clone, Copy, PartialEq, Debug)]
enum GlideKind {
    /// a straight line over its time with no retarget of its own
    Line,
    /// TFTAcceleratingMovement: the straight way at a speed that grows (3-star Taliyah brings her wave so)
    Accel,
    /// TFTAcceleratingWithHeightMovement: the same on the ground, up by the share of its time and an arc
    AccelHeight,
    /// TFTFixedTimeMovement, TFTFixedTimeWithHeightMovement
    Timed,
    TimedHeight,
    /// TFTFixedSpeedMovement, TFTFixedSpeedWithHeightMovement
    Speed,
    SpeedHeight,
    /// TFTFixedTimeKnockupMovement: an arc over the start point
    Knockup,
    /// TFTTeleportMovement: the target point at once; one that does not persist never arrives
    Teleport,
    /// TFTFixedTimeSplineMovement, TFTRuntimeFloatTimeSplineMovement (MoveCurve)
    Curve,
    /// TFTFixedTimeOrbitalMovement: a circle round the target point (circle_at)
    Orbit,
    /// TFTOrbitalMovement: the same, never over: it lasts until its part's stop
    FreeOrbit,
    /// TFTAttachedMovement: on the target point while the target actor lives in the world, over when it is gone or pooled.
    /// Its update is one of the movement walk, reading the holder where its last evaluate left it: a rider stands one frame
    /// behind. (There is no unit mesh here: a socket's place is the holder's own.)
    Attached,
    /// TFTFaceCameraMovement: never over, it writes a rotation alone
    Camera,
    /// TFTFixedTimeOffsetRotationMovement: over with its time, it writes a rotation alone
    Offset,
}

/// A unit moved by a timeline's movement module: from where it is to the module's target over the module's time.
struct Glide {
    unit: ObjRef,
    /// bAffectsLocation: its layer holds a place (a part that only turns its unit has a rotation layer alone)
    places: bool,
    /// TFTFixedTimeOffsetRotationMovement: the unit's rotation at its start, and the one LocalRotationOffset away from that in
    /// its own axes
    turned: Option<(crate::capsule::Quat, crate::capsule::Quat)>,
    /// aimed at its timeline's place (a TFTChronoActor): no target actor nor slot
    at_place: bool,
    /// its end is a given one (RecordedEnds)
    recorded: Cell<bool>,
    /// the move request's Priority (the module's Priority)
    prio: u8,
    /// Easing method (eased_percent)
    easing: u8,
    kind: GlideKind,
    curve: Option<MoveCurve>,
    /// a circle's mode, and the forward its angle counts from, taken at its start (orbit_forward)
    circle: Option<Value>,
    circle_fwd: Cell<Option<(f64, f64)>>,
    /// the way its place goes at its last update, for the modes that turn along it (turn_kind 4: a curve's tangent)
    dir: Cell<(f64, f64)>,
    /// that way's height for its length on the ground (a curve's tangent)
    dir_z: Cell<f64>,
    /// Peak height for TFTFixedTimeKnockupMovement / the with-height modes (0.0 for flat moves)
    height: f64,
    /// bPersistLocation: the layer keeps the place it reached while its timeline plays
    persist: bool,
    /// a walk (start_walk): no timeline holds it, its handle does
    walk: bool,
    /// the part's BlendIn (seconds): the location layer's weight ramps up over it (Glide::blend_weight)
    blend_in: f64,
    player: std::rc::Weak<Player>,
    /// the start point (only the mode's retarget re-bases it)
    a: Cell<(f64, f64)>,
    b: Cell<(f64, f64)>,
    /// bFollowTargetActor: the target (a unit or a grid slot) whose place is read again every update
    follow: RefCell<Option<Value>>,
    t0: Cell<f64>,
    t1: Cell<f64>,
    /// the fixed-speed modes' MoveSpeed, else 0: their update works out EndTime anew every time
    speed: f64,
    /// an accelerating move's InitialMoveSpeed, Acceleration and MaxSpeed
    accel: (f32, f32, f32),
    ticking: Cell<bool>,
    /// cancelled by its part's stop or its timeline's (the part's move cancel: Player::moves)
    cancelled: Cell<bool>,
    done: Option<Rc<dyn Fn(&World)>>,
    /// the rotation layer of a part with bAffectsRotation (0: none) and its BlendOut (the cancel is at once without)
    rot: Cell<u64>,
    blend_out: f64,
    /// arrived without persisting, its layer in its blend-out
    fading: Cell<bool>,
    /// its part's SpringStiffness, the spring's place and velocity, and the clock of its last update
    spring_k: f32,
    spring: Cell<([f64; 3], [f64; 3])>,
    upd: Cell<Option<f64>>,
    /// how its mode's update writes the rotation (bRotationFollowsVelocity): 0 not at all (the start rotation stays), 1
    /// TFTFixedTimeMovement (target - the place its last update wrote, before the place's update), 2 the others
    /// (TFTFixedSpeedMovement: target - the new place, skipped within 1e-4), 3 the with-height modes (the whole way), 4
    /// along `dir`, 5 as its holder, 6 an accelerating one with a height, 7 toward the camera, 8 by an offset (`turned`), 9
    /// along the whole way (TFTAcceleratingMovement)
    turn_kind: u8,
    /// the place the move's last update wrote (none before its first: the zero vector)
    last: Cell<Option<(f64, f64)>>,
    /// the part's Target Position (x, y) and PositionSpace, applied to the followed target's place (target_offset)
    offset: (f64, f64, i64),
    /// the place's height: at the start (the unit's lift then) and at the target point (the target actor's lift, or the
    /// board, plus the part's Target Position Z), and that Position Z for a followed target. The fixed-time update is a 3-D
    /// lerp, the height modes add their arc to the linear Z, the knockup adds its arc to the start, the teleport puts the
    /// unit on the 3-D target point. True Damage Akali's CD_Akali_TrueDamage19_SpellShroudDetonate teleports her 250 up
    /// (Target Position Z 250) and its Return part brings her down.
    za: Cell<f64>,
    zb: Cell<f64>,
    zoff: f64,
    /// re-aimed (its mode's retarget): its first arrival is dropped: it stands at its end and arrives at its next update (as
    /// ProjectileN::retargeted), like Braum's leap (CD_Braum19_SpellLeap) aimed at another unit on its way.
    retargeted: Cell<bool>,
    /// the place its last update wrote, blended by the evaluate with the layers below it
    out_xy: Cell<(f64, f64)>,
    out_z: Cell<f64>,
}

/// A Position in the axes of an actor whose root is tilted: a transform's Position goes through the reference's whole
/// rotation. None: the root is level, or the Position is the world's (PositionSpace 1).
fn tilted_offset(o: &ObjRef, off: [f64; 3], space: i64) -> Option<[f64; 3]> {
    let q = actor(o).filter(|_| space == 0)?.actor()?.tilt.get()?;
    Some(crate::rotation::turned_place(q, off))
}

/// The part's Target transform resolved: its Position composed with the reference's transform. PositionSpace 1: the
/// reference's location plus Position in world axes; 0 (the default): the Position in the reference's own axes (Unreal's: X
/// ahead, Y right), so turned by its yaw, as its last evaluate left it (World::walk_forward). GA_Yasuo19_Spell's ult places
/// him by CD_Yasuo19_UltKnockup's "UltPlacement.East" part (Position (0, 150, 0), space 0, bFollowTargetActor) beside his
/// target, and the ult's GetSlideBackPosition then picks the unoccupied hex nearest to him. The reference's scale would
/// stretch the Position in space 0, but a unit's root always has scale 1 (chrono.rs). A grid slot or place target is
/// unrotated; a socket's place is the root's.
fn target_offset(w: &World, target: Option<&Value>, p: (f64, f64), off: (f64, f64, i64)) -> (f64, f64) {
    let (x, y, space) = off;
    if x == 0.0 && y == 0.0 {
        return p;
    }
    let who = target.and_then(|v| v.as_obj()).and_then(actor);
    let fwd = who.as_ref().map(|e| w.walk_forward(act!(e).key, act!(e).forward.get()));
    // (a tilted root turns it whole; its height with it: target_point3)
    if let Some(q) = who.as_ref().filter(|_| space == 0).and_then(|e| w.walk_tilt(act!(e).key, act!(e).tilt.get())) {
        let r = crate::rotation::turned_place(q, [x, y, 0.0]);
        return (p.0 + r[0], p.1 + r[1]);
    }
    match (space, fwd) {
        // (a level root's whole rotation, as it was last written: FTransform's product to the last bit)
        (0, Some(f)) if who.as_ref().is_some_and(|e| act!(e).tilt.get().is_none()) => {
            let a = act!(who.as_ref().unwrap());
            let q = if f == a.forward.get() { a.turned() } else { crate::rotation::quaternion([0.0, crate::bionic::atan2(f.1, f.0).to_degrees(), 0.0]) };
            let r = crate::rotation::turned_place(q, [x, y, 0.0]);
            (p.0 + r[0], p.1 + r[1])
        }
        (0, Some((c, s, _))) => {
            let n = (c * c + s * s).sqrt();
            let (c, s) = if n > 0.0 { (c / n, s / n) } else { (1.0, 0.0) };
            (p.0 + x * c - y * s, p.1 + x * s + y * c)
        }
        _ => (p.0 + x, p.1 + y),
    }
}

/// The target point of a unit's move with its height: `from` the target's place and height, the Position (X, Y, its space;
/// Z) through a tilted target's whole rotation.
fn target_point3(w: &World, target: &Value, from: ((f64, f64), f64), off: (f64, f64, i64), up: f64) -> ((f64, f64), f64) {
    let tilt = target.as_obj().and_then(actor).filter(|_| off.2 == 0).and_then(|e| w.walk_tilt(act!(e).key, act!(e).tilt.get()));
    match tilt {
        Some(q) => {
            let r = crate::rotation::turned_place(q, [off.0, off.1, up]);
            ((from.0.0 + r[0], from.0.1 + r[1]), from.1 + r[2])
        }
        None => (target_offset(w, Some(target), from.0, off), from.1 + up),
    }
}

/// Where a part's Transform stands in the world: its reference's root, or the timeline's place, composed with the Position,
/// then moved by its TransformMovement: TFTChronoProjectTransformFromSource, the end points of the idol's beam.
pub(crate) fn transform_place(w: &World, player: &Player, t: &Value) -> Option<[f64; 3]> {
    let r = vnum(&t.get(crate::n!("Mesh")), crate::n!("TargetReference"), 1.0) as i64;
    let who = player.reference(r);
    let (p, z) = match (place_of(&who), r) {
        (Some(p), _) => (p, crate::natives_board::BOARD_Z + lift_of(&who)),
        (None, 1) => (player.source_location.get()?, player.source_z.get()?),
        (None, 2) => (player.location.get()?, player.location_z.get().unwrap_or(crate::natives_board::BOARD_Z)),
        _ => return None,
    };
    let pos = t.get(crate::n!("Position"));
    let at = target_offset(w, Some(&who).filter(|x| x.as_obj().is_some()), p, (vnum(&pos, crate::n!("X"), 0.0), vnum(&pos, crate::n!("Y"), 0.0), vnum(t, crate::n!("PositionSpace"), 0.0) as i64));
    let at = [at.0, at.1, z + vnum(&pos, crate::n!("Z"), 0.0)];
    match t.get(crate::n!("TransformMovement")).as_obj() {
        Some(m) if m.cls == n!("TFTChronoProjectTransformFromSource") => {
            let from = transform_place(w, player, &m.get_n(crate::n!("SourceTransform")))?;
            let far = vnum(&Value::Obj(m.clone()), crate::n!("DistanceToProject"), 0.0) as f32;
            Some(project_from_source(from, at, far, m.get_n(crate::n!("bBehindTarget")).truthy()))
        }
        _ => Some(at),
    }
}

/// The point `far` from `from` on the way to `to`; behind the target it goes that much further, the whole way added. A way
/// of no length (squared below 1e-8) has no direction.
pub fn project_from_source(from: [f64; 3], to: [f64; 3], far: f32, behind: bool) -> [f64; 3] {
    let d = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let sq = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    let k = if sq == 1.0 { 1.0 } else if sq < 9.99999993922529e-9 { 0.0 } else { 1.0 / sq.sqrt() };
    std::array::from_fn(|i| from[i] + d[i] * k * far as f64 + if behind { d[i] } else { 0.0 })
}

/// How long a destroyed projectile waits for its return to the pool, from its destroy clock on (floats).
const POOL_DELAY: f32 = 0.25;

/// The world's pool of projectile actors (every flight is a TFTProjectile: one list for all boards). The tick of the frame
/// after the return makes an actor ready, behind that frame's spawns: one returned in frame r is given out from r + 2 on,
/// the last returned first; none ready: a new one.
#[derive(Default)]
struct ProjectilePool {
    ready: Vec<u64>,
    /// returned: (actor, frame)
    waiting: Vec<(u64, i64)>,
    made: u64,
}

impl ProjectilePool {
    fn take(&mut self, frame: i64) -> u64 {
        let due = self.waiting.iter().position(|x| x.1 + 1 >= frame).unwrap_or(self.waiting.len());
        self.ready.extend(self.waiting.drain(..due).map(|x| x.0));
        self.ready.pop().unwrap_or_else(|| {
            self.made += 1;
            self.made
        })
    }
}

/// Each projectile actor's latest life (the actor pool's reuse: GetAllOverLappingActorsTargetData), by its given id, or by
/// its number in the world's own pool
#[derive(Default)]
pub struct PoolLives(pub RefCell<std::collections::HashMap<u64, std::rc::Weak<ProjectileN>>>);

/// A given fight's areas standing since earlier rounds (stand_areas), each with its given id
#[derive(Default)]
pub struct StandingAreas(pub RefCell<Vec<(u64, Rc<ProjectileN>)>>);

/// What Ionic Spark's zaps of earlier rounds left on the fight's units: each effect's own chrono component plays its endless
/// timeline on the unit once more, its area is fired and takes its first step here, in the set-up, and the units' lists
/// stand in the given order. (In a match nothing is needed: the areas of its own zaps stand.)
pub fn stand_areas(w: &World, units: &std::collections::HashMap<String, ObjRef>, areas: &serde_json::Value) {
    let part = w.part::<StandingAreas>("standing areas");
    for e in areas["list"].as_array().into_iter().flatten() {
        let (Some(id), Some(u), Some(cls)) = (e[0].as_str().and_then(|a| u64::from_str_radix(a, 16).ok()), e[1].as_str().and_then(|k| units.get(k)), e[2].as_str()) else { continue };
        let cls = Name::new(cls);
        if !w.image.classes.contains_key(&cls) {
            continue;
        }
        let comps = w.image.class_defaults(cls).get(&n!("GEComponents")).cloned().unwrap_or(Value::None);
        let Some(cd) = comps.items().iter().filter_map(|c| c.as_obj()).filter(|c| c.cls == n!("TFTChronoEffectComponent")).find_map(|c| c.get_n(n!("ChronoDef")).as_obj().cloned()) else { continue };
        let lives = w.part::<PoolLives>("pool lives");
        let flown = || lives.0.borrow().values().filter_map(|p| p.upgrade()).filter(|p| p.rec_id.get() == 0 && !p.a.destroyed.get()).collect::<Vec<_>>();
        let before = flown();
        let on = Value::Obj(u.clone());
        subsystem_play(w, &cd, on.clone(), on.clone(), on, 1.0, 0.0, None).1.run_since(w, 1.0);
        for p in flown().into_iter().filter(|p| !before.iter().any(|x| Rc::ptr_eq(x, p))) {
            p.first_step(w);
            p.rec_id.set(id);
            p.rec_pos.set(0);
            lives.0.borrow_mut().insert(id, Rc::downgrade(&p));
            part.0.borrow_mut().push((id, p));
        }
    }
    let ours = part.0.borrow();
    for (u, l) in areas["on"].as_object().into_iter().flatten() {
        let Some(u) = units.get(u) else { continue };
        let l: Vec<Name> = l
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| u64::from_str_radix(a.as_str()?, 16).ok())
            .filter_map(|a| ours.iter().find(|x| x.0 == a).map(|x| x.1.a.key))
            .collect();
        w.unit_overlaps_in_order(u, &l);
    }
}

/// Who stood in the flight with this id at the start of the given rows, by each actor's first row before the id flies anew:
/// true for an end, false for a begin. None: it has no row.
fn stood_inside(order: &crate::world::TickOrder, id: u64) -> Option<Vec<(Name, bool)>> {
    let anew = order.spawns.borrow().iter().filter(|(_, l)| l.iter().any(|x| x.1 == id)).map(|(f, _)| *f).min().unwrap_or(i64::MAX);
    let mut out: Vec<(Name, bool)> = Vec::new();
    for (_, who, begin) in order.ovl.borrow().get(&id)?.iter().take_while(|r| r.0 < anew) {
        if !out.iter().any(|x| x.0 == *who) {
            out.push((*who, !begin));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The flights a given fight's set-up fired take their given ids once the rows are in place: `start`, the spawn rows (owner,
/// id) of the frame the combat was started in, in the order they were fired; and `older`, the ids the fight's touches name
/// before any spawn of the fight, in the air since before it: the one of an owner is his one flight left. An owner of
/// several: who stood inside tells them apart, one whose first row at an id is an end did, one whose first is a begin did
/// not (Gwen's mist and a second area round her).
pub fn start_flights_named(w: &World, start: &[(Name, u64)], older: &[(Name, u64)]) {
    let order = w.part::<crate::world::TickOrder>("tick order");
    let lives = w.part::<PoolLives>("pool lives");
    let areas = w.part::<StandingAreas>("standing areas");
    for (id, p) in areas.0.borrow().iter() {
        if let Some(name) = order.proj_names.borrow().get(id).copied() {
            w.move_renamed(p.a.key, name);
        }
    }
    let older: Vec<(Name, u64)> = older.iter().filter(|x| !areas.0.borrow().iter().any(|a| a.0 == x.1)).copied().collect();
    let mut live: Vec<(u64, Rc<ProjectileN>)> = lives.0.borrow().iter().filter_map(|(k, p)| Some((*k, p.upgrade()?))).filter(|(_, p)| p.rec_id.get() == 0 && !p.a.destroyed.get()).collect();
    live.sort_by_key(|x| x.0);
    let mut found: Vec<(Rc<ProjectileN>, u64)> = Vec::new();
    live.retain(|(_, p)| {
        let key = Name::new(&p.src_key());
        let id = order.spawns.borrow().get(&0).and_then(|l| l.iter().find(|x| !x.2.get() && x.0 == key && start.contains(&(x.0, x.1))).map(|x| {
            x.2.set(true);
            x.1
        }));
        found.extend(id.map(|id| (p.clone(), id)));
        id.is_none()
    });
    let left: Vec<(Name, Rc<ProjectileN>)> = live.into_iter().map(|(_, p)| (Name::new(&p.src_key()), p)).collect();
    let mut several: Vec<(usize, Vec<u64>)> = Vec::new();
    for (i, (key, p)) in left.iter().enumerate() {
        let theirs: Vec<u64> = older.iter().filter(|x| x.0 == *key).map(|x| x.1).collect();
        if let ([id], 1) = (theirs.as_slice(), left.iter().filter(|x| x.0 == *key).count()) {
            found.push((p.clone(), *id));
        } else if !theirs.is_empty() {
            let fits = |id: &u64| stood_inside(&order, *id).is_some_and(|rows| rows.iter().all(|(who, inside)| *who == *key || !p.known_here(w, *who) || p.has_inside(*who) == *inside));
            several.push((i, theirs.into_iter().filter(fits).collect()));
        }
    }
    // (an id only one of them fits, then what that leaves the others)
    while let Some((k, id)) = several.iter().enumerate().find_map(|(k, (_, ids))| match ids.as_slice() {
        [id] if several.iter().filter(|x| x.1.as_slice() == [*id]).count() == 1 => Some((k, *id)),
        _ => None,
    }) {
        found.push((left[several.remove(k).0].1.clone(), id));
        several.iter_mut().for_each(|x| x.1.retain(|y| *y != id));
    }
    for (p, id) in found {
        p.rec_id.set(id);
        p.rec_pos.set(0);
        lives.0.borrow_mut().insert(id, Rc::downgrade(&p));
        let name = order.proj_names.borrow().get(&id).copied();
        if let Some(name) = name {
            w.move_renamed(p.a.key, name);
        }
    }
}

impl Ticker for Glide {
    fn ticking(&self) -> bool {
        self.ticking.get() || self.fading.get()
    }
    fn tick(&self, w: &World, _dt: f64) {
        let Some(e) = actor(&self.unit) else { return };
        let u = act!(e);
        if self.walk && (u.left.get() || u.destroyed.get()) {
            end_walk(w, &self.unit);
            return;
        }
        if self.fading.get() {
            self.fading.set(self.weight(w.now.get()) > 0.0);
            eval_location_layers(w, &self.unit);
            return;
        }
        if !self.update(w) {
            eval_location_layers(w, &self.unit);
            return;
        }
        self.arrive(w);
        // the completed event reaches the part's handler in the unit's evaluate (World::move_event)
        if let Some(f) = self.done.clone() {
            w.move_event(u.key, Box::new(move |w: &World| f(w)));
        }
    }
    fn mover(&self) -> Option<Name> {
        actor(&self.unit).map(|e| act!(e).key)
    }
    /// A diagnostic: a timeline move's state (its unit, priority, times, way, height)
    fn debug(&self) -> String {
        let key = actor(&self.unit).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default();
        let (a, b) = (self.a.get(), self.b.get());
        format!(
            "Glide {} p{} {:?} t0 {:.9} t1 {:.9} speed {:.1} height {:.1} easing {} from ({:.2}, {:.2}) to ({:.2}, {:.2}) ticking {} z {:.2}->{:.2} now {:.2}",
            key,
            self.prio,
            self.kind,
            self.t0.get(),
            self.t1.get(),
            self.speed,
            self.height,
            self.easing,
            a.0,
            a.1,
            b.0,
            b.1,
            self.ticking.get(),
            self.za.get(),
            self.zb.get(),
            actor(&self.unit).map_or(0.0, |e| act!(e).pos_z.get())
        )
    }
}

/// The live timeline moves (location layers) of every unit: see location_held. And the place and height of the layer below
/// them of each unit that has one: its Priority-4 move's (a step's or teleport's; every actor starts with one at its spawn
/// place), where it stood when the first of them was asked.
#[derive(Default)]
pub struct LocLayers(RefCell<Vec<Rc<Glide>>>, RefCell<crate::fx::HashMap<Name, ((f64, f64), f64)>>);

/// A move re-aimed is asked anew, so it is the newest of its priority: its layers go over those asked since it was (the
/// stores are sorted by priority, then by the request's number). Camille's first dash, aimed at another unit after her
/// landing's own move was asked, takes her to that unit, not on to her old hex.
fn newest(w: &World, u: &crate::asc::ActorN, g: &Rc<Glide>) {
    let ls = w.part::<LocLayers>("location layers");
    let mut l = ls.0.borrow_mut();
    if let Some(i) = l.iter().position(|x| Rc::ptr_eq(x, g)) {
        let x = l.remove(i);
        l.push(x);
    }
    let mut turns = u.rot_layers.borrow_mut();
    if let Some(x) = turns.iter_mut().find(|x| x.id == g.rot.get()) {
        u.rot_seq.set(u.rot_seq.get() + 1);
        x.seq = u.rot_seq.get();
        turns.sort_by_key(|x| (x.prio, x.seq));
    }
}

/// The unit's Priority-4 move stands at `place` now (a step or a roam on its way, a teleport) while higher layers hold it:
/// the place they are folded over.
pub fn grid_moved(w: &World, unit: &ObjRef, place: (f64, f64)) {
    grid_moved_to(w, unit, place, 0.0);
}

/// The same with the place's height above the board: a hex's is 0, a script's SetLocation gives its own.
pub fn grid_moved_to(w: &World, unit: &ObjRef, place: (f64, f64), z: f64) {
    let over = has_live_glide(w, unit);
    if let Some(e) = actor(unit).filter(|_| !over) {
        crate::world::root_place(act!(e), place, z);
    }
    grid_placed_at(w, unit, place, z);
    if over {
        eval_location_layers(w, unit);
    }
    // the request's own evaluate moves the unit and tests its overlaps in the call
    w.unit_placed(unit);
    tell_move_events(w, unit);
}

/// The same for a unit that the match puts on another board or home again: a layer still on it does not take it back now.
pub fn grid_placed(w: &World, unit: &ObjRef, place: (f64, f64)) {
    grid_placed_at(w, unit, place, 0.0);
}

fn grid_placed_at(w: &World, unit: &ObjRef, place: (f64, f64), z: f64) {
    end_walk(w, unit);
    w.held_replaced(unit);
    if let Some(b) = w.part::<LocLayers>("location layers").1.borrow_mut().get_mut(&unit.name) {
        *b = (place, z);
        return;
    }
    // no layer above it: the unit stands there
    if let Some(e) = actor(unit) {
        crate::world::root_place(act!(e), place, z);
    }
}

/// How high above the board a thing stands that a move is aimed at: a unit's root, a grid slot's place (a bench's is higher).
fn lift_of(v: &Value) -> f64 {
    let Some(o) = v.as_obj() else { return 0.0 };
    match crate::natives_board::slot_of(o) {
        Some(s) => s.z - crate::natives_board::BOARD_Z,
        None => actor(o).map_or(0.0, |e| act!(e).pos_z.get()),
    }
}

/// The walk each unit is on (MoveSpeed), by its key: it holds the component's main handle, as a step does.
#[derive(Default)]
struct Walks(RefCell<crate::fx::HashMap<Name, Rc<Glide>>>);

/// TFTMovementLibrary::MoveSpeed: a fixed-speed move of the unit to a place, asked without a timeline: Priority 4 on the
/// main handle, so it replaces the step, roam, teleport or walk there (each after the new move's own first update and
/// evaluate) and is replaced by the next; persisting its location, its rotation along its way when asked. BlendIn 0.15, no
/// BlendOut: each new order comes in over 0.15 s from where the unit stands. Nothing ends it but the handle's next move: it
/// arrives and stands there. Baron Nashor's instruments and the Rift Herald run so (GA_MoveToTargetOffgrid_Baron_C), off the
/// grid all the while.
pub fn start_walk(w: &World, unit: &ObjRef, to: (f64, f64), z: f64, speed: f64, turns: bool) -> bool {
    let Some(e) = actor(unit) else { return false };
    let u = act!(e);
    if u.destroyed.get() {
        return false;
    }
    let (pos, za, now, speed) = (u.pos.get(), u.pos_z.get(), w.now.get(), speed as f32 as f64);
    let dur = if speed > 0.0 { way3(to.0 - pos.0, to.1 - pos.1, z - za) / speed } else { 0.0 };
    let g = Rc::new(Glide { unit: unit.clone(), at_place: false, recorded: Cell::new(false), places: true, turned: None, prio: 4, easing: 0, kind: GlideKind::Speed, curve: None, circle: None, circle_fwd: Cell::new(None), dir: Cell::new((1.0, 0.0)), dir_z: Cell::new(0.0), height: 0.0, persist: true, walk: true, blend_in: 0.15f32 as f64, player: std::rc::Weak::new(), a: Cell::new(pos), b: Cell::new(to), follow: RefCell::new(None), t0: Cell::new(now), t1: Cell::new(now + dur), speed, accel: (0.0, 0.0, 0.0), ticking: Cell::new(true), cancelled: Cell::new(false), done: None, rot: Cell::new(0), blend_out: 0.0, fading: Cell::new(false), spring_k: 0.0, spring: Cell::default(), upd: Cell::new(None), turn_kind: if turns { 2 } else { 0 }, last: Cell::new(None), offset: (0.0, 0.0, 0), za: Cell::new(za), zb: Cell::new(z), zoff: 0.0, retargeted: Cell::new(false), out_xy: Cell::new(pos), out_z: Cell::new(za) });
    crate::events::emit(|| crate::events::Ev::new(now, u.key.as_str(), crate::events::MOVE, "4", 0.0, 0.0, ""));
    let old = w.part::<Walks>("walks").0.borrow_mut().remove(&u.key);
    let ls = w.part::<LocLayers>("location layers");
    // (it comes in over the place the walk before it left, or over the unit's own)
    if let Some(o) = &old {
        ls.1.borrow_mut().insert(unit.name, (o.out_xy.get(), o.out_z.get()));
    } else if !has_live_glide(w, unit) {
        ls.1.borrow_mut().insert(unit.name, (pos, za));
    }
    ls.0.borrow_mut().push(g.clone());
    u.loc_live.set(true);
    let before = crate::world::Transform::of(unit);
    if turns {
        let r = crate::world::RotRequest { prio: 4, mode: crate::world::RotMode::Glide { stays: g.persist }, to: 0.0, turn: 0.0, dur, blend_in: g.blend_in, blend_out: g.blend_out, persist: false, part: None, track: None };
        g.rot.set(crate::world::add_rotation(u, now, r, 0));
    }
    w.move_register(u.key);
    w.add_ticker(g.clone());
    g.in_call(w, before);
    if let Some(o) = old {
        o.leave(w);
    }
    cancel_step(w, unit);
    crate::roaming::interrupt(w, unit);
    unit.props_mut().shift_remove(&n!("@pending_teleport"));
    w.part::<Walks>("walks").0.borrow_mut().insert(u.key, g);
    true
}

/// Another move takes the unit's main handle: its walk ends where it is.
fn end_walk(w: &World, unit: &ObjRef) {
    let Some(e) = actor(unit) else { return };
    let g = w.part::<Walks>("walks").0.borrow_mut().remove(&act!(e).key);
    if let Some(g) = g {
        g.leave(w);
    }
}

/// A unit's movement component keeps its moves' layers sorted by priority, then age; the evaluate takes the first layer's
/// output whole and blends each later one in by its weight: a timeline move with BlendIn 0 has weight 1 at once, so a
/// higher-priority move hides a lower one's place while it runs, and with bPersistLocation while its timeline plays.
/// CD_Minion_Wolf19_Leap's movement part is Priority 9 (BlendIn 0, persisting); a step is Priority 4: a wolf whose step is
/// asked during its leap leaps there.
/// Tests only: a live location layer of Priority `prio` on the unit (a timeline move standing still where the unit is); the
/// returned closure cancels it.
#[doc(hidden)]
pub fn test_location_layer(w: &World, unit: &ObjRef, prio: u8) -> impl Fn() {
    let pos = actor(unit).map_or((0.0, 0.0), |e| act!(e).pos.get());
    let pz = actor(unit).map_or(0.0, |e| act!(e).pos_z.get());
    let now = w.now.get();
    let g = Rc::new(Glide { unit: unit.clone(), at_place: false, recorded: Cell::new(false), places: true, turned: None, prio, easing: 0, kind: GlideKind::Line, curve: None, circle: None, circle_fwd: Cell::new(None), dir: Cell::new((1.0, 0.0)), dir_z: Cell::new(0.0), height: 0.0, persist: false, walk: false, blend_in: 0.0, player: std::rc::Weak::new(), a: Cell::new(pos), b: Cell::new(pos), follow: RefCell::new(None), t0: Cell::new(now), t1: Cell::new(now + 10.0), speed: 0.0, accel: (0.0, 0.0, 0.0), ticking: Cell::new(true), cancelled: Cell::new(false), done: None, rot: Cell::new(0), blend_out: 0.0, fading: Cell::new(false), spring_k: 0.0, spring: Cell::default(), upd: Cell::new(None), turn_kind: 0, last: Cell::new(None), offset: (0.0, 0.0, 0), za: Cell::new(pz), zb: Cell::new(pz), zoff: 0.0, retargeted: Cell::new(false), out_xy: Cell::new(pos), out_z: Cell::new(pz) });
    w.part::<LocLayers>("location layers").0.borrow_mut().push(g.clone());
    move || g.cancelled.set(true)
}

pub fn location_held(w: &World, unit: &ObjRef, prio: u8) -> bool {
    let ls = w.part::<LocLayers>("location layers");
    let mut l = ls.0.borrow_mut();
    l.retain(|g| g.live());
    l.iter().any(|g| g.prio > prio && Rc::ptr_eq(&g.unit, unit))
}

fn has_live_glide(w: &World, unit: &ObjRef) -> bool {
    let ls = w.part::<LocLayers>("location layers");
    let mut l = ls.0.borrow_mut();
    l.retain(|g| g.live());
    l.iter().any(|g| g.places && Rc::ptr_eq(&g.unit, unit))
}

/// The evaluate of the unit's location, at a layer's update, end or cancel: the live timeline moves folded in (priority,
/// age) order over the place of the Priority-4 move below them (LocLayers), each by its weight now: place += (layer - place)
/// x weight (never over the place shown the frame before). With none left the lower place shows, a held grid move with it
/// (`natives_board::reveal_pending`). When one of two persisting layers of the same priority stops (K'Sante's
/// CD_KSante19_Knockback over Rell's older CD_Rell19_Spell2_Slam), the unit goes back to the place of the one that remains.
pub fn eval_location_layers(w: &World, unit: &ObjRef) {
    let mut ordered: Vec<Rc<Glide>> = {
        let ls = w.part::<LocLayers>("location layers");
        let mut l = ls.0.borrow_mut();
        l.retain(|g| g.live());
        l.iter().filter(|g| g.places && Rc::ptr_eq(&g.unit, unit)).cloned().collect()
    };
    let Some(e) = actor(unit) else { return };
    let u = act!(e);
    let below = w.part::<LocLayers>("location layers").1.borrow().get(&unit.name).copied();
    let (mut pos, mut z) = below.unwrap_or((u.pos.get(), u.pos_z.get()));
    if ordered.is_empty() {
        if below.is_some() {
            w.part::<LocLayers>("location layers").1.borrow_mut().remove(&unit.name);
            crate::world::root_place(u, pos, z);
        }
        crate::natives_board::reveal_pending(w, unit);
        return;
    }
    ordered.sort_by_key(|g| g.prio);
    let now = w.now.get();
    for g in &ordered {
        let (wgt, p, h) = (g.weight(now), g.out_xy.get(), g.out_z.get());
        if g.recorded.get() && wgt >= 1.0 {
            (pos, z) = (p, h);
        } else {
            // (at weight 1 too: over a layer that stands elsewhere a last bit can go)
            pos = (pos.0 + (p.0 - pos.0) * wgt, pos.1 + (p.1 - pos.1) * wgt);
            z = crate::world::in_world([z, h], |[z, h]| z + (h - z) * wgt);
        }
    }
    crate::world::root_place(u, pos, z);
}

/// A move asked of a unit or cancelled updates and evaluates every move of its component in the call, not that one alone:
/// the unit's other timeline moves (all but `me`), in the order they were asked. True Damage Akali's re-aimed dash is over
/// in the walk, where that first arrival is dropped, and arrives as her strike's timeline lets go of its facing in the same
/// frame.
fn others_in_call(w: &World, unit: &ObjRef, me: Option<&Glide>) {
    others_in_call_from(w, unit, me, None);
}

/// The same; `before`: the unit's transform before the request, when that has turned it out of the level already.
fn others_in_call_from(w: &World, unit: &ObjRef, me: Option<&Glide>, before: Option<crate::world::Transform>) {
    let mine = |g: &Rc<Glide>| me.is_some_and(|m| std::ptr::eq(Rc::as_ptr(g), m));
    let live: Vec<Rc<Glide>> = {
        let ls = w.part::<LocLayers>("location layers");
        let l = ls.0.borrow();
        l.iter().filter(|g| Rc::ptr_eq(&g.unit, unit) && g.ticking.get() && !g.cancelled.get() && !mine(g)).cloned().collect()
    };
    if live.is_empty() {
        if before.is_some() {
            w.unit_evaluated(unit, before);
        }
        return;
    }
    let old = before.or_else(|| crate::world::Transform::of(unit));
    let over: Vec<Rc<Glide>> = live.into_iter().filter(|g| g.update(w)).collect();
    for g in &over {
        g.arrive(w);
    }
    if over.is_empty() {
        eval_location_layers(w, unit);
    }
    for g in &over {
        g.queue_done(w);
    }
    w.unit_evaluated(unit, old);
    tell_move_events(w, unit);
}

/// An evaluate of the unit's component is over: its waiting move events are told (World::tell_move_events).
fn tell_move_events(w: &World, unit: &ObjRef) {
    if let Some(e) = actor(unit) {
        w.tell_move_events(act!(e).key);
    }
}

/// The same for a request that is no timeline's: a grid move's (a step, a teleport to a hex, a SetLocation, a roam and its stop).
pub fn moves_in_call(w: &World, unit: &ObjRef) {
    others_in_call(w, unit, None);
}

/// A way's length in 3-D: X and Y squared and added, Z squared added to them, the square root, a level way's too (a
/// correctly rounded hypotenuse can be a last bit longer).
pub fn way3(dx: f64, dy: f64, dz: f64) -> f64 {
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Given places where a unit's own moves end, by unit: (frame, place), for the last bits alone. Asked for a move aimed at
/// its timeline's place (Glide::at_place) and no other: that place's last bits come from the timelines' places at rest
/// (chrono::PlaceActors), which every board of the round takes from and gives back to; a fight run alone has only its own. A
/// place 1e-8 off or more is not taken. The place's height above the board likewise.
#[derive(Default)]
pub struct RecordedEnds(pub RefCell<crate::fx::HashMap<Name, Vec<(i64, (f64, f64), Option<f64>)>>>);

impl RecordedEnds {
    fn of(&self, w: &World, unit: Name, at: (f64, f64), up: f64) -> Option<((f64, f64), f64)> {
        let ends = self.0.borrow();
        let l = ends.get(&unit)?;
        let frame = w.part::<crate::world::TickOrder>("tick order").cur.get();
        let near = |p: &(f64, f64)| (p.0 - at.0).abs() < 1e-8 && (p.1 - at.1).abs() < 1e-8;
        // FC_ENDS=UNIT (stderr, a diagnostic): each end of a move of that unit, to the last bit, and the given ends around
        // it
        if std::env::var("FC_ENDS").is_ok_and(|k| unit.as_str().contains(k.as_str())) {
            eprintln!("END f{frame} {unit} {at:?} given {:?}", l.iter().filter(|x| (x.0 - frame).abs() < 4).collect::<Vec<_>>());
        }
        l.iter().find(|x| x.0 == frame && near(&x.1)).map(|x| (x.1, x.2.filter(|z| (z - up).abs() < 1e-8).unwrap_or(up)))
    }

    /// The place a move that begins now is aimed at, to the bit: its next given end where that lies at `to`. The whole way
    /// goes there, not its last step alone: K/DA Akali can dash along the line midway between two rows of hexes, where a
    /// last bit decides which hex is her nearest and what she paints.
    fn ahead(&self, w: &World, unit: Name, to: (f64, f64)) -> Option<(f64, f64)> {
        let ends = self.0.borrow();
        let frame = w.part::<crate::world::TickOrder>("tick order").cur.get();
        let near = |p: &(f64, f64)| (p.0 - to.0).abs() < 1e-8 && (p.1 - to.1).abs() < 1e-8;
        ends.get(&unit)?.iter().filter(|x| x.0 >= frame && near(&x.1)).min_by_key(|x| x.0).map(|x| x.1)
    }
}

impl Glide {
    /// One update of the move at the clock: the followed target's place, the mode's end time, its place and rotation;
    /// whether it arrived. Written to the unit by eval_location_layers.
    fn update(&self, w: &World) -> bool {
        // the followed actor's place its last evaluate wrote (places change only in the evaluate): a mover listed in this
        // walk stands where it stood before its update (World::walk_place)
        let gone = |v: &Value| v.as_obj().and_then(actor).is_some_and(|t| act!(t).destroyed.get());
        if let Some(v) = self.follow.borrow().as_ref().filter(|v| !gone(v)) {
            if let Some(p) = place_of(v) {
                let p = v.as_obj().and_then(actor).map_or(p, |t| w.walk_place(act!(t).key, p));
                let (at, up) = target_point3(w, v, (p, lift_of(v)), self.offset, self.zoff);
                self.b.set(at);
                self.zb.set(up);
            }
        }
        if let Some(a) = actor(&self.unit).filter(|_| self.at_place && self.last.get().is_none()) {
            if let Some(to) = w.part::<RecordedEnds>("recorded move ends").ahead(w, act!(a).key, self.b.get()) {
                self.b.set(to);
            }
        }
        self.refresh_end();
        let (now, t0, t1) = (w.now.get(), self.t0.get(), self.t1.get());
        // a move of no length (|Duration| <= 1e-8) is over at its first update whatever the float StartTime (Pyke's
        // CD_Pyke19_MoveToFinalHex)
        let over = match self.kind {
            GlideKind::Attached => self.follow.borrow().as_ref().map_or(true, gone),
            GlideKind::Camera => false,
            // (its place's persist or its turn's; no part of 19.2 persists its turn alone)
            GlideKind::Teleport => self.persist,
            _ => now >= t1 - 1e-9 || (t1 - t0).abs() <= 1e-8,
        };
        let k = mode_share(if over { 1.0 } else { eased_percent(now, t0, t1, self.easing) }, t0, t1);
        let before = self.last.get().map(|p| (p.0, p.1, self.out_z.get()));
        let (mut xy, mut z) = self.place_at(k);
        if let Some(a) = actor(&self.unit).filter(|_| over && self.at_place) {
            if let Some(end) = w.part::<RecordedEnds>("recorded move ends").of(w, act!(a).key, xy, z) {
                (xy, z) = end;
                self.recorded.set(true);
                act!(a).recorded_end.set(Some(end));
            }
        }
        // the spring: the place follows the mode's at the part's SpringStiffness, from the start point on, over the time
        // since the update before; an update in no time (the request's own) takes the mode's place
        let dt = now - self.upd.replace(Some(now)).unwrap_or(now);
        if self.spring_k > 0.0 && dt > 0.0 {
            let (p, v) = self.spring.get();
            let (p, v) = spring_update3(p, v, [xy.0, xy.1, z], self.spring_k, dt);
            self.spring.set((p, v));
            (xy, z) = ((p[0], p[1]), p[2]);
        }
        self.out_xy.set(xy);
        self.out_z.set(z);
        self.last.set(Some(xy));
        // FC_GLIDE=UNIT (stderr, a diagnostic): each update of a timeline move of that unit: the frame, its place, the followed unit's
        if crate::env_once!("FC_GLIDE").is_some() && actor(&self.unit).is_some_and(|e| std::env::var("FC_GLIDE").is_ok_and(|k| act!(e).key.as_str().contains(k.as_str()))) {
            let frame = w.part::<crate::world::TickOrder>("tick order").cur.get();
            let lead = self.follow.borrow().as_ref().and_then(|v| v.as_obj()).and_then(actor).map(|t| (act!(t).key, act!(t).pos.get(), w.walk_place(act!(t).key, act!(t).pos.get()), w.walk_forward(act!(t).key, act!(t).forward.get())));
            eprintln!("GLIDING f{frame} at ({:.4}, {:.4}) after {lead:?}", xy.0, xy.1);
        }
        // a re-aimed move's first arrival is dropped
        let arrived = over && self.kind != GlideKind::FreeOrbit && !self.retargeted.replace(false);
        self.turn(w, before, k, arrived);
        arrived
    }

    /// Its mode's place at the eased share k of its time (every mode reads the eased time).
    fn place_at(&self, k: f64) -> ((f64, f64), f64) {
        let (a, b, za, zb) = (self.a.get(), self.b.get(), self.za.get(), self.zb.get());
        let up = |share: f64, arc: f64| crate::world::in_world([za, zb], |[za, zb]| za + (zb - za) * share + arc);
        match self.kind {
            GlideKind::Knockup => (a, crate::world::in_world([za], |[za]| za + self.arc(k))),
            GlideKind::Camera | GlideKind::Offset => (a, za),
            GlideKind::Teleport | GlideKind::Attached => (b, zb),
            GlideKind::Curve => {
                let (p, t) = self.curve.as_ref().map_or(([0.0; 3], [1.0, 0.0, 0.0]), |c| c.at(k, [b.0 - a.0, b.1 - a.1, zb - za]));
                self.dir.set((t[0], t[1]));
                self.dir_z.set(t[2]);
                ((a.0 + p[0], a.1 + p[1]), crate::world::in_world([za], |[za]| za + p[2]))
            }
            GlideKind::Orbit | GlideKind::FreeOrbit => {
                let Some(m) = self.circle.as_ref() else { return (b, zb) };
                let f = self.circle_fwd.get().unwrap_or_else(|| orbit_forward(m, a, b, za - zb));
                self.circle_fwd.set(Some(f));
                let (at, way) = circle_at(m, f, b, k, self.t1.get() - self.t0.get());
                self.dir.set(way);
                (at, zb)
            }
            // (these four write the start and the way times the share, at its end too, where a last bit may be lost; the
            // accelerating mode writes its target)
            GlideKind::Timed | GlideKind::TimedHeight | GlideKind::Speed | GlideKind::SpeedHeight => ((a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k), up(k, self.arc(k))),
            _ if k >= 1.0 => (b, zb),
            GlideKind::Accel | GlideKind::AccelHeight => {
                let len = way3(b.0 - a.0, b.1 - a.1, zb - za);
                let f = gone_share(len, accelerated_straight(k * (self.t1.get() - self.t0.get()), self.accel.0, self.accel.1, self.accel.2));
                let z = if self.kind == GlideKind::Accel { up(f, 0.0) } else { up(k, self.arc(k)) };
                ((a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f), z)
            }
            _ => ((a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k), up(k, self.arc(k))),
        }
    }

    /// The arc's height at the eased share k: H - 4 H (k - 0.5)^2, 0 from 1 on (Renekton's dive,
    /// CD_Renekton19_HeroAugment_GrantShieldAndDive, is a hop with an easing).
    fn arc(&self, k: f64) -> f64 {
        if self.height == 0.0 || k >= 1.0 { 0.0 } else { self.height - 4.0 * self.height * (k - 0.5) * (k - 0.5) }
    }

    /// Its move is over (the event stream's arrival). An update runs through every state it reaches: a move that persists
    /// keeps its layer; another leaves in this very update, the lower layers' place showing at once, or, with a BlendOut,
    /// fades out over it (none for a Duration of 1e-4 or less).
    fn arrive(&self, w: &World) {
        let Some(e) = actor(&self.unit) else { return };
        let u = act!(e);
        self.ticking.set(false);
        self.fading.set(!self.persist && self.blend_out > 0.0 && (self.t1.get() - self.t0.get()).abs() > 1e-4);
        eval_location_layers(w, &self.unit);
        crate::events::emit(|| crate::events::Ev::new(w.now.get(), u.key.as_str(), crate::events::ARRIVE, "move", 0.0, 0.0, ""));
    }

    /// The update and evaluate a request makes in its own call: its place shown, the unit's overlaps tested there, a move
    /// already over told to its part's handler at once. `old`: its transform before the call.
    fn in_call(&self, w: &World, old: Option<crate::world::Transform>) {
        crate::world::turns_in_call(w, &self.unit);
        others_in_call(w, &self.unit, Some(self));
        let arrived = self.update(w);
        if arrived {
            self.arrive(w);
        } else {
            eval_location_layers(w, &self.unit);
        }
        if arrived {
            self.queue_done(w);
        }
        w.unit_evaluated(&self.unit, old);
        tell_move_events(w, &self.unit);
    }

    /// The move is over: its part's handler hears of it at the end of the evaluate.
    fn queue_done(&self, w: &World) {
        if let (Some(f), Some(e)) = (self.done.clone(), actor(&self.unit)) {
            w.queue_move_event(act!(e).key, Box::new(move |w: &World| f(w)));
        }
    }

    /// A walk's end (start_walk): cancelled not at once, its way of facing fading over its BlendOut.
    fn leave(&self, w: &World) {
        self.cancelled.set(true);
        self.ticking.set(false);
        if let Some(e) = actor(&self.unit).filter(|_| self.rot.get() != 0) {
            crate::world::cancel_rotation(act!(e), w.now.get(), self.rot.get(), false);
        }
    }

    /// Its mode's retarget, run on a copy of the live move whose end point (b, zb) is already the new one: the re-aimed
    /// request is a copy of the live move with its start point, start time and length; only what the retarget writes
    /// changes. TFTFixedTimeMovement: the start := end - (end - place) / (1 - t), the times kept; the fixed-speed modes: the
    /// start := (place - end t) / (1 - t), StartTime := then - t x way / MoveSpeed; TFTFixedTimeWithHeightMovement: the same
    /// start, the span kept; the with-height modes take the arc's height off the place first; a move at its end starts from
    /// the place, its times kept. t is the (eased) share at the last update, the place that update's, both in 3-D. All four
    /// mark it re-aimed. The knock-up's, the teleport's and the others' retargets are empty.
    fn rebase(&self, now: f64) {
        if !matches!(self.kind, GlideKind::Timed | GlideKind::TimedHeight | GlideKind::Speed | GlideKind::SpeedHeight) {
            return;
        }
        self.retargeted.set(true);
        let (t0, t1) = (self.t0.get(), self.t1.get());
        let t = if self.ticking.get() { eased_percent(now, t0, t1, self.easing) } else { 1.0 };
        let (here, z) = (self.out_xy.get(), self.out_z.get() - self.arc(t));
        let (b, zb) = (self.b.get(), self.zb.get());
        let left = 1.0 - t;
        if left <= if self.kind == GlideKind::TimedHeight { 9.999999747378752e-5 } else { 0.0 } {
            self.a.set(here);
            self.za.set(z);
        } else if self.kind == GlideKind::Timed {
            self.a.set((b.0 - (b.0 - here.0) / left, b.1 - (b.1 - here.1) / left));
            self.za.set(zb - (zb - z) / left);
        } else {
            self.a.set(((here.0 - b.0 * t) / left, (here.1 - b.1 * t) / left));
            self.za.set((z - zb * t) / left);
        }
        if self.speed > 0.0 && left > 0.0 {
            let a = self.a.get();
            self.t0.set(t0 + t * (t1 - t0) - t * (way3(b.0 - a.0, b.1 - a.1, zb - self.za.get()) / self.speed));
        }
        self.refresh_end();
    }

    /// Its layer's weight at `now`: its blend-in's under way, whole once arrived, 1 - (now - EndTime) / BlendOut in its
    /// blend-out.
    fn weight(&self, now: f64) -> f64 {
        if self.fading.get() {
            // (in floats as the blend-in)
            let dur = self.t1.get() - self.t0.get();
            let (t, k) = (((now - self.t0.get()) / dur) as f32, (self.blend_out / dur + 1.0) as f32);
            (1.0 - ((t - 1.0) / (k - 1.0)).clamp(0.0, 1.0)) as f64
        } else if self.ticking.get() {
            // (from its EndTime on a move that does not persist weighs nothing, whether it has arrived or not: one that
            // never arrives, as a teleport that does not persist, shows the layer below before its part stops)
            let (t0, t1) = (self.t0.get(), self.t1.get());
            let r = if (t1 - t0).abs() > 1e-8 { ((now - t0) / (t1 - t0)) as f32 } else if now < t1 { 0.0 } else { 1.0 };
            if r >= 1.0 && !self.persist { 0.0 } else { self.blend_weight(now) }
        } else {
            1.0
        }
    }

    /// The location layer's weight at `now` in its blend-in: t = (now - StartTime) / Duration (|Duration| > 1e-8), f =
    /// clamp(BlendIn / Duration) when |Duration| > 1e-4 (else 0); t < f: w = clamp(t / f) (1 when |BlendIn| <= 1e-8), else
    /// 1; the evaluate folds the layer in as pos + (layer - pos) x w. t, f and w are floats, as the rotation layer's. The
    /// weight counts even for a short BlendIn (CD_Lucian19_Dash, 0.02): it decides how far the unit has gone in its first
    /// frame, and with it the length of the curve of a flight that follows it.
    fn blend_weight(&self, now: f64) -> f64 {
        let dur = self.t1.get() - self.t0.get();
        if self.blend_in.abs() <= 1e-8 || dur.abs() <= 1e-4 || !dur.is_finite() {
            return 1.0;
        }
        let t = ((now - self.t0.get()) / dur) as f32;
        let f = (self.blend_in / dur).clamp(0.0, 1.0) as f32;
        if t < f { (t / f).clamp(0.0, 1.0) as f64 } else { 1.0 }
    }

    /// The fixed-speed modes' end time, at the start of each update: from the way from the start point to the target at its
    /// speed, in 3-D (Pyke's CD_Pyke19_MoveToFinalHex can start high up).
    fn refresh_end(&self) {
        if self.speed > 0.0 {
            let (a, b) = (self.a.get(), self.b.get());
            self.t1.set(self.t0.get() + way3(b.0 - a.0, b.1 - a.1, self.zb.get() - self.za.get()) / self.speed);
        } else if matches!(self.kind, GlideKind::Accel | GlideKind::AccelHeight) {
            let (a, b) = (self.a.get(), self.b.get());
            self.t1.set(self.t0.get() + accel_time(way3(b.0 - a.0, b.1 - a.1, self.zb.get() - self.za.get()), self.accel));
        }
    }

    /// The move's rotation for this update (turn_kind) into its layer: FVector::ToOrientationQuat of a way in 3-D, a yaw and a
    /// pitch (atan2(z, its length on the ground)). `k`: the eased share the update took.
    fn turn(&self, w: &World, before: Option<(f64, f64, f64)>, k: f64, arrived: bool) {
        let id = self.rot.get();
        let Some(e) = actor(&self.unit).filter(|_| id != 0) else { return };
        let u = act!(e);
        let (here, b) = (self.out_xy.get(), self.b.get());
        crate::world::glide_span(u, id, self.t0.get(), self.t1.get());
        let along = |x: f64, y: f64, z: f64| (crate::bionic::atan2(y, x), if z == 0.0 { 0.0 } else { crate::bionic::atan2(z, (x * x + y * y).sqrt()) });
        let way = match self.turn_kind {
            // target - the place the last update wrote, no small-vector test: before the first update that place is the zero
            // vector, so the request's own update faces the world origin's way from the target
            1 => {
                let p = before.unwrap_or((0.0, 0.0, self.zb.get()));
                Some(along(b.0 - p.0, b.1 - p.1, self.zb.get() - p.2))
            }
            // target - the new place, skipped when every axis is within 1e-4
            2 => {
                let d = (b.0 - here.0, b.1 - here.1, self.zb.get() - self.out_z.get());
                if d.0.abs() <= 1e-4 && d.1.abs() <= 1e-4 && d.2.abs() <= 1e-4 { None } else { Some(along(d.0, d.1, d.2)) }
            }
            // the rotation of the velocity (target - start) x (1 / Duration), its arc's (4 - 8 share) Height / Duration on
            // Z; the zero vector (yaw 0) for a Duration of 1e-4 or less
            3 => {
                let dur = self.t1.get() - self.t0.get();
                if dur > 0.0001 {
                    let (a, inv) = (self.a.get(), 1.0 / dur);
                    let rise = (self.zb.get() - self.za.get()) * inv + self.height * (4.0 - 8.0 * k.clamp(0.0, 1.0)) / dur;
                    Some(along((b.0 - a.0) * inv, (b.1 - a.1) * inv, rise))
                } else {
                    Some((0.0, 0.0))
                }
            }
            4 => Some(along(self.dir.get().0, self.dir.get().1, self.dir_z.get())),
            // the holder's rotation (bRotationMatchesTarget)
            5 => self.follow.borrow().as_ref().and_then(|v| v.as_obj()).and_then(actor).filter(|e| !act!(e).destroyed.get()).map(|e| {
                let f = w.walk_forward(act!(e).key, act!(e).forward.get());
                (f.1.atan2(f.0), 0.0)
            }),
            // along the velocity, when an axis of it is above 1e-4; else along the way
            6 => {
                let a = self.a.get();
                let all = [b.0 - a.0, b.1 - a.1, self.zb.get() - self.za.get()];
                let v = lofted_velocity(all, self.accel, k * (self.t1.get() - self.t0.get()), k, self.height);
                let d = if v.iter().any(|x| x.abs() > 9.999999747378752e-5) { v } else { all };
                Some(along(d[0], d[1], d[2]))
            }
            // without a local player's camera it takes the request's target rotation, and that is the identity: Ocean Song's
            // instruments stand at yaw 0, over a face layer
            7 => Some((0.0, 0.0)),
            // (the way from the start to the end, not what is left of it)
            9 => {
                let a = self.a.get();
                Some(along(b.0 - a.0, b.1 - a.1, self.zb.get() - self.za.get()))
            }
            // between the two rotations, the short way round, by the share of its time
            8 => {
                let (from, to) = self.turned.unwrap();
                let q = crate::rotation::normalised(crate::rotation::slerp(k.clamp(0.0, 1.0), from, to));
                crate::world::set_glide_rotation(u, w.now.get(), id, Some(q), arrived);
                return;
            }
            _ => None,
        };
        match way {
            None if !arrived => {}
            way => crate::world::set_glide_rotation(u, w.now.get(), id, way.map(|(y, p)| crate::rotation::of(y, p)), arrived),
        }
    }
    fn live(&self) -> bool {
        // an arrived move that persists its location stays with weight 1 until it is cancelled: the part's stop cancels it
        // unless bPersistLocation, the timeline's stop always (Player::moves). That comes after OnChronoStopped, whose
        // script still finds the unit there (True Damage Akali picks her next target from her strike's end, not from her
        // hex), and waits as long as a flight holds the timeline.
        !self.cancelled.get() && (self.ticking.get() || self.fading.get() || (self.persist && (self.walk || self.player.strong_count() > 0)))
    }
}

/// The place of a timeline target: a unit's body, or a grid slot's centre.
fn place_of(v: &Value) -> Option<(f64, f64)> {
    let o = v.as_obj()?;
    if let Some(e) = actor(o) {
        return Some(act!(e).pos.get());
    }
    crate::natives_board::slot_of(o).map(|s| s.pos)
}

/// A timeline's facing part (TFTChronoModuleFacing, Mode TFTFaceTargetMovement) at its play point: its Actor (1: the
/// timeline's source) turns to face its Facing reference (Mesh.TargetReference 2: the timeline's target; else the place the
/// timeline was started at). It is a move request on its Actor: Priority 9, Duration = the part's window - BlendOut, BlendIn
/// / BlendOut the part's, persisting its rotation when bPersist, rotation only. The way from the unit to the target point is
/// read again from the target actor in every update; the move never arrives while it has a target actor.
/// `span` is the part's window in the timeline's own seconds: the move's Duration = span - BlendOut is not divided by the
/// play rate and may be negative (a facing shown for one evaluate only when it has a BlendIn). `age`: how far the timeline
/// is into the part: the move's StartTime = now - age, in floats. The part asks again, the whole request, when a reference
/// of its timeline changes while it plays (SetTargetActor, a moved place): with an age past its BlendIn the new way has full
/// weight at once, and the old move blends out below it.
pub fn module_facing(w: &World, player: &Rc<Player>, m: &Rc<Module>, span: f32, age: f32) {
    let o = Value::Obj(m.obj.clone());
    // (a place a timeline was started at is no unit)
    let who = |r: i64| Some(player.reference(r));
    let Some(unit) = who(vnum(&o, crate::n!("Actor"), 1.0) as i64).and_then(|v| v.as_obj().cloned()).filter(|u| is_actor(u)) else { return };
    let facing = o.get(crate::n!("Facing"));
    let r = vnum(&facing.get(crate::n!("Mesh")), crate::n!("TargetReference"), 2.0) as i64;
    let track = who(r).and_then(|v| v.as_obj().cloned()).filter(|g| is_actor(g) && !Rc::ptr_eq(g, &unit));
    if track.as_ref().and_then(actor).is_some_and(|e| act!(e).destroyed.get()) {
        return;  // a target gone or back in its pool: nothing is asked, a move the part has stays
    }
    // a target actor that is not a unit (world.rs FacePoint): a grid slot, or the timeline's place (its TFTChronoActor,
    // reference 2 when the play was given a TargetLocation)
    let slot = if track.is_none() { who(r).and_then(|v| v.as_obj().and_then(crate::natives_board::slot_of)).map(|s| s.pos) } else { None };
    // the reference's own Position is an offset from it, turned with it. One part has one: Annie's jump onto Tibbers, (100,
    // 0, 0). A place has no rotation here: none of those has an offset.
    let by = facing.get(crate::n!("Position"));
    let by = (vnum(&by, crate::n!("X"), 0.0), vnum(&by, crate::n!("Y"), 0.0));
    let point = match (&track, slot) {
        (Some(t), _) if by != (0.0, 0.0) => Some(crate::world::FacePoint::Beside(Rc::downgrade(t), by)),
        (Some(_), _) => None,
        (None, Some(p)) => Some(crate::world::FacePoint::Fixed(p)),
        (None, None) if player.location.get().is_some() => Some(crate::world::FacePoint::Place(Rc::downgrade(player))),
        (None, None) => return,
    };
    let goal = match &track {
        Some(g) => point.as_ref().and_then(|p| p.at()).unwrap_or_else(|| act!(actor(g).unwrap()).pos.get()),
        None => slot.or(player.location.get()).unwrap(),
    };
    let ue = actor(&unit).unwrap();
    let a = act!(ue);
    let p = a.pos.get();
    let (dx, dy) = (goal.0 - p.0, goal.1 - p.1);
    // the rotation is written only when an axis of the way is above the threshold; a zero way writes nothing, so the move's
    // output stays its set-up rotation, the unit's own. The request is made all the same.
    let to = if dx.abs() <= 1e-4 && dy.abs() <= 1e-4 {
        let f = a.forward.get();
        f.1.atan2(f.0)
    } else {
        dy.atan2(dx)
    };
    let blend_in = vnum(&o, crate::n!("BlendIn"), 0.0);
    let blend_out = vnum(&o, crate::n!("BlendOut"), 0.0);
    let persist = o.get(crate::n!("bPersist")).truthy();
    // never eased, whatever the asset's Mode says: the part puts a new TFTFaceTargetMovement in place of its Mode, with no
    // easing. The turn is the target's direction from its first update on, shown with the BlendIn. With an actor to face the
    // move never arrives and follows it (world::RotMode::Face).
    let ease = false;
    // the part keeps one move handle, the newest move's: a part played again, or re-aimed, asks with it, so its older move
    // is cancelled by the request (at its end, not at once), and its stop finds the new one
    let key = (player.uid, Rc::as_ptr(m) as usize);
    let old = a.rot_layers.borrow_mut().iter_mut().find(|x| x.part == Some(key)).map_or(0, |x| {
        x.part = None;
        x.id
    });
    let r = crate::world::RotRequest { prio: 9, mode: crate::world::RotMode::Face { ease }, to, turn: 0.0, dur: (span - blend_out as f32) as f64, blend_in, blend_out, persist, part: Some(key), track: track.as_ref() };
    let now = w.now.get();
    crate::world::request_rotation_from(a, now, (now as f32 - age) as f64, r, old, point);
    // the request updates her other moves too (others_in_call): Annie on Tibbers reads his place anew. In the walk she
    // stands where he stood a frame ago; with her attack's facing she is level with him at once and stays there in the next
    // frame
    others_in_call(w, &unit, None);
    // one hook a part, a second play of it included (chrono.rs tell_active calls those on the Active list)
    if !player.retarget.borrow().iter().any(|(x, _)| Rc::ptr_eq(x, m)) {
        let (pw, mw) = (Rc::downgrade(player), Rc::downgrade(m));
        player.retarget.borrow_mut().push((m.clone(), Rc::new(move |w: &World, _: &Value| {
            if let (Some(player), Some(m)) = (pw.upgrade(), mw.upgrade()) {
                module_facing(w, &player, &m, span, player.part_age(&m));
            }
        })));
    }
}

/// A facing part stops (its stop point, its timeline's phase end or stop): the move of its handle is cancelled, a persisting
/// part's too, at once when the part has no BlendOut, else the move blends out over it. A part that does not persist and has
/// a BlendOut is cancelled earlier by its own tick (chrono.rs Player::facing_let_go). The move is found by the part that
/// asked for it (RotLayer::part); the cancel clears the part's handle.
pub fn release_facing(w: &World, player: &Player, m: &Module) {
    let o = Value::Obj(m.obj.clone());
    let who = player.reference(vnum(&o, crate::n!("Actor"), 1.0) as i64);
    if let Some(e) = who.as_obj().and_then(actor) {
        let a = act!(e);
        let key = (player.uid, m as *const Module as usize);
        let held = a.rot_layers.borrow_mut().iter_mut().find(|x| x.part == Some(key)).map(|x| {
            x.part = None;
            (x.id, x.blend_out)
        });
        if let Some((id, blend_out)) = held {
            crate::world::cancel_rotation(a, w.now.get(), id, !(blend_out > 0.0));
            others_in_call(w, who.as_obj().unwrap(), None);
        }
    }
}

/// A part's move handle id: each request its own (0 is none).
static MOVE_HANDLE_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A movement part's BlendOut, taken off its move's duration.
pub fn module_blend_out(m: &Rc<Module>) -> f64 {
    vnum(&Value::Obj(m.obj.clone()), crate::n!("BlendOut"), 0.0)
}

pub fn module_movement(w: &World, player: &Rc<Player>, m: &Rc<Module>, window: f64, age: f32) {
    let o = &m.obj;
    // a part may turn its unit alone (eleven of 19.2's: Ocean Song's instruments, Janna's storm, a beast's step aside, the
    // show instrument's, a tactician's dive, Seraphine's and the violins' ceremonies on the bench): the same move, whose
    // layer holds no place (Glide::places)
    let places = o.get_n(crate::n!("bAffectsLocation")).truthy();
    if !places && !o.get_n(crate::n!("bAffectsRotation")).truthy() {
        return;
    }
    // the part's play first asks its move handle: while that holds a live, unpooled actor's move, the play does nothing (no
    // cancel, no new request). The handle is cleared only by the part's cancel, which a persisting part's stop skips, so a
    // persisting part played again in the same timeline (a loop, or a go-to that plays it anew) keeps its first move.
    let hkey = Rc::as_ptr(m) as usize;
    // the handle's test: its unit is still there and not `destroyed`
    if player.move_handles.borrow().get(&hkey).is_some_and(|(u, _)| actor(u).is_some_and(|e| !act!(e).destroyed.get())) {
        return;
    }
    // (a place a timeline was started at is no unit)
    let who = |r: i64| Some(player.reference(r));
    // The moved actor is the timeline's reference named by Actor: 1 the source, 2 the target, any other what a
    // TFTChronoModuleSpawnActor part spawned. No such actor is spawned here (the Infernal Idol's beam ends, references 5..8,
    // only show), so a part on another reference moves nothing: the idol's two "Beam End Movement" parts
    // (CD_InfernalIdol19_Cast and 3-star Pyke's CD_Pyke19_3StarInfernalIdol19_Cast, Actor 5) do not move the idol itself.
    let Some(unit) = who(vnum(&Value::Obj(o.clone()), crate::n!("Actor"), 1.0) as i64) else { return };
    let r = vnum(&o.get_n(crate::n!("Target")).get(crate::n!("Mesh")), crate::n!("TargetReference"), 0.0) as i64;
    let goal_actor = who(r);
    let Some(unit) = unit.as_obj().filter(|u| is_actor(u)).cloned() else { return };
    let ue = actor(&unit).unwrap();
    // the play asks for its target, a Mode and the actor its reference names (there and not pooled), no more: a unit off its
    // hex is moved as any other (a rider, the mosh pit's ghouls), and so is a body, with what flies to it: K'Sante, dead in
    // the frame of his cast, is still dashed by his timeline, his hitbox with him.
    if crate::natives_more::pooled(&unit) {
        return;
    }
    // The target reference may be a grid slot, and the move goes to its place: GA_Briar19_Spell sets its dash timeline's
    // target to the empty hex it lands next to (EndHex), and the "Land" phase's TFTChronoModuleMovement (target reference 2,
    // TFTFixedTimeMovement) slides her onto it.
    let slot_place = goal_actor.as_ref().and_then(|v| v.as_obj().and_then(crate::natives_board::slot_of)).map(|s| s.pos);
    let own_place = r == 1 && player.source_location.get().is_some() || r != 1 && player.location.get().is_some();
    let at_self = !own_place && goal_actor.as_ref().and_then(|v| v.as_obj()).is_some_and(|g| Rc::ptr_eq(g, &unit));
    // a reference that names nobody takes the root of reference 1, the timeline's source; only without one is it the origin.
    // The request names no target then. A timeline played toward no place (Locke dies on his way, the hex he was to go to is
    // refused him) is a move to where he stands, over in the call
    let named = goal_actor.as_ref().and_then(|v| v.as_obj()).is_some_and(|g| is_actor(g));
    let stand_in = who(1).filter(|v| !own_place && slot_place.is_none() && !named && v.as_obj().is_some_and(|g| is_actor(g)));
    let goal = match goal_actor.as_ref().and_then(|v| v.as_obj()).filter(|g| is_actor(g) && !Rc::ptr_eq(g, &unit)) {
        Some(g) => act!(actor(g).unwrap()).pos.get(),
        None if slot_place.is_some() => slot_place.unwrap(),
        // the place the timeline was started at (reference 1 of such a play)
        None if r == 1 && player.source_location.get().is_some() => player.source_location.get().unwrap(),
        // aimed at the moved unit itself, by either reference: its own root as it stands, height and all (a 3-star Smeech's
        // victims rise from where they are)
        None if at_self => act!(ue).pos.get(),
        None => {
            let source = || stand_in.as_ref().and_then(|v| v.as_obj()).map(|g| act!(actor(g).unwrap()).pos.get());
            match player.location.get().or_else(source).or_else(|| player.source_location.get()) {
                Some(l) => l,
                None => return,
            }
        }
    };
    // the part's Target Position (target_offset): on a unit's or a slot's place, not on the timeline's own place
    let tdef = o.get_n(crate::n!("Target"));
    let tpos = tdef.get(crate::n!("Position"));
    let tv = player.bound_vec(o, "Target.Position", (vnum(&tpos, crate::n!("X"), 0.0), vnum(&tpos, crate::n!("Y"), 0.0), vnum(&tpos, crate::n!("Z"), 0.0)));
    let on_target = slot_place.is_some() || stand_in.is_some() || goal_actor.as_ref().and_then(|v| v.as_obj()).is_some_and(|g| is_actor(g) && (at_self || !Rc::ptr_eq(g, &unit)));
    // a followed actor's offset is the Position alone, its PositionSpace is not asked, and the moving step turns it with the
    // target. Only a place that is not followed is composed by the space. CD_Teemo19_StarRod_Wiggle (space 1, 25 to the side
    // of the zombie that carries it) is a followed one.
    let followed = o.get_n(crate::n!("bFollowTargetActor")).truthy() && goal_actor.as_ref().and_then(|v| v.as_obj()).is_some_and(is_actor);
    let space = if followed { 0 } else { vnum(&tdef, crate::n!("PositionSpace"), 0.0) as i64 };
    let offset = if on_target { (tv.0, tv.1, space) } else { (0.0, 0.0, 0) };
    let goal = target_offset(w, stand_in.as_ref().or(goal_actor.as_ref()), goal, offset);
    let mode = bound_mode(w, player, o, soft(w, &o.get_n(crate::n!("Mode"))).as_obj().cloned(), "Mode.");
    let mut height = 0.0;
    let kind = match mode.as_ref().map_or("", |md| md.cls.as_str()) {
        "TFTFixedTimeMovement" => GlideKind::Timed,
        "TFTFixedTimeWithHeightMovement" => GlideKind::TimedHeight,
        "TFTFixedSpeedMovement" => GlideKind::Speed,
        "TFTFixedSpeedWithHeightMovement" => GlideKind::SpeedHeight,
        "TFTFixedTimeKnockupMovement" => GlideKind::Knockup,
        "TFTTeleportMovement" => GlideKind::Teleport,
        "TFTFixedTimeSplineMovement" | "TFTRuntimeFloatTimeSplineMovement" => GlideKind::Curve,
        "TFTFixedTimeOrbitalMovement" => GlideKind::Orbit,
        "TFTOrbitalMovement" => GlideKind::FreeOrbit,
        "TFTAttachedMovement" => GlideKind::Attached,
        "TFTAcceleratingMovement" => GlideKind::Accel,
        "TFTAcceleratingWithHeightMovement" => GlideKind::AccelHeight,
        "TFTFaceCameraMovement" => GlideKind::Camera,
        "TFTFixedTimeOffsetRotationMovement" => GlideKind::Offset,
        _ => GlideKind::Line,
    };
    let circle = mode.as_ref().filter(|_| matches!(kind, GlideKind::Orbit | GlideKind::FreeOrbit)).map(|md| Value::Obj(md.clone()));
    let curve = mode.as_ref().filter(|_| kind == GlideKind::Curve).map(MoveCurve::of);
    if let Some(md) = &mode {
        if [
            "TFTFaceTargetMovement",
            "TFTScreenToWorldSpaceMovement",
            // (it writes the scale layer alone, and a unit's root keeps scale 1: chrono.rs)
            "TFTSetScaleMovement",
        ]
        .contains(&md.cls.as_str())
        {
            return;
        }
        if kind == GlideKind::Attached && !(o.get_n(crate::n!("bFollowTargetActor")).truthy() && goal_actor.as_ref().and_then(|v| v.as_obj()).is_some_and(|g| is_actor(g) && !Rc::ptr_eq(g, &unit))) {
            return;
        }
        if matches!(kind, GlideKind::Knockup | GlideKind::TimedHeight | GlideKind::SpeedHeight | GlideKind::AccelHeight) {
            // the place is the 3-D lerp from the start to the end at t = (now - StartTime) / (EndTime - StartTime) clamped
            // to 0..1, and Z gets H - 4 H (t - 0.5)^2 (H the float Height; 0 at t >= 1): the same arc for the fixed-speed
            // and the fixed-time mode. The height counts: a unit in its leap (CD_Smeech19_Leap, Height 100) tilts up a laser
            // aimed at it.
            height = vnum(&Value::Obj(md.clone()), crate::n!("Height"), 0.0);
        }
    }
    let pos = act!(ue).pos.get();
    let goal = if kind == GlideKind::Knockup { pos } else { goal };
    // the heights of its start (the unit's lift) and of its target point; a speed-based move's time is its 3-D way's
    let zb0 = match goal_actor.as_ref().filter(|v| v.as_obj().is_some_and(|g| slot_place.is_some() || is_actor(g) && (at_self || !Rc::ptr_eq(g, &unit)))) {
        Some(v) => lift_of(v),
        // the timeline's own place (its TFTChronoActor, at the height it was given)
        None if r != 1 && player.location.get().is_some() => player.place_height(),
        None if r == 1 && player.source_location.get().is_some() => player.source_z.get().map_or(0.0, |z| z - crate::natives_board::BOARD_Z),
        None => stand_in.as_ref().map_or(0.0, lift_of),
    } + tv.2;
    let za0 = act!(ue).pos_z.get();
    let climb = if mode.as_ref().is_some_and(|md| ["TFTFixedSpeedMovement", "TFTFixedSpeedWithHeightMovement", "TFTAcceleratingMovement", "TFTAcceleratingWithHeightMovement"].contains(&md.cls.as_str())) { zb0 - za0 } else { 0.0 };
    // (a teleport's request carries its part's time like any other, though one that keeps its place is there in its first
    // update; its turn's weight is taken from that time)
    let seconds = if kind == GlideKind::Teleport { window } else { travel_time(mode.as_ref(), way3(goal.0 - pos.0, goal.1 - pos.1, climb), window) };
    let event = if o.get_n(crate::n!("bTriggerEventOnMovementComplete")).truthy() {
        match o.get_n(crate::n!("MovementCompleteEventName")) {
            Value::Str(s) if !s.as_str().is_empty() && s.as_str() != "None" => Some(s),
            _ => None,
        }
    } else {
        None
    };
    let pl = Rc::downgrade(player);
    let arrived = Rc::new(Cell::new(false));
    let arrived_here = arrived.clone();
    // the part's end handler, while the part's handle is valid: the gate is released and MovementCompleteEventName is
    // broadcast as the start of an event. No playing test: a move cancelled at the timeline's stop tells it too, the handle
    // being cleared only after the cancel's in-call update.
    let done: Rc<dyn Fn(&World)> = Rc::new(move |w: &World| {
        arrived_here.set(true);
        if let (Some(e), Some(p)) = (event, pl.upgrade()) {
            if let Some(f) = &p.on_begin {
                f(w, e);
            }
        }
    });
    // the move request is given the target actor only when the part has bFollowTargetActor, and the move reads that actor's
    // place in every update; else the place found at the request. The part's target-changed handler, run when its timeline's
    // reference changes (TFTAbilityTask_PlayChrono::SetTargetActor), acts when the changed reference is the part's Target
    // reference and the part has bCanChangeTargets and its move runs: with bFollowTargetActor the move is given the new
    // actor, else its target place is found again from the new reference. The fixed-time mode blends from the start place to
    // the target place by the elapsed share of its time. Briar's CD_Briar19_CastAnim_Short "Land" slide (both flags on)
    // starts toward the hex slot of the unit she hit and is turned to her new empty hex by the "SlideBack" event's
    // SetTargetActor in the same tick.
    let follows = o.get_n(crate::n!("bFollowTargetActor")).truthy();
    // (the moved unit itself too: whoever the reference is, its root is read each update)
    let followed = goal_actor.clone().filter(|v| follows && place_of(v).is_some() && (at_self || !v.as_obj().is_some_and(|g| Rc::ptr_eq(g, &unit))));
    let prio = vnum(&Value::Obj(o.clone()), crate::n!("Priority"), 0.0) as u8;
    let easing = vnum(&Value::Obj(o.clone()), crate::n!("Easing"), 0.0) as u8;
    let persist = o.get_n(crate::n!("bPersistLocation")).truthy();
    // (the event names the actor it follows, a unit knocked up over its own place too: Jinx's hops, Braum's knock-up)
    let named = goal_actor.as_ref().filter(|v| follows && place_of(v).is_some());
    let follow_key = if crate::events::enabled() { named.and_then(|v| v.as_obj()).and_then(actor).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default() } else { String::new() };
    // the part's request takes StartTime = (float)the clock - (float)the part's age past its PlayTime, a float, and EndTime
    // = StartTime + Duration.
    // The move writes its rotation under the mode's bRotationFollowsVelocity; without it the start rotation stays. The
    // with-height modes: the velocity (target - start) x (1 / Duration) (a Duration of 1e-4 or less leaves the zero vector)
    // with its arc's Z: the yaw of the whole way, the same every update (turn_kind 3), so no rounding of a place on the way
    // gets into it: a leap's last bits decide who stands in front at a right angle.
    // The other modes: fixed time: the end point less the last update's place; fixed speed: less the new place, not within
    // 1e-4; accelerating: start to end; splines: the tangent. A mode that writes none leaves the layer's identity, yaw 0; a
    // teleport writes it.
    let follows_velocity = match mode.as_ref().map(|md| md.get_n(crate::n!("bRotationFollowsVelocity"))) {
        Some(Value::Bool(b)) => b,
        _ => mode.is_some(),
    };
    let turn_kind = match (follows_velocity, mode.as_ref().map(|md| md.cls.as_str().to_string())) {
        _ if kind == GlideKind::Camera => 7,
        _ if kind == GlideKind::Offset => 8,
        (false, _) | (_, None) => 0u8,
        // a knock-up writes no rotation, a teleport none along a way
        (_, Some(_)) if matches!(kind, GlideKind::Knockup | GlideKind::Teleport) => 0,
        (_, Some(_)) if matches!(kind, GlideKind::Orbit | GlideKind::FreeOrbit) => 4,
        (_, Some(_)) if kind == GlideKind::Attached => if mode.as_ref().is_some_and(|m| m.get_n(crate::n!("bRotationMatchesTarget")).truthy()) { 5 } else { 0 },
        (true, Some(_)) if kind == GlideKind::Curve => 4,
        (true, Some(c)) if c == "TFTFixedTimeMovement" => 1,
        (true, Some(c)) if c == "TFTFixedTimeWithHeightMovement" || c == "TFTFixedSpeedWithHeightMovement" => 3,
        (true, Some(_)) if kind == GlideKind::AccelHeight => 6,
        (true, Some(_)) if kind == GlideKind::Accel => 9,
        (true, Some(_)) => 2,
    };
    let start = ((w.now.get() as f32) - age) as f64;
    // FC_GLIDE=UNIT (stderr, a diagnostic): each timeline move request of that unit: the clock, the part's age, the float
    // StartTime and the way's seconds
    if std::env::var("FC_GLIDE").ok().is_some_and(|k| act!(ue).key.as_str().contains(k.as_str())) {
        eprintln!("GLIDE now {:.9} age {:.9} start {:.9} seconds {:.9} from ({:.3}, {:.3}) to ({:.3}, {:.3}) part {}", w.now.get(), age, start, seconds, pos.0, pos.1, goal.0, goal.1, o.name.as_str());
    }
    // TFTFixedSpeedMovement and TFTFixedSpeedWithHeightMovement (Smeech's leap, Lee Sin's Shattered Core) work out their end
    // at the start of every update: EndTime = StartTime + |Target - Start| / MoveSpeed (a float); the time-based modes do
    // not.
    let fixed_speed = match mode.as_ref() {
        Some(md) if matches!(kind, GlideKind::Speed | GlideKind::SpeedHeight) => vnum(&Value::Obj(md.clone()), crate::n!("MoveSpeed"), 0.0) as f32 as f64,
        _ => 0.0,
    };
    // the teleport puts the unit on its target place at once and arrives only when the move persists (bPersistLocation). A
    // part that does not persist keeps its move at the target until the part's stop cancels it, and the cancel tells
    // MovementCompleteEventName then (Pyke's CD_Pyke19_Execute: his EndMovement resets his place). Its request has its
    // part's time less the BlendOut like any other, and from its end on the layer weighs nothing (Glide::weight): Yasuo's
    // victims (CD_Yasuo19_UltKnockup, BlendOut 0.05) come down as his "Slam" begins, 0.05 s before the part stops.
    let held_teleport = !persist && mode.as_ref().is_some_and(|md| md.cls.as_str() == "TFTTeleportMovement");
    let pos = if held_teleport { goal } else { pos };
    let za0 = if held_teleport { zb0 } else { za0 };
    let accel = mode.as_ref().filter(|_| matches!(kind, GlideKind::Accel | GlideKind::AccelHeight)).map_or((0.0, 0.0, 0.0), |md| line_speeds(&Value::Obj(md.clone())));
    let rotation = || act!(ue).tilt.get().unwrap_or_else(|| crate::capsule::of(act!(ue).forward.get().1.atan2(act!(ue).forward.get().0), 0.0));
    let turned = mode.as_ref().filter(|_| kind == GlideKind::Offset).map(|md| {
        let by = md.get_n(crate::n!("LocalRotationOffset"));
        let angle = |k: Name| vnum(&by, k, 0.0).to_radians();
        (rotation(), crate::capsule::mul(rotation(), crate::capsule::rotator(angle(crate::n!("Pitch")), angle(crate::n!("Yaw")), angle(crate::n!("Roll")))))
    });
    let at_place = slot_place.is_none() && goal_actor.as_ref().and_then(|v| v.as_obj()).filter(|g| is_actor(g) && !Rc::ptr_eq(g, &unit)).is_none() && player.location.get().is_some();
    let g = Rc::new(Glide { unit: unit.clone(), at_place, recorded: Cell::new(false), places, turned, prio, easing, kind, curve, circle, circle_fwd: Cell::new(None), dir: Cell::new((1.0, 0.0)), dir_z: Cell::new(0.0), height, persist, walk: false, blend_in: vnum(&Value::Obj(o.clone()), crate::n!("BlendIn"), 0.0) as f32 as f64, player: Rc::downgrade(player), a: Cell::new(pos), b: Cell::new(goal), follow: RefCell::new(followed), t0: Cell::new(start), t1: Cell::new(start + pmax(seconds, 0.0)), speed: fixed_speed, accel, ticking: Cell::new(true), cancelled: Cell::new(false), done: Some(done), rot: Cell::new(0), blend_out: vnum(&Value::Obj(o.clone()), crate::n!("BlendOut"), 0.0), fading: Cell::new(false), spring_k: vnum(&Value::Obj(o.clone()), crate::n!("SpringStiffness"), 0.0) as f32, spring: Cell::new(([pos.0, pos.1, za0], [0.0; 3])), upd: Cell::new(None), turn_kind, last: Cell::new(None), offset, za: Cell::new(za0), zb: Cell::new(zb0), zoff: tv.2, retargeted: Cell::new(false), out_xy: Cell::new(pos), out_z: Cell::new(za0) });
    if r == 2 && o.get_n(crate::n!("bCanChangeTargets")).truthy() {
        let gw = Rc::downgrade(&g);
        // the handler makes a NEW move request through the part's handle (without bFollowTargetActor: the target place found
        // again; with it: the new actor) whose StartTime and Duration are the old move's.
        // It runs at the timeline's next update and only while the part plays (chrono::Player::tell_target); it acts while
        // the part's handle holds a move that is still there: one running, or one arrived that persists its location and is
        // not cancelled.
        player.retarget.borrow_mut().push((m.clone(), Rc::new(move |w: &World, t: &Value| {
            let Some(g) = gw.upgrade() else { return };
            if g.cancelled.get() || !(g.ticking.get() || g.persist) {
                return;
            }
            let Some(e) = actor(&g.unit) else { return };
            let u = act!(e);
            let before = crate::world::Transform::of(&g.unit);
            // the timeline's TFTChronoActor moved (Player::tell_location); only a move aimed at it asks again
            let relocating = g.player.upgrade().map_or(false, |p| p.relocating.get());
            let moved_place = if relocating {
                if !at_place {
                    return;
                }
                g.player.upgrade().and_then(|p| p.location.get())
            } else {
                None
            };
            let follow_key = if let Some(p) = moved_place {
                g.b.set(p);
                g.zb.set(g.player.upgrade().map_or(0.0, |p| p.place_height()) + g.zoff);
                String::new()
            } else if follows {
                *g.follow.borrow_mut() = Some(t.clone()).filter(|v| place_of(v).is_some());
                if let Some(p) = place_of(t) {
                    let (at, up) = target_point3(w, t, (p, lift_of(t)), g.offset, g.zoff);
                    g.b.set(at);
                    g.zb.set(up);
                }
                t.as_obj().and_then(actor).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default()
            } else {
                if let Some(p) = place_of(t) {
                    let (at, up) = target_point3(w, t, (p, lift_of(t)), g.offset, g.zoff);
                    g.b.set(at);
                    g.zb.set(up);
                }
                String::new()
            };
            crate::events::emit(|| crate::events::Ev::new(w.now.get(), u.key.as_str(), crate::events::MOVE, &g.prio.to_string(), 0.0, 0.0, &follow_key));
            // a copy of the live move takes the new end point, its mode's retarget re-bases it (Glide::rebase), the copy is
            // updated once (a move still under way: an arrival it reports is the dropped one) and asked as a new move with
            // the old handle, updated and evaluated in the call; the old move's end is not told. So the unit goes on from
            // where it is to the new end with no jump, covering the way left in the time left, and a hop keeps one arc. A
            // moved TFTChronoActor (SetTargetLocation) takes the same path.
            g.rebase(w.now.get());
            newest(w, u, &g);
            if g.ticking.get() {
                g.update(w);
            } else {
                // (the copy has only the sides the arrived move kept: its turn's layer goes with the old one)
                if !u.rot_layers.borrow().iter().any(|x| x.id == g.rot.get() && x.persist) {
                    crate::world::cancel_rotation(u, w.now.get(), g.rot.replace(0), true);
                }
                g.ticking.set(true);
                w.ensure_ticker(g.clone());
            }
            // the request made anew takes over the persisting of the place alone, not that of the turn
            for x in u.rot_layers.borrow_mut().iter_mut().filter(|x| x.id == g.rot.get()) {
                x.persist = false;
            }
            g.last.set(None);
            g.upd.set(None);
            let a = g.a.get();
            g.spring.set(([a.0, a.1, g.za.get()], [0.0; 3]));
            g.circle_fwd.set(None);
            g.in_call(w, before);
            // the request lets the handle's old move go last, and that cancel updates and evaluates every move once more,
            // the new one too: a move whose time was over when it was re-aimed has its first arrival dropped in the update
            // before and arrives in this one, still in the call (Braum lands, his target has changed, and the leap sent to
            // the place where he stands slams at once)
            if g.ticking.get() {
                g.in_call(w, crate::world::Transform::of(&g.unit));
            }
        })));
    }
    {
        // the part's move cancel (Player::moves): at the part's stop unless it persists, at the timeline's stop always. A
        // move not arrived gets its "cancelled" event, handed on in the evaluate as not completed once the place is
        // evaluated with the layers left (a held grid move shows: reveal_pending). The part's handler hears it as it would
        // an arrival (its event too: `done` above).
        let gc = Rc::downgrade(&g);
        // the part's handle now holds this move's actor (cleared by the part's cancel below)
        let hid = {
            let mut hs = player.move_handles.borrow_mut();
            let id = MOVE_HANDLE_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            hs.insert(hkey, (unit.clone(), id));
            id
        };
        player.moves.borrow_mut().push((
            m.clone(),
            Rc::new(move |w: &World, whole: bool| {
                let Some(g) = gc.upgrade() else { return };
                if !whole && g.persist {
                    return;
                }
                // the cancel by the handle, then the handle cleared
                if let Some(p) = g.player.upgrade() {
                    let mut hs = p.move_handles.borrow_mut();
                    if hs.get(&hkey).is_some_and(|(_, i)| *i == hid) {
                        hs.remove(&hkey);
                    }
                }
                if g.cancelled.get() {
                    return;
                }
                let before = crate::world::Transform::of(&g.unit);
                g.cancelled.set(true);
                if g.rot.get() == 0 {
                    crate::world::turns_in_call(w, &g.unit);
                } else {
                    if let Some(e) = actor(&g.unit) {
                        // (always at once, a BlendOut or not)
                        crate::world::cancel_rotation(act!(e), w.now.get(), g.rot.get(), true);
                        crate::world::frame_rotation_identity(act!(e), w.now.get());
                    }
                }
                g.fading.set(false);
                let on_its_way = g.ticking.replace(false);
                eval_location_layers(w, &g.unit);
                if on_its_way {
                    g.queue_done(w);
                }
                w.unit_evaluated(&g.unit, before);
                others_in_call(w, &g.unit, None);
                // the evaluate writes the root, with its touches, and hands out the moves' events after that: the end event
                // of a move cancelled on its way finds the unit where the layers below have it. When Briar's timeline is
                // over a hair before her slide, she is back for a moment on the hex she landed on, where a flight can meet
                // her, and then "AtNewHex" puts her on her new one.
                // (no arrival in the event stream: a cancel is none)
                tell_move_events(w, &g.unit);
            }),
        ));
    }
    // the event stream: the part's move request (Priority the part's, its target actor only with bFollowTargetActor); its
    // arrival when the glide ends (Glide::tick)
    crate::events::emit(|| crate::events::Ev::new(w.now.get(), act!(ue).key.as_str(), crate::events::MOVE, &prio.to_string(), 0.0, 0.0, &follow_key));
    if places && !has_live_glide(w, &unit) {
        w.part::<LocLayers>("location layers").1.borrow_mut().insert(unit.name, act!(ue).rest.get().unwrap_or((act!(ue).pos.get(), act!(ue).pos_z.get())));
    }
    w.part::<LocLayers>("location layers").0.borrow_mut().push(g.clone());
    if places && g.persist {
        act!(ue).loc_live.set(true); // a persisting location layer stays in the store until cancelled
    }
    // the request ends with the component's update and its evaluate (the actor's transform written in the call, its
    // capsule's overlaps with it), so the move's first place is written at its request: (clock - StartTime) / Duration of
    // its way, the float StartTime above making that a hair past the start, or none when the float rounded up (the share is
    // clamped at 0). That hair counts: a missile following the unit reads a longer curve. A move already over at its request
    // (Duration 0, or a start far enough back) arrives in that same update: its completed event goes to the part's handler
    // in the call's evaluate (True Damage Akali's zero-length dashes arrive in their own frame).
    // A part with bAffectsRotation turns its unit too: the move's rotation layer, at the part's Priority, BlendIn and
    // BlendOut, persisting by bPersistRotation, written by the mode's update (Glide::turn) from the request's own update on.
    let before = crate::world::Transform::of(&unit);
    if o.get_n(crate::n!("bAffectsRotation")).truthy() {
        let ov = Value::Obj(o.clone());
        let r = crate::world::RotRequest { prio, mode: crate::world::RotMode::Glide { stays: g.persist }, to: 0.0, turn: 0.0, dur: (g.t1.get() - g.t0.get()).max(0.0), blend_in: vnum(&ov, crate::n!("BlendIn"), 0.0), blend_out: g.blend_out, persist: o.get_n(crate::n!("bPersistRotation")).truthy(), part: None, track: None };
        // (its StartTime is the request's float one, as its place's)
        let id = crate::world::add_rotation_from(act!(ue), w.now.get(), start, r);
        g.rot.set(id);
    }
    // the move request registers the unit's movement component with the movement handler (World::move_register)
    w.move_register(act!(ue).key);
    w.add_ticker(g.clone());
    // the phase waits for the body (chrono::Player::held)
    if o.get_n(crate::n!("bGatePhaseOnMovementComplete")).truthy() {
        if let Value::Str(gated) = o.get_n(crate::n!("GatedPhase")) {
            if !gated.as_str().is_empty() && gated.as_str() != "None" {
                player.gates.borrow_mut().push((gated, arrived));
            }
        }
    }
    g.in_call(w, before);
}

/// What a flight in the air is sent to anew: an actor, its timeline's own place, or nobody (it flies on to where it was going).
#[derive(Clone, Copy)]
enum Aim<'a> {
    At(&'a ObjRef),
    Place,
    Nobody,
}

impl<'a> Aim<'a> {
    fn actor(self) -> Option<&'a ObjRef> {
        if let Aim::At(o) = self { Some(o) } else { None }
    }
}

pub struct SpawnProjectile {
    base: TaskBase,
    data: Value,
    pdata: Option<ObjRef>,
    projectile: RefCell<Option<(ObjRef, Rc<ProjectileN>)>>,
}
impl ExtObj for SpawnProjectile {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "SpawnProjectile"
    }
    fn as_task(self: Rc<Self>) -> Option<Rc<dyn Task>> {
        Some(self)
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        t.value(&self.data);
        if let Some((x, p)) = self.projectile.borrow().as_ref() {
            t.obj(x);
            let part: ExtRef = p.clone();
            t.ext(&part);
        }
    }
}
impl Task for SpawnProjectile {
    fn base(&self) -> &TaskBase {
        &self.base
    }
}

/// A world place's height above the board.
pub(crate) fn above_board(v: &Value) -> f64 {
    getf(v, "Z", crate::natives_board::BOARD_Z) - crate::natives_board::BOARD_Z
}

/// An offset a FireAt call gives, or, for none or the zero vector, the projectile's data asset's.
fn offset_or(p: &ProjectileN, given: &Value, of_data: Name) -> [f64; 3] {
    let v3 = |v: &Value| [getf(v, "X", 0.0), getf(v, "Y", 0.0), getf(v, "Z", 0.0)];
    let o = if matches!(given, Value::Struct(_)) { v3(given) } else { [0.0; 3] };
    if o != [0.0; 3] { o } else { p.pdata.as_ref().map_or([0.0; 3], |d| v3(&d.get_n(of_data))) }
}

fn loc_of(v: &Value) -> Option<(f64, f64)> {
    match v {
        Value::Struct(s) if s.borrow().contains_key(&n!("X")) => Some((getf(v, "X", 0.0), getf(v, "Y", 0.0))),
        _ => None,
    }
}

// ---------------------------------------------------------------- registration
pub fn register(w: &mut World) {
    // a context object that is none or garbage answers none, and what a script then asks of none is skipped. GA_AutoAttack's
    // Unlock tells Combat.Event.Unlock first: when that ends the attack (Graves dashes: GE_UnitStopAttackingMovingCasting),
    // the ability made for that one run is garbage and its TickActor never comes.
    reg(w, &["TFTWorldSubsystem::GetSubsystemByClass"], |w, _, a| match (arg(a, 0), arg(a, 1).class_name()) {
        (Value::Obj(o), Some(c)) if !o.is_garbage() => Value::Obj(w.subsystem(c)),
        _ => Value::None,
    });
    reg(
        w,
        &[
            "SubsystemBlueprintLibrary::GetWorldSubsystem",
            "SubsystemBlueprintLibrary::GetGameInstanceSubsystem",
            "SubsystemBlueprintLibrary::GetEngineSubsystem",
        ],
        |w, _, a| match arg(a, 1).class_name() {
            Some(c) => Value::Obj(w.subsystem(c)),
            None => Value::None,
        },
    );
    // The player's own subsystem (no Player: none; else the player's instance of the class: natives_shop::player_sub). A
    // Player without a known army (a fight set up without its players) gets the active army's, else the world's one object.
    fn player_subsystem(w: &World, player: &Value, cls: crate::value::Name) -> Value {
        let Value::Obj(p) = player else { return Value::None };
        match crate::natives_shop::army_from_obj(w, p).or_else(|| crate::natives_shop::active_army(w)) {
            Some(army) => Value::Obj(crate::natives_shop::player_sub(w, &army, cls)),
            None => Value::Obj(w.subsystem(cls)),
        }
    }
    reg(w, &["TFTPlayerSubsystem::GetSubsystemByClass"], |w, _, a| match arg(a, 1).class_name() {
        Some(c) => player_subsystem(w, &arg(a, 0), c),
        None => Value::None,
    });
    reg(w, &["TFTLootSubsystem::GetLootSubsystem"], |w, _, a| player_subsystem(w, &arg(a, 0), crate::n!("TFTLootSubsystem")));
    // Unreal's DataTable library (UDataTableFunctionLibrary): GetDataTableRowNames(Table, OutRowNames) writes the table's
    // row names in its RowMap's order (none for no table); GetDataTableRowFromName(Table, RowName, OutRow) -> found: the row
    // copied into OutRow when the table has it. The rows are the image's "@rows". Callers: Greenfather's hexes and Ivern's
    // face (DT_Greenfather18_*), Preppers' item stacks (DT_18_PreppersItemStacks).
    reg(w, &["DataTableFunctionLibrary::GetDataTableRowNames"], |_, _, a| {
        let names: Vec<Value> = match arg(a, 0) {
            Value::Obj(t) => match t.get_n(crate::n!("@rows")) {
                Value::Struct(rows) => rows.borrow().keys().map(|k| Value::Str(*k)).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        out(a, 1, Value::new_list(names));
        Value::None
    });
    reg(w, &["DataTableFunctionLibrary::GetDataTableRowFromName"], |_, _, a| {
        let row = match arg(a, 0) {
            Value::Obj(t) => t.get_n(crate::n!("@rows")).get(crate::value::Name::new(&text(&arg(a, 1)))),
            _ => Value::None,
        };
        if matches!(row, Value::None) {
            return b(false);
        }
        out(a, 2, crate::value::copy_value(&row));
        b(true)
    });
    reg(w, &["DataTableFunctionLibrary::EvaluateCurveTableRow"], |w, _, a| {
        let table = arg(a, 0);
        let v = match &table {
            Value::Obj(o) => o.path.and_then(|p| w.image.curve(p, &text(&arg(a, 1)), arg(a, 2).f())),
            Value::Str(p) => w.image.curve(*p, &text(&arg(a, 1)), arg(a, 2).f()),
            _ => None,
        };
        // OutXY is written only when the row is found
        out(a, 3, int(if v.is_some() { 0 } else { 1 }));
        if let Some(x) = v {
            out(a, 4, fl(f32r(x)));
        }
        Value::None
    });
    // EvaluateCurveTableAtAbilityLevel(Ability, CurveTableRowHandle, OutResult, OutXY, OutXYRounded, OutXYTruncated,
    // ContextString): the four outputs are written, nothing is returned
    reg(w, &["TFTAbilitySubsystem::EvaluateCurveTableAtAbilityLevel"], |w, _, a| {
        let level = arg(a, 0).as_obj().and_then(ability_of).map_or(1, |x| x.spec.level.get()) as f64;
        let handle = match arg(a, 1) {
            v @ Value::Struct(_) => v,
            _ => Value::None,
        };
        let tpath = match handle.get(crate::n!("CurveTable")) {
            Value::Obj(o) => o.path,
            Value::Str(s) => Some(s),
            _ => None,
        };
        let v = tpath.and_then(|p| w.image.curve(p, &text(&handle.get(crate::n!("RowName"))), level));
        out(a, 2, int(if v.is_some() { 0 } else { 1 }));
        if let Some(x) = v {
            out(a, 3, fl(f32r(x)));
        }
        let xy = match a.get(3) {
            Some(Value::Place(p)) => p.get().num().unwrap_or(0.0),
            _ => v.map(f32r).unwrap_or(0.0),
        };
        out(a, 4, int(round_to_int(xy)));
        out(a, 5, int(int32_of(xy)));
        Value::None
    });
    // FindTierRangeInCurveTableForValue(CurveTableRowHandle, Value, OutTier, OutTierValue, OutNextTier, OutNextTierValue,
    // bIsBelowFirstRange, bIsAboveLastRange) -> found: the row's keys (time = tier, value = threshold) sorted by time; the
    // last key whose threshold is at or under Value gives (tier, threshold) and the key after it the next pair; under the
    // first threshold: its value Value itself, next the first key, below; at or past the last key (or a row of one key): the
    // last key, above; no keys: zeros, above. No row: false, nothing written.
    reg(w, &["TFTAbilitySubsystem::FindTierRangeInCurveTableForValue"], |w, _, a| {
        let handle = match arg(a, 0) {
            v @ Value::Struct(_) => v,
            _ => return b(false),
        };
        let tpath = match handle.get(crate::n!("CurveTable")) {
            Value::Obj(o) => o.path,
            Value::Str(s) => Some(s),
            _ => None,
        };
        let row = text(&handle.get(crate::n!("RowName")));
        let Some(r) = tpath.and_then(|p| w.image.curves.get(&p)).and_then(|t| t.get(row.as_str())) else { return b(false) };
        let mut keys: Vec<(f32, f32)> = r
            .get("keys")
            .and_then(|k| k.as_array())
            .map(|ks| ks.iter().filter_map(|k| Some((k[0].as_f64()? as f32, k[1].as_f64()? as f32))).collect())
            .unwrap_or_default();
        keys.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
        let v = arg(a, 1).f() as f32;
        let put = |tier: f32, tv: f32, next: f32, nv: f32, below: bool, above: bool| {
            out(a, 2, fl(tier as f64));
            out(a, 3, fl(tv as f64));
            out(a, 4, fl(next as f64));
            out(a, 5, fl(nv as f64));
            out(a, 6, b(below));
            out(a, 7, b(above));
        };
        // past the last key (or no keys) the next tier is (float)(int)(tier + 1.0) and the next value Value + 1.0; under the
        // first threshold the tier is (float)(int)(t0 - 1.0).
        if keys.is_empty() {
            put(0.0, 0.0, (0.0f32 + 1.0).trunc(), v + 1.0, false, true);
        } else if keys[0].1 > v {
            put((keys[0].0 - 1.0).trunc(), v, keys[0].0, keys[0].1, true, false);
        } else {
            // the walk stops at the first key over Value (key 0 is at or under it here)
            let i = keys.iter().position(|k| k.1 > v).map_or(keys.len() - 1, |j| j - 1);
            if i + 1 < keys.len() {
                put(keys[i].0, keys[i].1, keys[i + 1].0, keys[i + 1].1, false, false);
            } else {
                put(keys[i].0, keys[i].1, (keys[i].0 + 1.0).trunc(), v + 1.0, false, true);
            }
        }
        b(true)
    });
    reg(w, &["TFTCombatBlueprintLibrary::IsWithinAttackableRange"], |w, _, a| match (arg(a, 0).as_obj(), arg(a, 1).as_obj()) {
        (Some(x), Some(y)) if is_actor(x) && is_actor(y) => b(in_reach(w, x, Some(y))),
        _ => b(false),
    });
    reg(w, &["TFTTargetSubsystem::SetSavedActorTargetWithRules"], |w, _, a| {
        if let Some(u) = arg(a, 0).as_obj().filter(|u| is_actor(u)) {
            pick_target(w, u, opt(a, 3, b(true)).truthy());
            let e = actor(u).unwrap();
            let (k, t) = (act!(e).key, act!(e).target().and_then(|t| actor(&t).map(|x| act!(x).key)));
            w.emit("target", || serde_json::json!({"unit": k.as_str(), "target": t.map(|x| x.as_str())}));
        }
        Value::None
    });
    reg(w, &["TFTTargetSubsystem::GetSavedTargetForActor"], |_, _, a| match arg(a, 0).as_obj().and_then(actor) {
        Some(e) => act!(e).target().map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    });
    reg(w, &["TFTTargetingComponent::GetCurrentCharacterTarget"], |_, c, _| {
        let u = c.obj.as_ref().and_then(|o| o.outer()).filter(is_actor);
        let e = u.as_ref().and_then(actor);
        let node = e.as_ref().and_then(|e| act!(e).next_node.get());
        st(&[
            ("TargetActor", e.as_ref().and_then(|e| act!(e).target()).map(Value::Obj).unwrap_or(Value::None)),
            ("NextNodeToTarget", coord_struct(node)),
            ("PathDistance", int(e.as_ref().map_or(-1, |e| act!(e).path_distance.get()))),
            ("RoundIndex", int(0)),
        ])
    });
    // TFTMovementLibrary::MoveSpeed(Actor, Location, Speed, bAffectsRotation) -> bool (start_walk): the Location's Z is the
    // world's (the script gives 0: the board stands at BOARD_Z)
    reg(w, &["TFTMovementLibrary::MoveSpeed", "TFTMovementSubsystem::MoveSpeed"], |w, _, a| {
        let Some(u) = arg(a, 0).as_obj().filter(|u| is_actor(u)).cloned() else { return b(false) };
        let l = arg(a, 1);
        let at = |k: Name| vnum(&l, k, 0.0);
        b(start_walk(w, &u, (at(n!("X")), at(n!("Y"))), at(n!("Z")) - crate::natives_board::BOARD_Z, arg(a, 2).f(), arg(a, 3).truthy()))
    });
    reg(w, &["TFTTargetSubsystem::IsSavedPathingInfoValid"], |w, _, a| {
        let Some(u) = arg(a, 0).as_obj().filter(|u| is_actor(u)).cloned() else { return b(false) };
        let e = actor(&u).unwrap();
        let x = act!(e);
        let (Some(target), Some(board)) = (x.target(), x.board()) else { return b(false) };
        // an asker without a hex: the search finds no slot of its own and answers no way, and only a shorter way with
        // another first step makes the saved one invalid
        let Some(coord) = x.coord.get() else { return b(actor(&target).is_some_and(|t| !act!(t).dead() && act!(t).coord.get().is_some())) };
        let Some(tcoord) = actor(&target).and_then(|t| act!(t).coord.get()) else { return b(false) };
        let mut goal_coord = tcoord;
        if u.props().get(&n!("@by_rules")).map_or(false, |v| v.truthy()) {
            let (named, _) = name_target(w, &u);
            if let Some(nc) = named.as_ref().and_then(actor).and_then(|e| act!(e).coord.get()) {
                goal_coord = nc;
            }
        }
        let grid = &w.grid;
        let blocked = blocked_of(&board, &u);
        let most = grid.slot_size * hexdist((0, 0), (grid.rows, grid.cols)) as f64;
        let mut radius = pmin(grid.reach(x.asc.value(n!("AttackRange"))), most);
        let (mut fresh, mut first) = (-1i64, None);
        while radius <= most {
            let (d, steps) = find_path(grid, &blocked, coord, goal_coord, radius);
            fresh = d;
            if let Some(s) = steps.first() {
                first = Some(*s);
                break;
            }
            radius += grid.slot_size;
        }
        b(!(0 <= fresh && fresh < x.path_distance.get() && first != x.next_node.get()))
    });
    reg(w, &["TFTTargetSubsystem::GetNextSavedPathNodeForActor"], |_, _, a| match arg(a, 0).as_obj().and_then(actor) {
        Some(e) if act!(e).next_node.get().is_some() => coord_struct(act!(e).next_node.get()),
        _ => coord_struct(None),
    });
    // CreateTargetData and CreateTargetDataWithActor: the source and the actor each through the library's validity test
    // (natives_board::td_valid)
    reg(w, &["TFTTargetLibrary::CreateTargetData"], |_, _, a| crate::natives_board::new_td(arg(a, 0)));
    reg(w, &["TFTTargetLibrary::CreateTargetDataWithActor"], |_, _, a| {
        let o = crate::natives_board::new_td(arg(a, 0));
        crate::natives_board::add(&target_data(&o).unwrap(), &[arg(a, 1)]);
        o
    });
    // TFTTargetLibrary::GetFirstActorFromTargetData: the first actor, unchecked.
    reg(w, &["TFTTargetLibrary::GetFirstActorFromTargetData"], |_, _, a| targets_of(&arg(a, 0)).into_iter().next().unwrap_or(Value::None));
    // TFTTargetSubsystem::GetFirstActorFromTargetData: the first actor when it is not garbage and not pooled, else none.
    reg(w, &["TFTTargetSubsystem::GetFirstActorFromTargetData"], |_, _, a| match targets_of(&arg(a, 0)).into_iter().next() {
        Some(Value::Obj(o)) if !matches!(o.props().get(&crate::n!("@destroyed")), Some(Value::Bool(true))) && actor(&o).map_or(true, |e| !act!(e).destroyed.get()) => Value::Obj(o),
        _ => Value::None,
    });
    reg(w, &["TFTTargetLibrary::GetAllActorsFromTargetData"], |_, _, a| Value::new_list(targets_of(&arg(a, 0))));
    reg(w, &["TFTTargetLibrary::GetNumTargets"], |_, _, a| int(targets_of(&arg(a, 0)).len() as i64));
    reg(w, &["TFTTargetLibrary::TargetDataIsEmpty"], |_, _, a| b(targets_of(&arg(a, 0)).is_empty()));
    reg(w, &["TFTTargetLibrary::CreateTargetRule"], |w, _, a| match arg(a, 1).class_name() {
        Some(c) => Value::Obj(w.new_obj(c, crate::n!(""), None)),
        None => Value::None,
    });
    reg(w, &["TFTCombatSubsystem::TickActor"], |w, _, a| {
        // (asks for the actor's ability system and nothing else)
        if let Some(u) = arg(a, 0).as_obj().filter(|u| actor(u).is_some() && crate::asc::asc_of(u).is_some()) {
            crate::world::Board::tick_actor(w, u);
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_MoveToCoord::MoveToCoordFixedSpeed"], |w, _, a| {
        let Some(unit) = arg(a, 1).as_obj().cloned() else { return w.raise("MoveToCoord without a unit") };
        let coord = arg(a, 2);
        let goal = (vnum(&coord, crate::n!("Row"), -1.0) as i32, vnum(&coord, crate::n!("Col"), -1.0) as i32);
        let (o, _) = new_task(w, n!("TFTAbilityTask_MoveToCoord"), &arg(a, 0), |base| MoveToCoord {
            base,
            unit,
            goal,
            speed: arg(a, 3).f(),
            a: Cell::new((0.0, 0.0)),
            b: Cell::new((0.0, 0.0)),
            za: Cell::new(0.0),
            t0: Cell::new(0.0),
            t1: Cell::new(0.0),
            rot: Cell::new(0),
            orphan: Cell::new(false),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForCombatTargetChanged::WaitForCombatTargetChanged"], |w, _, a| {
        let ext = arg(a, 1);
        let unit = match ext.as_obj().filter(|u| is_actor(u)) {
            Some(u) => Some(u.clone()),
            None => arg(a, 0).as_obj().and_then(ability_of).map(|x| x.asc().owner()),
        };
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForCombatTargetChanged"), &arg(a, 0), |base| WaitTargetChanged { base, unit, f: RefCell::new(None) });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_PlayChrono::PlayChronoWithTargetActor"], |w, _, a| {
        play_chrono_task(w, &arg(a, 0), &arg(a, 1), arg(a, 2), arg(a, 3), &opt(a, 4, fl(1.0)), &opt(a, 5, int(0)), false).map_or(Value::None, |t| Value::Obj(t.0))
    });
    reg(w, &["TFTAbilityTask_PlayChrono::PlayChrono"], |w, _, a| {
        play_chrono_task(w, &arg(a, 0), &arg(a, 1), arg(a, 2), Value::None, &opt(a, 3, fl(1.0)), &opt(a, 4, int(0)), false).map_or(Value::None, |t| Value::Obj(t.0))
    });
    for nm in [
        "PlayChronoWithTargetLocation",
        "PlayChronoWithSourceAndTargetLocation",
        "PlayChronoWithSourceLocationAndTargetActor",
        "PlayChronoFixedDuration",
        "PlayChronoWithTargetLocationFixedDuration",
        "PlayChronoWithTargetActorFixedDuration",
    ] {
        w.register_native(&[&format!("TFTAbilityTask_PlayChrono::{nm}")], play_generic);
    }
    reg(w, &["TFTAbilityTask_PlayChrono::SetTargetLocation"], |_, c, a| {
        if let (Some(t), Some(l)) = (chrono_c(c), loc_of(&arg(a, 0))) {
            // the place (and rotation) is stored on the task and on its live instance; the TFTChronoActor moves at the
            // instance's next update (Player::tell_location)
            let z = getf(&arg(a, 0), "Z", crate::natives_board::BOARD_Z);
            t.location.set(Some(l));
            t.location_z.set(Some(z));
            if let Some(p) = t.player.borrow().as_ref() {
                p.new_location.set(Some([l.0, l.1, z]));
            }
        }
        Value::None
    });
    // SeekPhase(Phase, Offset): the request with the time of the call, played by the instance's next update (chrono.rs
    // Player::take_seek). 3-star Dr. Mundo (GA_DrMundo19_3StarSpell_C) sends MainBigBangChrono
    // (CD_DrMundo19_3StarBigRedCircleBang: Default, an endless BriefcaseSpin, Sweep) to "Sweep" at 0 once every coin has
    // arrived; Sweep's events ExecEnemies and Done follow (the briefcase's DropGold is CD_DrMundo19_BriefcaseOpen's).
    reg(w, &["TFTAbilityTask_PlayChrono::SeekPhase"], |w, c, a| {
        if let (Some(t), Value::Str(phase)) = (chrono_c(c), arg(a, 0)) {
            if let Some(p) = t.player.borrow().as_ref() {
                p.request_seek(w, phase, opt(a, 1, fl(0.0)).f() as f32);
            }
        }
        Value::None
    });
    // Visual only: SetTextureParameter (a material parameter of the chrono's actors) and
    // TFTShopWorldSubsystem::GetShopPortrait (a texture): 3-star Twisted Fate's card splash. No gameplay state reads either.
    reg(w, &["TFTAbilityTask_PlayChrono::SetTextureParameter"], |_, _, _| Value::None);
    reg(w, &["TFTShopWorldSubsystem::GetShopPortrait"], |_, _, _| Value::None);
    // TFTRoundSubsystem::GetRemainingTime: max(the current phase's end - the game time, 0), a double. Heavenscale's
    // Ultimatum opens only in the planning with more than TimeLeftInPhaseToOpenUltimatum left
    // (GA_Heavenscale19_UltimatumPassive_C); the 3-star camera (visual).
    reg(w, &["TFTRoundSubsystem::GetRemainingTime"], |w, _, _| Value::Float((w.phase_end.get() - w.now.get()).max(0.0)));
    // TFTRoundSubsystem::EnsureRemainingTime(RemainingTime): the end of the phase under way becomes now + that when it is
    // later, never earlier. 19.2's one caller: the Ultimatum, at the entry of phase 10 when its beast is to eat the player
    // who lost (GA_Heavenscale19_UltimatumPassive_C, 10 s). The match plays phase 10 up to that end (charms_match.rs
    // phase_passes); no script asks in the planning, whose length the match keeps by its data.
    reg(w, &["TFTRoundSubsystem::EnsureRemainingTime"], |w, _, a| {
        w.phase_end.set(w.phase_end.get().max(arg(a, 0).f() + w.now.get()));
        Value::None
    });
    // TFTArenaSubsystem::GetAwayBench(PlayerId): the away bench actor of the arena whose player has the id. Its one caller
    // places Twisted Fate's loot (GetLootLocation, the StartLocation of SpawnAndDistributeLoot), which the engine opens
    // without a place: none.
    reg(w, &["TFTArenaSubsystem::GetAwayBench"], |_, _, _| Value::None);
    // TFTAbilityTask_PlayChrono::GetDuration(ScaleByPlaySpeed, IgnoreLoopingForDuration): the length of the task's
    // definition (Program::lengths), DIVIDED by the running instance's speed with ScaleByPlaySpeed: the time the timeline
    // really takes. An instance that is not found (not yet activated, or gone) has speed 0, and nothing guards the division:
    // infinity.
    reg(w, &["TFTAbilityTask_PlayChrono::GetDuration"], |_, c, a| {
        let Some(t) = chrono_c(c) else { return fl(0.0) };
        let len = t.cd.as_ref().map_or(0.0, |cd| chrono_length(cd, a.get(1).is_some_and(|v| v.truthy())));
        if !a.first().is_some_and(|v| v.truthy()) {
            return fl(len as f64);
        }
        let speed = t.player.borrow().as_ref().filter(|p| chrono_lives(p)).map_or(0.0, |p| p.speed.get() as f32);
        fl((len / speed) as f64)
    });
    reg(w, &["TFTChronoSubsystem::GetChronoDuration"], |w, _, a| {
        let Some(cd) = soft(w, &arg(a, 0)).as_obj().cloned() else { return fl(0.0) };
        fl(chrono_length(&cd, a.get(1).is_some_and(|v| v.truthy())) as f64)
    });
    reg(w, &["TFTAbilityTask_WaitForChronoProjectile::WaitForChronoProjectile"], |w, _, a| {
        let pname = Name::new(&pstr(&opt(a, 2, s("None"))));
        let (o, t) = new_task(w, n!("TFTAbilityTask_WaitForChronoProjectile"), &arg(a, 0), |base| WaitChronoProjectile { base, chrono: arg(a, 1), pname });
        t.base.persist.set(!opt(a, 3, b(false)).truthy());  // kept through dormancy unless the call asks for its end then
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForCombatTargetabilityChanged::WaitForCombatTargetabilityChanged"], |w, _, a| {
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForCombatTargetabilityChanged"), &arg(a, 0), |base| WaitTargetability {
            base,
            src: arg(a, 1),
            tgt: Tgt::Value(arg(a, 2)),
            once: opt(a, 3, b(false)).truthy(),
            was: Cell::new(false),
            on: Cell::new(false),
            seen: RefCell::new(Value::None),
            told: Cell::new(false),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForChronoCombatTargetabilityChanged::WaitForChronoCombatTargetabilityChanged"], |w, _, a| {
        let tgt = match chrono_of(&arg(a, 1)) {
            Some(pc) => Tgt::Chrono(Rc::downgrade(&pc)),
            None => Tgt::Nothing,
        };
        // the source is the actor given, else the owning ability's actor; the activation needs it. Twisted Fate's cards wait
        // with None.
        let src = match arg(a, 2) {
            Value::Obj(o) if is_actor(&o) => Value::Obj(o),
            _ => arg(a, 0).as_obj().and_then(crate::asc::ability_of).map(|ab| Value::Obj(ab.asc().owner())).unwrap_or(Value::None),
        };
        let (o, t) = new_task(w, n!("TFTAbilityTask_WaitForChronoCombatTargetabilityChanged"), &arg(a, 0), |base| WaitTargetability {
            base,
            src,
            tgt,
            once: opt(a, 4, b(false)).truthy(),
            was: Cell::new(false),
            on: Cell::new(false),
            seen: RefCell::new(Value::None),
            told: Cell::new(false),
        });
        t.base.persist.set(!opt(a, 5, b(false)).truthy());  // kept through dormancy unless the call asks for its end then
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForCombatProjectileTargetabilityChanged::WaitForCombatProjectileTargetabilityChanged"], |w, _, a| {
        let pr = projectile_of(&arg(a, 1));
        // whose enemies count is the flight's Owner, not the actor it left from: a bounce leaves from the unit just hit.
        // (The activation reads it: the maker's own frame.)
        let src = pr.as_ref().and_then(|p| p.owner()).filter(is_actor).map(Value::Obj).unwrap_or(Value::None);
        let tgt = match &pr {
            Some(p) => Tgt::Projectile(Rc::downgrade(p)),
            None => Tgt::Nothing,
        };
        let (o, t) = new_task(w, n!("TFTAbilityTask_WaitForCombatProjectileTargetabilityChanged"), &arg(a, 0), |base| WaitTargetability {
            base,
            src,
            tgt,
            once: opt(a, 2, b(false)).truthy(),
            was: Cell::new(false),
            on: Cell::new(false),
            seen: RefCell::new(Value::None),
            told: Cell::new(false),
        });
        t.base.persist.set(!opt(a, 3, b(false)).truthy());  // kept through dormancy unless the call asks for its end then
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_PlayChrono::SetDuration"], |_w, c, a| {
        if let Some(t) = chrono_c(c) {
            if let Some(p) = t.player.borrow().as_ref() {
                // FC_CHRONO also shows each SetDuration of a traced timeline (the clock and the duration)
                if crate::chrono::chrono_traced(&p.cd) {
                    eprintln!("CHRONODUR {:.6} {} {:.6} src {}", _w.now.get(), p.cd.name.as_str(), arg(a, 0).f(), crate::events::src_now());
                }
                p.set_duration(arg(a, 0).f());
            }
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_PlayChrono::SetSpeed"], |_, c, a| {
        if let Some(t) = chrono_c(c) {
            if let Some(p) = t.player.borrow().as_ref() {
                if arg(a, 0).f() > 0.0 {
                    p.set_speed(arg(a, 0).f());
                }
            }
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_PlayChrono::GetCurrentLoopCount"], |_, c, _| {
        int(chrono_c(c).and_then(|t| t.player.borrow().as_ref().map(|p| p.loop_count.get())).unwrap_or(0))
    });
    reg(w, &["TFTAbilityTask_PlayChrono::SetTargetActor"], |_, c, a| {
        if let Some(t) = chrono_c(c) {
            *t.target.borrow_mut() = arg(a, 0);
            if let Some(p) = t.player.borrow().as_ref() {
                // the instance's target only; its parts hear of it at the instance's next update
                // (chrono::Player::tell_target)
                *p.target.borrow_mut() = arg(a, 0);
            }
        }
        Value::None
    });
    // (an actor back in its pool is nobody)
    fn not_pooled(v: Value) -> Value {
        if v.as_obj().is_some_and(crate::natives_more::pooled) { Value::None } else { v }
    }
    reg(w, &["TFTAbilityTask_PlayChrono::GetTargetActor"], |_, c, _| chrono_c(c).map(|t| not_pooled(t.target.borrow().clone())).unwrap_or(Value::None));
    reg(w, &["TFTAbilityTask_PlayChrono::GetSourceActor"], |_, c, _| chrono_c(c).map(|t| not_pooled(t.source.clone())).unwrap_or(Value::None));
    reg(w, &["TFTAbilityTask_PlayChrono::AddTags"], |_, c, a| {
        if let Some(t) = chrono_c(c) {
            if let Some(p) = t.player.borrow().as_ref() {
                let add: Vec<Name> = T::names(&arg(a, 0)).into_iter().filter(|x| !p.tags.borrow().contains(x)).collect();
                p.tags.borrow_mut().extend(add);
            }
        }
        Value::None
    });
    // TFTAbilityTask_PlayChrono::GetHandle: the task's timeline instance handle (its Id: the chrono_handles key, as
    // TFTChronoSubsystem::PlayChrono's), and TFTChronoSubsystem::GetChronoTags(Handle): the tags AddTags writes; no
    // instance: an empty container. GA_TwistedFate19_Spell's OnHit reads its card's tags for the Primary tag it added to the
    // first card (index 0); a card without it deals GE_TwistedFate19_SecondaryDamage.
    reg(w, &["TFTAbilityTask_PlayChrono::GetHandle"], |w, c, _| {
        let Some(p) = chrono_c(c).and_then(|t| t.player.borrow().clone()) else { return st(&[("Id", int(0))]) };
        let found = w.chrono_handles.borrow().iter().find(|(_, x)| Rc::ptr_eq(x, &p)).map(|(k, _)| *k);
        let id = match found {
            Some(k) => k,
            None => chrono_handle(w, &p),
        };
        st(&[("Id", int(id))])
    });
    reg(w, &["TFTChronoSubsystem::GetChronoTags"], |w, _, a| {
        let id = arg(a, 0).get(n!("Id")).i();
        let tags: Vec<Name> = w.chrono_handles.borrow().get(&id).filter(|p| chrono_lives(p)).map(|p| p.tags.borrow().clone()).unwrap_or_default();
        T::container(tags)
    });
    reg(w, &["TFTAbilityTask_PlayChrono::RemoveTags"], |_, c, a| {
        if let Some(t) = chrono_c(c) {
            if let Some(p) = t.player.borrow().as_ref() {
                let drop = T::names(&arg(a, 0));
                p.tags.borrow_mut().retain(|x| !drop.contains(x));
            }
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_PlayChrono::StopChrono"], |w, c, _| {
        if let Some(t) = chrono_c(c) {
            let p = t.player.borrow().clone();
            if let Some(p) = p {
                p.request_stop(w, true);
            }
        }
        Value::None
    });
    // the timeline's parameters (chrono::Player::params; its parts' ParameterBindings read them when they play).
    // GA_Jhin19_Passive sets its violin timeline's MoveSpeed (3000, or 4200) after starting it; the missile part binds
    // ProjectileData.MovementMode.MoveSpeed to it.
    reg(w, &["TFTAbilityTask_PlayChrono::SetScalarParameter", "TFTAbilityTask_PlayChrono::SetBoolParameter"], |_, c, a| {
        if let (Some(t), Value::Str(name)) = (chrono_c(c), arg(a, 0)) {
            let v = match arg(a, 1) {
                Value::Bool(b) => {
                    if b {
                        1.0
                    } else {
                        0.0
                    }
                }
                x => x.f(),
            };
            if let Some(p) = t.player.borrow().as_ref() {
                p.params.borrow_mut().insert(name, v);
            }
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_PlayChrono::SetVectorParameter"], |_, c, a| {
        if let (Some(t), Value::Str(name)) = (chrono_c(c), arg(a, 0)) {
            let v = arg(a, 1);
            let xyz = (v.get(crate::n!("X")).f(), v.get(crate::n!("Y")).f(), v.get(crate::n!("Z")).f());
            if let Some(p) = t.player.borrow().as_ref() {
                p.vparams.borrow_mut().insert(name, xyz);
            }
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_PlayChrono::SetColorParameter"], |_, _, _| Value::None);
    // the chrono controller (ChronoController above): CreateChronoController(OwningAbility, ChronoDef, SourceActor, Speed,
    // AbilityDormantBehavior, ...)
    reg(w, &["TFTAbilityTask_ChronoController::CreateChronoController"], |w, _, a| {
        let ability = arg(a, 0);
        let cd = soft(w, &arg(a, 1)).as_obj().cloned();
        // an invalid source: the ability's OwnerActor
        let source = match arg(a, 2) {
            Value::Obj(o) => Value::Obj(o),
            _ => ability
                .as_obj()
                .and_then(crate::asc::ability_of)
                .map_or(Value::None, |ab| Value::Obj(ab.asc().owner())),
        };
        let speed = opt(a, 3, fl(1.0)).f();
        let behaviour = opt(a, 4, int(0)).i();
        let (o, _) = new_task(w, n!("TFTAbilityTask_ChronoController"), &ability, |base| ChronoController {
            base,
            cd,
            source,
            speed,
            behaviour,
            cur: RefCell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_ChronoController::StartChronoWithTargetActor"], |w, c, a| {
        match c.obj.as_ref().and_then(|o| o.ext::<ChronoController>()) {
            Some(t) => b(t.start(w, arg(a, 0))),
            None => b(false),
        }
    });
    reg(w, &["TFTAbilityTask_ChronoController::StopChrono"], |w, c, _| {
        if let Some(t) = c.obj.as_ref().and_then(|o| o.ext::<ChronoController>()) {
            t.stop_chrono(w);
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_ChronoController::IsChronoActive"], |_, c, _| {
        b(c.obj.as_ref().and_then(|o| o.ext::<ChronoController>()).map_or(false, |t| t.active()))
    });
    reg(w, &["TFTAbilityTask_MirrorGameplayTagsToChrono::MirrorGameplayTagsToChrono"], |w, _, a| {
        let (o, _) = new_task(w, n!("TFTAbilityTask_MirrorGameplayTagsToChrono"), &arg(a, 0), |base| MirrorTags {
            base,
            chrono: arg(a, 1),
            tag_names: T::names(&arg(a, 2)),
            f: RefCell::new(None),
        });
        Value::Obj(o)
    });
    // The subsystem's play: the params' Owner's TFTChronoComponent gets a new instance; the handle names it. Scripts:
    // GA_LaunchProjectileAttack (its TarChrono at the hit, Owner the attacker, Target the projectile's),
    // GA_18_Warwick_Spell, GA_RainDownpour18, GA_Dummify, GA_CelestialBlessing, the orbs. The instance's source is Source
    // when valid and not pooled, else the Owner (subsystem_play).
    reg(w, &["TFTChronoSubsystem::PlayChrono"], |w, _, a| {
        let p = arg(a, 0);
        let cd = soft(w, &p.get(n!("ChronoDef"))).as_obj().cloned();
        let Some(cd) = cd else { return st(&[("Id", int(0))]) };
        let (place, source_place) = (given_place(&p.get(n!("Location"))), given_place(&p.get(n!("SourceLocation"))));
        let (id, _) = subsystem_play_at(w, &cd, p.get(n!("Owner")), p.get(n!("Source")), p.get(n!("Target")), place, source_place, &p.get(n!("Parameters")), p.get(n!("Speed")).f(), p.get(n!("Duration")).f(), None);
        st(&[("Id", int(id))])
    });
    reg(w, &["TFTChronoSubsystem::StopChrono"], |w, _, a| {
        let id = arg(a, 0).get(n!("Id")).i();
        let p = w.chrono_handles.borrow().get(&id).cloned();
        if let Some(p) = p {
            p.request_stop(w, true);
        }
        Value::None
    });
    reg(w, &["TFTChronoSubsystem::IsChronoActive"], |w, _, a| {
        let id = arg(a, 0).get(n!("Id")).i();
        b(w.chrono_handles.borrow().get(&id).map_or(false, |p| p.playing.get()))
    });
    reg(w, &["TFTAbilityTask_SpawnProjectile::SpawnProjectile"], |w, _, a| {
        let pdata = soft(w, &arg(a, 3)).as_obj().cloned();
        let (o, t) = new_task(w, n!("TFTAbilityTask_SpawnProjectile"), &arg(a, 0), |base| SpawnProjectile { base, data: arg(a, 1), pdata, projectile: RefCell::new(None) });
        t.base.persist.set(!opt(a, 4, b(false)).truthy());  // kept through dormancy unless the call asks for its end then
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_SpawnProjectile::BeginSpawningActor"], |w, c, a| {
        let Some(t) = c.obj.as_ref().and_then(|o| o.ext::<SpawnProjectile>()) else {
            out(a, 2, Value::None);
            return b(false);
        };
        let name = match arg(a, 1).class_name() {
            Some(cn) if w.image.classes.contains_key(&cn) => cn,
            _ => n!("TFTProjectile"),
        };
        let (po, p) = ProjectileN::new(w, name, t.pdata.clone(), c.obj.clone(), None, 0.0, n!("None"));
        // the spawn params' Owner when valid and not pooled, else OwningAbility->GetOwningActorFromActorInfo, becomes the
        // spawned projectile's Owner.
        let params_owner = t
            .base
            .obj()
            .props()
            .get(&n!("@params"))
            .and_then(|pr| pr.get(crate::n!("Owner")).as_obj().cloned())
            .filter(|o| is_actor(o) && !crate::natives_more::pooled(o));
        let ability_owner = arg(a, 0)
            .as_obj()
            .and_then(ability_of)
            .map(|x| x.asc().owner())
            .or_else(|| t.base.ability_asc().map(|x| x.owner()));
        *p.actor_owner.borrow_mut() = params_owner.or(ability_owner);
        if let Some(params) = t.base.obj().props().get(&n!("@params")).filter(|x| !x.is_none()) {
            p.easing.set(params.get(crate::n!("Easing")).i() as u8);
            let shape = params.get(crate::n!("Shape"));
            if shape.truthy() {
                p.take_shape(&shape, vnum(&shape, crate::n!("SphereRadius"), 50.0));
            }
        }
        p.window.set(t.pdata.as_ref().map_or(0.0, |d| vnum(&Value::Obj(d.clone()), crate::n!("LifeSpan"), 0.0)));
        *t.projectile.borrow_mut() = Some((po.clone(), p));
        out(a, 2, Value::Obj(po));
        b(true)
    });
    reg(w, &["TFTAbilityTask_SpawnProjectile::FinishSpawningActor"], |w, c, a| {
        let Some(t) = c.obj.as_ref().and_then(|o| o.ext::<SpawnProjectile>()) else { return Value::None };
        let Some((po, p)) = t.projectile.borrow().clone() else { return Value::None };
        t.base.fire(w, n!("OnSpawn"), &[Value::Obj(po.clone())]);
        p.spawner_has_it();
        let owner = || arg(a, 0).as_obj().and_then(ability_of).map(|x| x.asc().owner());
        if !p.flying.get() && !p.arrived.get() {
            let params = t.base.obj().props().get(&n!("@params")).cloned();
            if let Some(params) = params.filter(|p| !p.is_none()) {
                let src = match params.get(crate::n!("Source")) {
                    Value::Obj(s) if is_actor(&s) => Some(s),
                    _ => owner(),
                };
                let tgt = params.get(crate::n!("Target"));
                let loc = params.get(crate::n!("TargetLocation"));
                if loc_of(&loc).is_some() {
                    p.fire_how.set(FireHow { place_z: above_board(&loc), ..FireHow::default() });
                }
                match tgt.as_obj().filter(|x| is_actor(x) && !crate::natives_more::pooled(x)) {
                    Some(tg) => p.fire_at(w, src, Some(tg.clone()), None),
                    None => p.fire_at(w, src, None, Some((getf(&loc, "X", 0.0), getf(&loc, "Y", 0.0)))),
                }
                return Value::None;
            }
            let tg: Vec<ObjRef> = targets_of(&t.data).into_iter().filter_map(|x| x.as_obj().cloned()).filter(is_actor).collect();
            let src = match target_data(&t.data) {
                Some(td) => td.source.as_obj().cloned(),
                None => owner(),
            };
            if let (Some(first), Some(src)) = (tg.first(), src.filter(is_actor)) {
                p.fire_at(w, Some(src), Some(first.clone()), None);
            }
        }
        Value::None
    });
    reg(w, &["TFTProjectile::FireAtActor"], |w, c, a| {
        // in this order: a pooled target: no fire; a source that is destroyed or back in its pool: no fire either, nothing
        // written (a dead unit is not pooled while its fight runs); a projectile already in state 5 or later: no fire. No
        // source at all is no reason: it leaves from where it stands.
        let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()) else { return Value::None };
        let there = |x: &&ObjRef| is_actor(x) && !crate::natives_more::pooled(x) && !x.props().get(&n!("@destroyed")).is_some_and(|d| d.truthy());
        let (sv, tv) = (arg(a, 0), arg(a, 1));
        let Some(t) = tv.as_obj().filter(there) else { return Value::None };
        if sv.as_obj().is_some_and(|s| !there(&s)) || p.arrived.get() {
            return Value::None;
        }
        let from = sv.as_obj().is_none().then(|| p.a.pos.get());
        // the call's offsets, else the data asset's (a zero vector asks for it)
        p.fire_how.set(FireHow { source_offset: offset_or(&p, &arg(a, 4), n!("SourceOffset")), target_offset: Some(offset_or(&p, &arg(a, 6), n!("TargetOffset"))), place_z: 0.0 });
        p.owned_by_source(sv.as_obj().cloned());
        p.fire_at_opts(w, sv.as_obj().cloned(), Some(t.clone()), None, from, opt(a, 2, b(true)).truthy());
        Value::None
    });
    reg(w, &["TFTProjectile::GetTarget"], |_, c, _| {
        let p = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>());
        match p.and_then(|p| p.target_actor()) {
            // no pool test: a target back in its pool is answered as it is, one that is garbage is not
            Some(t) if !t.props().get(&n!("@destroyed")).is_some_and(|x| x.truthy()) => Value::Obj(t),
            _ => Value::None,
        }
    });
    reg(w, &["TFTProjectile::GetSource"], |_, c, _| {
        c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()).and_then(|p| p.src.borrow().clone()).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTProjectile::GetLocation"], |_, c, _| match c.obj.as_ref().and_then(actor) {
        // its root's world place, the height its mode gives it included
        Some(e) => vec3(act!(e).pos.get().0, act!(e).pos.get().1, crate::natives_board::BOARD_Z + act!(e).pos_z.get()),
        None => vec3(0.0, 0.0, 0.0),
    });
    reg(w, &["TFTProjectile::GetTargetLocation"], |_, c, _| match c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()) {
        Some(p) => {
            let [x, y, z] = p.target_root();
            vec3(x, y, crate::natives_board::BOARD_Z + z)
        }
        None => vec3(0.0, 0.0, 0.0),
    });
    // TFTProjectile::GetAllOverLappingActorsTargetData(OptionalRules): the actors its collision overlaps now, in its list's
    // order, each once, as target data with its Owner as the source, then the rules evaluated on it in order. Draven's rift
    // (GA_Draven19_Spell / TrickshotHandler).
    reg(w, &["TFTProjectile::GetAllOverLappingActorsTargetData"], |w, c, a| {
        let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()) else { return crate::natives_gas::TargetData::new(Value::None, Vec::new(), Vec::new()) };
        // the source is the projectile's Owner, not its flight's source place: the timeline instance's Owner, the actor
        // whose chrono component plays the timeline (ProjectileN::owner). Draven's rift is attached to its target, an enemy:
        // with that one as the source TFTRemoveIfAllyTargetRule would take out Draven's enemies.
        let src = p.owner().map(Value::Obj).unwrap_or(Value::None);
        // a destroyed projectile overlaps nothing. Draven's main rift (GA_Draven19_Spell's ActiveRift,
        // CD_Draven19_BladeRift: its projectile part does not persist) ends when his death makes the spell dormant
        // (AbilityDormantBehavior 0 stops the timeline); the spell's repeat persists through dormancy and asks the destroyed
        // rift for its overlaps each tick: none, so it deals no damage after his death.
        let mut gone = p.a.destroyed.get();
        // a destroyed projectile goes straight back to the actor pool, and the pool gives its actor out again: the same
        // object, so a script still holding the old life's reference now asks the new life. The pool is the whole world's
        // (every board); a given id names the actor where there is one (PoolLives, filled at each spawn's rec_id), else the
        // world's own number (ProjectilePool). A dead Draven's spell, whose tick goes on, can so ask another rift that has
        // taken its actor.
        let actor_id = if p.rec_id.get() != 0 { p.rec_id.get() } else { p.pool_id.get() };
        let p = if gone && actor_id != 0 {
            let next = w.part::<PoolLives>("pool lives").0.borrow().get(&actor_id).and_then(|x| x.upgrade());
            match next {
                Some(q) if !Rc::ptr_eq(&q, &p) && !q.a.destroyed.get() => {
                    gone = false;
                    q
                }
                _ => p,
            }
        } else {
            p
        };
        let src = if gone { src } else { p.owner().map(Value::Obj).unwrap_or(src) };
        // FC_OVL (a diagnostic): each query's place, sphere and every unit's distance and overlap
        if crate::env_once!("FC_OVL").is_some() {
            let at = p.a.pos.get();
            let mut seen = Vec::new();
            if let Some(b) = p.flight_board(w) {
                for u in b.all_units() {
                    let Some(e) = actor(&u) else { continue };
                    let q = act!(e).pos.get();
                    let inn = p.touched.borrow().iter().any(|x| Rc::ptr_eq(x, &u));
                    seen.push(format!("{}:{:.1}:{}:{:.1},{:.1}{}", act!(e).key.as_str(), (q.0 - at.0).hypot(q.1 - at.1), if inn { "in" } else { "out" }, q.0, q.1, if act!(e).dead() { ":dead" } else { "" }));
                }
            }
            let t0 = p.flight_board(w).map(|b| b.start.get()).unwrap_or(0.0);
            let order: Vec<String> = p.overlap_order.borrow().iter().filter_map(|u| actor(u).map(|e| act!(e).key.as_str().to_string())).collect();
            eprintln!("OVL {:.5} {} {} r {:.1} destroyed {} at {:.1},{:.1} [{}] order [{}]", w.now.get() - t0, p.a.obj().name.as_str(), p.pname.as_str(), p.radius.get(), gone, at.0, at.1, seen.join(" "), order.join(" "));
        }
        // in the collision primitive's own order (ProjectileN::overlap_order: a unit that left moved the last one into its
        // place). GA_Draven19_TrickshotHandler deals its damage unit by unit in this order, and what the first hit sets off
        // counts for the next.
        p.take_flickers(w);
        let ranked = p.game_order(w);
        let inside: Vec<Value> = ranked.unwrap_or_else(|| p.overlap_order.borrow().clone()).iter().filter(|_| !gone).filter(|u| actor(u).is_some_and(|e| !act!(e).destroyed.get())).cloned().map(Value::Obj).collect();
        let mut o = crate::natives_gas::TargetData::new(src, inside, Vec::new());
        for r in arg(a, 0).items() {
            o = crate::natives_board::evaluate_rule(w, &o, &r);
        }
        o
    });
    reg(w, &["TFTProjectile::GetCurrentOverlap"], |_, c, a| {
        let u = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()).and_then(|p| p.current.borrow().clone());
        let at = u.as_ref().and_then(actor).map(|e| act!(e).pos.get()).unwrap_or((0.0, 0.0));
        let z = if u.is_some() { crate::natives_board::BOARD_Z } else { 0.0 };
        out(
            a,
            0,
            st(&[
                ("Actor", u.map(Value::Obj).unwrap_or(Value::None)),
                ("Location", vec3(at.0, at.1, z)),
                ("Rotator", st(&[("Pitch", fl(0.0)), ("Yaw", fl(0.0)), ("Roll", fl(0.0))])),
            ]),
        );
        Value::None
    });
    // TFTProjectile::IsOverlappingTarget(out Result, out Target): the target valid and not pooled and the actor of the
    // overlap being told: Result 0 and true; else Result 1. Not the flight's whole overlap set: a begin on another actor
    // while inside the target says no.
    reg(w, &["TFTProjectile::IsOverlappingTarget"], |_, c, a| {
        let p = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>());
        let ok = p.as_ref().map_or(false, |p| match (p.current.borrow().as_ref(), p.target_actor().as_ref()) {
            (Some(x), Some(y)) => Rc::ptr_eq(x, y),
            _ => false,
        });
        out(a, 0, int(if ok { 0 } else { 1 }));
        out(a, 1, if ok { p.and_then(|p| p.target_actor()).map(Value::Obj).unwrap_or(Value::None) } else { Value::None });
        b(ok)
    });
    reg(w, &["TFTProjectile::IsOverlappingTargetRules"], |w, c, a| {
        let p = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>());
        let mut ok = false;
        let cur = p.as_ref().and_then(|p| p.current.borrow().clone());
        if let (Some(p), Some(cur)) = (&p, &cur) {
            // the data's source is the projectile's owner
            let mut data = TargetData::new(p.owner().map(Value::Obj).unwrap_or(Value::None), Vec::new(), Vec::new());
            for r in arg(a, 0).items() {
                data = crate::natives_board::evaluate_rule(w, &data, &r);
            }
            ok = target_data(&data).map_or(false, |d| d.actors.borrow().iter().any(|x| x.as_obj().map_or(false, |x| Rc::ptr_eq(x, cur))));
        }
        out(a, 1, int(if ok { 0 } else { 1 }));
        out(a, 2, if ok { cur.map(Value::Obj).unwrap_or(Value::None) } else { Value::None });
        b(ok)
    });
    // Actor::K2_SetActorLocation(NewLocation, bSweep, SweepHitResult, bTeleport) writes the root's place past the movement
    // component: a move that persists its place has it back at the next evaluate. (K/DA Akali comes down to the board so
    // when her celebration ends, GA_Celebration_C; the other callers are cutscene clips.)
    reg(w, &["Actor::K2_SetActorLocation"], |w, c, a| {
        let Some(e) = c.obj.as_ref().and_then(actor) else { return b(false) };
        let (u, to) = (act!(e), arg(a, 0));
        let new = [getf(&to, "X", 0.0), getf(&to, "Y", 0.0), above_board(&to)];
        if crate::world::moved_from(new, [u.pos.get().0, u.pos.get().1, u.pos_z.get()]) {
            u.rest.set(None);
            u.pos.set((new[0], new[1]));
            u.pos_z.set(new[2]);
            w.unit_placed(c.obj.as_ref().unwrap());
        }
        b(true)
    });
    reg(w, &["TFTProjectile::RegisterOverlapEffects"], |w, c, a| {
        if let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()) {
            let src = arg(a, 1).as_obj().filter(|x| is_actor(x)).cloned();
            // what an earlier call registered is taken off first
            p.drop_registered(w);
            p.overlap_effects.borrow_mut().push((arg(a, 0).items(), src));
            // registered: the units already inside get the effects now; later changes run a refresh
            p.hook_refresh(w);
            p.apply_overlap(w, false);
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_SpawnProjectile::SpawnProjectileFromParams"], |w, _, a| {
        let mut params = arg(a, 3);
        if let Value::Place(p) = &params {
            params = p.get();
        }
        if params.is_none() {
            params = Value::new_struct(IndexMap::default());
        }
        let pdata = soft(w, &params.get(crate::n!("ProjectileDataAsset"))).as_obj().cloned();
        let (o, t) = new_task(w, n!("TFTAbilityTask_SpawnProjectile"), &arg(a, 0), |base| SpawnProjectile { base, data: arg(a, 1), pdata, projectile: RefCell::new(None) });
        o.set(n!("@params"), params);
        t.base.persist.set(!opt(a, 4, b(false)).truthy());  // kept through dormancy unless the call asks for its end then (the 5th parameter)
        Value::Obj(o)
    });
    reg(w, &["TFTProjectile::FireAtLocation"], |w, c, a| {
        let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()) else { return Value::None };
        // (Source, Location, start at the source), as FireAtActor's third: Camille's passive re-fires her hooks with False
        let src = a.iter().find_map(|v| v.as_obj().filter(|x| is_actor(x)).cloned());
        let start_at_source = opt(a, 2, b(true)).truthy();
        if let Some(l) = a.iter().find_map(loc_of) {
            // FireAtLocation stores the point and no target actor: the flight follows nothing, not the timeline's actor it
            // was spawned on (Garen's line, fired again from its OnFired at the new line point).
            *p.follows.borrow_mut() = None;
            *p.follows_flight.borrow_mut() = None;
            // with start_at_source the start is the source's root plus the call's SourceOffset (else the data's), the target
            // point the Location itself (no target offset)
            let place_z = a.iter().find(|v| loc_of(v).is_some()).map_or(0.0, above_board);
            p.fire_how.set(FireHow { source_offset: offset_or(&p, &arg(a, 4), n!("SourceOffset")), target_offset: Some([0.0; 3]), place_z });
            p.owned_by_source(src.clone());
            p.fire_at_opts(w, src.clone(), None, Some(l), None, start_at_source);
        }
        Value::None
    });
    // the projectile's set-target with the actor, as a timeline part's target-changed handler calls it
    // (ProjectileN::retarget). An actor that is none clears the target and re-requests the move toward its last place.
    reg(w, &["TFTProjectile::ChangeTargetActor"], |w, c, a| {
        if let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<ProjectileN>()) {
            match arg(a, 0).as_obj().filter(|x| is_actor(x)) {
                Some(t) => p.retarget(w, t),
                None => p.retarget_nobody(w),
            }
        }
        Value::None
    });
}

#[cfg(test)]
mod tests {
    use super::{added_up, flight_distance, given_place, int32_of, round_to_int};

    /// A timeline's place is none when a script gives the zero vector: the source stays the Owner, not the world's origin.
    #[test]
    fn a_zero_vector_is_no_place() {
        assert_eq!(given_place(&crate::py::vec3(0.0, 0.0, 0.0)), None);
        assert_eq!(given_place(&crate::py::vec3(0.0, 0.0, 8.1)), Some([0.0, 0.0, 8.1]));
        assert_eq!(given_place(&crate::py::vec3(39377.56, -578.98, 8.1)), Some([39377.56, -578.98, 8.1]));
        assert_eq!(given_place(&crate::value::Value::None), None);
    }

    /// A speed-based flight measures its length in 3-D (the accelerating one too): Xayah's CD_Xayah19_SpellMis starts 220
    /// above its target's root. A flight with no height keeps the ground distance, the last bit included.
    #[test]
    fn speed_flights_measure_their_height() {
        let (dx, dy) = (480.0_f64, -360.0_f64);
        assert_eq!(flight_distance("TFTFixedSpeedMovement", dx, dy, 220.0), (dx * dx + dy * dy + 220.0 * 220.0).sqrt());
        assert!((flight_distance("TFTFixedSpeedMovement", dx, dy, 220.0) - 639.0618).abs() < 1e-3);
        assert_eq!(flight_distance("TFTFixedSpeedWithHeightMovement", dx, dy, -100.0), (dx * dx + dy * dy + 1e4).sqrt());
        assert_eq!(flight_distance("TFTFixedSpeedSplineMovement", dx, dy, 100.0), (dx * dx + dy * dy + 1e4).sqrt());
        let ground = crate::board::py_hypot(dx, dy);
        assert_eq!(flight_distance("TFTFixedSpeedMovement", dx, dy, 0.0).to_bits(), ground.to_bits());
        assert_eq!(flight_distance("TFTAcceleratingMovement", dx, dy, 160.0), (dx * dx + dy * dy + 160.0 * 160.0).sqrt());
        assert_eq!(flight_distance("TFTAcceleratingWithHeightMovement", dx, dy, 160.0), (dx * dx + dy * dy + 160.0 * 160.0).sqrt());
        // at 3200 a second, 600 on the ground and 220 up land 0.0122 s (0.37 of a frame) later
        let late = (flight_distance("TFTFixedSpeedMovement", 600.0, 0.0, 220.0) - 600.0) / 3200.0;
        assert!((late - 0.012207).abs() < 1e-5, "{late}");
    }

    /// RoundToInt and the truncation of the curve row's outputs.
    #[test]
    fn round_and_truncate_as_the_games_code() {
        let r: Vec<i64> = [2.5, -2.5, 2.4999998807907104, -0.5, 0.49999997019767761].iter().map(|x| round_to_int(*x)).collect();
        assert_eq!(r, vec![3, -2, 3, 0, 1]);
        let t: Vec<i64> = [2.9, -2.9, f64::NAN, 3e9, -3e9].iter().map(|x| int32_of(*x)).collect();
        assert_eq!(t, vec![2, -2, 0, 2147483647, -2147483648]);
        assert_eq!((round_to_int(7.9), int32_of(7.9), round_to_int(4.5), int32_of(4.5)), (8, 7, 5, 4));
    }

    /// Numbers are added one after the other from 0.0, with no correction on the way, and an empty list is +0.0, not the
    /// -0.0 of f64's sum().
    #[test]
    fn numbers_are_added_one_after_the_other() {
        assert_eq!(added_up(std::iter::repeat(0.1).take(10)), 0.9999999999999999);
        let three = [-833.5317243922043, -966.6187397688808, -970.8800501503754];
        assert_eq!(added_up(three.iter().copied()), -2771.03051431146);
        assert_eq!(added_up(std::iter::empty()).to_bits(), 0.0f64.to_bits());
        let rust_sum: f64 = std::iter::empty::<f64>().sum();
        assert!(rust_sum == 0.0, "an empty sum is a zero of some sign");
    }

    #[test]
    fn all_fourteen_easing_modes_and_edges_match_get_eased_percent_time() {
        let approx = |a: f64, b: f64, tol: f64, label: &str| {
            assert!((a - b).abs() <= tol, "{label}: got {a}, expected {b} (diff {})", (a - b).abs());
        };
        // Clamping, degenerate spans, and NaN
        for mode in 0..=14u8 {
            approx(super::eased_percent(-1.0, 0.0, 2.0, mode), 0.0, 1e-6, &format!("mode {mode} below start"));
            approx(super::eased_percent(3.0, 0.0, 2.0, mode), 1.0, 1e-6, &format!("mode {mode} past end"));
            approx(super::eased_percent(4.9, 5.0, 5.0, mode), 0.0, 1e-6, &format!("mode {mode} zero span before"));
            approx(super::eased_percent(5.0, 5.0, 5.0, mode), 1.0, 1e-6, &format!("mode {mode} zero span at/after"));
        }
        assert_eq!(super::eased_percent(f64::NAN, 0.0, 1.0, 0), 1.0, "a NaN quotient gives 1");

        approx(super::eased_percent(0.5, 0.0, 1.0, 0), 0.5, 1e-12, "linear 0.5");
        approx(super::eased_percent(0.19, 0.0, 1.0, 1), 0.0, 1e-12, "step 0.19");
        approx(super::eased_percent(0.20, 0.0, 1.0, 1), 0.2, 1e-12, "step 0.20");
        approx(super::eased_percent(0.59, 0.0, 1.0, 1), 0.4, 1e-12, "step 0.59");
        let hp = std::f32::consts::FRAC_PI_2;
        approx(super::eased_percent(0.5, 0.0, 1.0, 2), (1.0f32 - (0.5f32 * hp).cos()) as f64, 1e-7, "sin in 0.5");
        approx(super::eased_percent(0.5, 0.0, 1.0, 3), (0.5f32 * hp).sin() as f64, 1e-7, "sin out 0.5");
        approx(super::eased_percent(0.25, 0.0, 1.0, 4), ((1.0f32 - (0.5f32 * hp).cos()) * 0.5f32) as f64, 1e-7, "sin inout 0.25");
        approx(super::eased_percent(0.75, 0.0, 1.0, 4), ((0.5f32 * hp).sin() * 0.5f32 + 0.5f32) as f64, 1e-7, "sin inout 0.75");
        approx(super::eased_percent(0.5, 0.0, 1.0, 5), 0.25, 1e-7, "quad in 0.5");
        approx(super::eased_percent(0.5, 0.0, 1.0, 6), 0.75, 1e-7, "quad out 0.5");
        approx(super::eased_percent(0.25, 0.0, 1.0, 7), 0.125, 1e-7, "quad inout 0.25");
        approx(super::eased_percent(0.75, 0.0, 1.0, 7), 0.875, 1e-7, "quad inout 0.75");
        approx(super::eased_percent(0.0, 0.0, 1.0, 8), 0.0, 1e-12, "expo in 0.0");
        approx(super::eased_percent(0.5, 0.0, 1.0, 8), (-5.0f32).exp2() as f64, 1e-7, "expo in 0.5");
        approx(super::eased_percent(1.0, 0.0, 1.0, 9), 1.0, 1e-12, "expo out 1.0");
        approx(super::eased_percent(0.5, 0.0, 1.0, 9), (1.0f32 - (-5.0f32).exp2()) as f64, 1e-7, "expo out 0.5");
        approx(super::eased_percent(0.5, 0.0, 1.0, 10), 0.5, 1e-7, "expo inout 0.5");
        approx(super::eased_percent(0.25, 0.0, 1.0, 10), ((-5.0f32).exp2() * 0.5f32) as f64, 1e-7, "expo inout 0.25");
        approx(super::eased_percent(0.75, 0.0, 1.0, 10), ((1.0f32 - (-5.0f32).exp2()) * 0.5f32 + 0.5f32) as f64, 1e-7, "expo inout 0.75");
        approx(super::eased_percent(0.5, 0.0, 1.0, 11), (-(0.75f32).sqrt() + 1.0f32) as f64, 1e-7, "circ in 0.5");
        approx(super::eased_percent(0.5, 0.0, 1.0, 12), (0.75f32).sqrt() as f64, 1e-7, "circ out 0.5");
        approx(super::eased_percent(0.5, 0.0, 1.0, 13), 0.5, 1e-6, "circ inout 0.5");
        assert!(super::eased_percent(0.25, 0.0, 1.0, 13) < 0.25, "circ inout 0.25 should lag linear");
        assert!(super::eased_percent(0.75, 0.0, 1.0, 13) > 0.75, "circ inout 0.75 should lead linear");
        approx(super::eased_percent(0.35, 0.0, 1.0, 99), 0.35, 1e-12, "unknown fallback");
        // the mode's own share: read back from the time it is written as, whole at the end and never above
        let (t0, t1) = (10951.3671875, 10952.315186);
        for easing in 0..14 {
            for k in 0..30 {
                let e = super::eased_percent(t0 + k as f64 / 30.0, t0, t1, easing);
                let m = super::mode_share(e, t0, t1);
                assert!(m <= 1.0 && (e - m).abs() < 1e-11 && (easing != 0 || e == m), "easing {easing} frame {k}: {e} {m}");
            }
        }
        assert_eq!((super::mode_share(1.0, 5.0, 5.0), super::mode_share(0.0, 5.0, 5.0 + 5e-9)), (1.0, 0.0));
    }
}
