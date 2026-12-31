//! Roaming movement (Set 19 Nunu's GA_RoamingMovement_C).
//!
//! - MoveRoaming(OwningAbility, Actor, Location, TurnRadius, Speed, bAffectsRotation): TurnRadius and Speed must be finite
//!   positive floats and the actor a live one, else the task tells OnFailed. The move is a request on the unit's one move handle,
//!   which the hex steps use too: one replaces the other. The move done: OnCompleted; cancelled: OnInterrupted; then the task
//!   ends.
//! - The start: the path is planned from the actor's place and facing to the Location; it takes length / Speed, the length
//!   sqrt(path^2 + dz^2). No path: arrived at once.
//! - The plan: a turn on a circle of the radius, then a straight run along its tangent to the Location. The circle's centre is
//!   Start + R * (-F.Y, F.X) for the left side, (F.Y, -F.X) for the right; the shorter of the two sides is taken (the right when
//!   strictly shorter). Neither works: the radius is halved, at most 8 tries.
//! - The step: the distance is min(time since the start * Speed, length); along the arc while inside it (angle = start angle +-
//!   distance / R), else along the straight from the tangent point. The unit faces the way of its velocity. At 0.99999999 of the
//!   length it stands on the Location, arrived.
//! - StopMove(Actor): whatever runs on the handle is cancelled at once, not evaluated (a roaming move: OnInterrupted), then a
//!   teleport to the actor's own place and rotation is asked on it (Priority 4, persisting both): stop_move below.
//!
//! The request is Priority 4, without a blend in or out, and persists its location; with bAffectsRotation it holds one
//! persisting rotation layer at full weight, its way written by each step (world::steer_rotation). A request on the handle
//! cancels its old move: a hex step replacing a roam interrupts it, a roam replacing a step ends the step
//! (natives_tft::cancel_step), both AFTER the new move has taken its start from the actor: it starts the way the unit faces
//! under the old one. The way climbs by the Location's height over the unit's: the height goes by the same share as the length.

use std::cell::Cell;
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_gas::{add_task_ticker, new_task};
use crate::py::*;
use crate::value::*;
use crate::world::World;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Path {
    pub c: (f64, f64),
    pub dir: (f64, f64),
    pub start: (f64, f64),
    pub t: (f64, f64),
    pub arc: f64,
    pub straight: f64,
    pub r: f64,
    pub a0: f64,
    pub total: f64,
    pub right: bool,
}

const EPS4: f64 = 9.999999747378752e-05;

fn atan2z(y: f64, x: f64) -> f64 {
    if y == 0.0 && x == 0.0 {
        0.0
    } else {
        y.atan2(x)
    }
}

/// The tangent point from the circle (centre c, radius r) toward p, the way from it to p, the length.
fn tangent(r: f64, c: (f64, f64), right: bool, p: (f64, f64)) -> Option<((f64, f64), (f64, f64), f64)> {
    let r2 = r * r;
    let d = (p.0 - c.0, p.1 - c.1);
    let d2 = d.0 * d.0 + d.1 * d.1;
    let mut m = 1.0;
    if 1.0 <= d2 {
        m = d2;
    }
    if m <= r2 {
        m = r2;
    }
    if !d2.is_finite() {
        return None;
    }
    let tol = m * 1e-08 * 16.0;
    if d2 < r2 - tol {
        return None;
    }
    if d2 <= r2 + tol {
        return Some((p, (0.0, 0.0), 0.0));
    }
    let s = if right { -1.0 } else { 1.0 };
    let k = (if 0.0 <= d2 - r2 { d2 - r2 } else { 0.0 }).sqrt() * r / d2;
    let base = (c.0 + d.0 * (r2 / d2), c.1 + d.1 * (r2 / d2));
    let perp = (-(d.1 * k), d.0 * k);
    let mut best = -1.0;
    let mut out = None;
    for (i, t) in [(base.0 + perp.0, base.1 + perp.1), (base.0 - perp.0, base.1 - perp.1)].into_iter().enumerate() {
        let rv = (t.0 - c.0, t.1 - c.1);
        let rr = rv.0 * rv.0 + rv.1 * rv.1;
        let (rx, ry) = if 9.99999993922529e-09 < rr { let q = 1.0 / rr.sqrt(); (rv.0 * q, rv.1 * q) } else { (0.0, 0.0) };
        if rx.abs() <= EPS4 && !(EPS4 <= ry.abs() && ry.abs() != EPS4) {
            continue;
        }
        let v = (p.0 - t.0, p.1 - t.1);
        let l = (v.0 * v.0 + v.1 * v.1).sqrt();
        if l <= 1e-08 {
            continue;
        }
        let u = (v.0 * (1.0 / l), v.1 * (1.0 / l));
        let score = s * rx * u.1 - s * ry * u.0;
        let take = if i == 0 { score > -1.0 } else { best < score };
        if take {
            best = score;
            out = Some((t, u, l));
        }
    }
    if 0.0 < best {
        out
    } else {
        None
    }
}

/// The angle turned from the start to the tangent point around c, that side's way, in [0, 2 pi).
fn arc_angle(c: (f64, f64), start: (f64, f64), t: (f64, f64), right: bool) -> f64 {
    let unit = |v: (f64, f64)| {
        let q = v.0 * v.0 + v.1 * v.1;
        if 9.99999993922529e-09 < q {
            let k = 1.0 / q.sqrt();
            (v.0 * k, v.1 * k)
        } else {
            (0.0, 0.0)
        }
    };
    let a = unit((start.0 - c.0, start.1 - c.1));
    let b = unit((t.0 - c.0, t.1 - c.1));
    let nonzero = |v: (f64, f64)| EPS4 < v.1.abs() || EPS4 < v.0.abs();
    if !(nonzero(a) && nonzero(b) && (1e-08 < (a.1 - b.1).abs() || 1e-08 < (a.0 - b.0).abs())) {
        return 0.0;
    }
    let mut g = atan2z(a.0 * b.1 - a.1 * b.0, a.1 * b.1 + a.0 * b.0);
    if right {
        g = -g;
    }
    if 0.0 <= g {
        g
    } else {
        g + 6.2831854820251465
    }
}

/// One side's path.
fn side_path(r: f64, start: (f64, f64), target: (f64, f64), f: (f64, f64), right: bool) -> Option<Path> {
    let s = if right { -1.0 } else { 1.0 };
    let c = (start.0 + -f.1 * r * s, start.1 + f.0 * r * s);
    if !c.0.is_finite() || !c.1.is_finite() {
        return None;
    }
    let (t, dir, len) = tangent(r, c, right, target)?;
    let ang = arc_angle(c, start, t, right);
    let total = ang * r + len;
    if !total.is_finite() {
        return None;
    }
    Some(Path { c, dir, start, t, arc: ang * r, straight: len, r, a0: atan2z(start.1 - c.1, start.0 - c.0), total, right })
}

/// The plan (and whether the radius was reduced).
pub fn plan(r: f64, start: (f64, f64), forward: (f64, f64), target: (f64, f64)) -> Option<(Path, bool)> {
    if !r.is_finite() || !(EPS4 < forward.0.abs() || EPS4 < forward.1.abs()) {
        return None;
    }
    if (target.0 - start.0).abs() <= EPS4 && (target.1 - start.1).abs() <= EPS4 {
        return Some((Path { r, start, t: start, ..Path::default() }, false));
    }
    let q = forward.0 * forward.0 + forward.1 * forward.1;
    let k = 1.0 / q.sqrt();
    let f = (forward.0 * k, forward.1 * k);
    let mut r = r;
    for i in 0..8 {
        let fl = if q <= 9.99999993922529e-09 { (0.0, 0.0) } else { f };
        let left = side_path(r, start, target, fl, false);
        let right = side_path(r, start, target, f, true);
        let pick = match (left, right) {
            (Some(l), Some(rp)) => Some(if rp.total < l.total { rp } else { l }),
            (Some(l), None) => Some(l),
            (None, Some(rp)) => Some(rp),
            (None, None) => None,
        };
        if let Some(p) = pick {
            return Some((p, i != 0));
        }
        r *= 0.5;
    }
    None
}

/// The place and the velocity's way at a distance along the path (the start's place before any part).
pub fn at(p: &Path, along: f64) -> ((f64, f64), (f64, f64)) {
    if p.arc <= 1e-08 || p.arc < along {
        if 1e-08 < p.straight {
            let mut s = along - p.arc;
            if p.straight <= s {
                s = p.straight;
            }
            if s <= 0.0 {
                s = 0.0;
            }
            return ((p.dir.0 * s + p.t.0, p.dir.1 * s + p.t.1), p.dir);
        }
        return (p.start, (0.0, 0.0));
    }
    let sg = if p.right { -1.0 } else { 1.0 };
    let ang = p.a0 + sg * (along / p.r);
    let (sin, cos) = ang.sin_cos();
    ((p.c.0 + cos * p.r, p.c.1 + sin * p.r), (-(sin * sg), sg * cos))
}

pub struct MoveRoaming {
    base: TaskBase,
    unit: ObjRef,
    target: (f64, f64),
    /// the Location's height over the board
    target_z: f64,
    /// the height the move started at
    z0: Cell<f64>,
    radius: f32,
    speed: f32,
    rotate: bool,
    path: Cell<Path>,
    t0: Cell<f64>,
    /// the path's length; 0: arrived at once
    len: Cell<f64>,
    /// a path was found
    planned: Cell<bool>,
    rot: Cell<u64>,
}
crate::task_obj!(MoveRoaming, "MoveRoaming");

fn positive_float(x: f32) -> bool {
    x.is_finite() && x > 0.0
}

impl MoveRoaming {
    /// A roam's facing layer (Priority 4, persisting) is retired by the move handle's next request or by the roam's
    /// interruption; otherwise it would keep the unit's facing over face-target for the rest of the fight. An interrupted roam
    /// drops it now; a completed one leaves it as the unit's facing until the next request (kept in `@roam_rot`).
    fn drop_rot(&self, w: &World) {
        let id = self.rot.replace(0);
        cancel_rot(w, &self.unit, id);
    }
}

fn cancel_rot(w: &World, unit: &ObjRef, id: u64) {
    if id != 0 {
        if let Some(e) = actor_ext(unit) {
            // as every other move-handle cancel (natives_tft.rs, world.rs): not at once, the layer's blend out runs
            crate::world::cancel_rotation(e.actor().unwrap(), w.now.get(), id, false);
        }
    }
}

/// StopMove: the handle's move is cancelled at once and the actor asked to teleport to where it stands, the way it faces:
/// Priority 4 on the same handle, persisting place and rotation, so it keeps both (over a face turn's Priority 3) until the
/// handle's next move. GA_RoamingMovement_C ends with it: Nunu's next roam starts the way the last one ended.
pub fn stop_move(w: &World, unit: &ObjRef) {
    let Some(e) = actor_ext(unit) else { return };
    let u = e.actor().unwrap();
    let (at, f) = (u.pos.get(), u.forward.get());
    u.loc_live.set(true);
    crate::events::teleport(w.now.get(), u.key.as_str());
    crate::natives_tft::cancel_step(w, unit);
    interrupt(w, unit);
    unit.props_mut().shift_remove(&n!("@pending_teleport"));
    crate::world::main_turn_layer(u, w.now.get(), f.1.atan2(f.0));
    crate::natives_tft::grid_moved_to(w, unit, at, u.pos_z.get());
    crate::natives_tft::moves_in_call(w, unit);
}

/// The facing layer a completed roam left: retired at the move handle's next request.
fn drop_finished_rot(w: &World, unit: &ObjRef) {
    if let Some(Value::Int(id)) = unit.props_mut().shift_remove(&n!("@roam_rot")) {
        cancel_rot(w, unit, id as u64);
    }
}

/// The roam a unit runs now (its task), cancelled: OnInterrupted (the handler with bCompleted false).
pub fn interrupt(w: &World, unit: &ObjRef) {
    drop_finished_rot(w, unit);
    let Some(Value::Obj(t)) = unit.props().get(&n!("@roam")).cloned() else { return };
    unit.props_mut().shift_remove(&n!("@roam"));
    if let Some(task) = t.ext::<MoveRoaming>() {
        task.drop_rot(w);
        if !task.base.ended.get() {
            task.base.fire(w, n!("OnInterrupted"), &[]);
            task_end(w, &*task);
        }
    }
}

impl Task for MoveRoaming {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let live = actor_ext(&self.unit).map_or(false, |e| !e.actor().unwrap().destroyed.get());
        if !live || !positive_float(self.radius) || !positive_float(self.speed) {
            self.base.fire(w, n!("OnFailed"), &[]);
            task_end(w, &*self);
            return;
        }
        let e = actor_ext(&self.unit).unwrap();
        let u = e.actor().unwrap();
        // the request: the event stream's move (Priority 4), the unit's movement component in the movement handler's list, and
        // the handle's old move cancelled after it (a running hex step ends in the call: natives_tft::cancel_step)
        crate::events::emit(|| crate::events::Ev::new(w.now.get(), u.key.as_str(), crate::events::MOVE, "4", 0.0, 0.0, ""));
        w.move_register(u.key);
        let here = u.pos.get();
        let f = u.forward.get();
        self.z0.set(u.pos_z.get());
        crate::natives_tft::moves_in_call(w, &self.unit);
        let dz = self.target_z - self.z0.get();
        self.t0.set(w.now.get());
        match plan(self.radius as f64, here, (f.0, f.1), self.target) {
            Some((p, _reduced)) => {
                self.path.set(p);
                self.len.set((p.total * p.total + dz * dz).sqrt());
                self.planned.set(true);
            }
            None => {
                self.path.set(Path { start: here, t: here, ..Path::default() });
                self.len.set(0.0);
            }
        }
        // the request's own update turns the unit the way its path begins; then the handle's old move goes: a roam, a step, or
        // what StopMove or a script's teleport left there
        if self.len.get() > 1e-08 {
            self.turn(w, u, 0.0);
        }
        interrupt(w, &self.unit);
        crate::natives_tft::cancel_step(w, &self.unit);
        let left = u.step_move.replace(0);
        if left != 0 {
            crate::world::cancel_rotation(u, w.now.get(), left, false);
        }
        self.unit.props_mut().shift_remove(&n!("@pending_teleport"));
        self.unit.set(n!("@roam"), Value::Obj(self.base.obj()));
        add_task_ticker(w, self.clone(), false);
    }
    /// a move of the unit's movement component: updated in the movement handler's walk (World::tick)
    fn mover(&self) -> Option<Name> {
        actor_ext(&self.unit).map(|e| e.actor().unwrap().key)
    }
    fn tick_task(&self, w: &World, _dt: f64) {
        let Some(e) = actor_ext(&self.unit) else { return };
        let u = e.actor().unwrap();
        let p = self.path.get();
        let len = self.len.get();
        // the roam is a Priority 4 move, as a hex step: a higher live location layer (a timeline move: a leap, a dash, a
        // knock-up) hides its place while it holds (natives_tft::location_held), and an arrival under it shows once that layer
        // goes (natives_board::hold_place), as the step's does
        let held = crate::natives_tft::location_held(w, &self.unit, 4);
        let done = |me: &Self, place: (f64, f64)| {
            if held {
                crate::natives_board::hold_place(w, &me.unit, place);
            } else {
                crate::world::root_place(u, place, if me.planned.get() { me.target_z } else { me.z0.get() });
            }
            me.base.ticking.set(false);
            let id = me.rot.replace(0);
            if id != 0 {
                me.unit.set(n!("@roam_rot"), Value::Int(id as i64));
            }
            // the arrival is told in the update; the task's handler (OnCompleted, then the task ends) runs in the unit's
            // evaluate (World::move_event)
            crate::events::emit(|| crate::events::Ev::new(w.now.get(), u.key.as_str(), crate::events::ARRIVE, "move", 0.0, 0.0, ""));
            let obj = me.base.obj();
            w.move_event(u.key, Box::new(move |w: &World| {
                let Some(me) = obj.ext::<MoveRoaming>() else { return };
                if matches!(me.unit.props().get(&n!("@roam")), Some(Value::Obj(o)) if Rc::ptr_eq(o, &me.base.obj())) {
                    me.unit.props_mut().shift_remove(&n!("@roam"));
                }
                me.base.fire(w, n!("OnCompleted"), &[]);
                task_end(w, &*me);
            }));
        };
        if len <= 1e-08 || !len.is_finite() {
            // no path: arrived where it stands; a path of no length: arrived at the Location
            return done(self, if self.planned.get() { self.target } else { u.pos.get() });
        }
        let mut d = w.now.get() - self.t0.get();
        if d <= 0.0 {
            d = 0.0;
        }
        d *= self.speed as f64;
        if len <= d {
            d = len;
        }
        if d <= 0.0 {
            d = 0.0;
        }
        let frac = d / len;
        let (place, _) = at(&p, p.total * frac);
        // (the turn is written before the test of the end: an arrived roam faces the way its path ends)
        self.turn(w, u, frac);
        if frac >= 0.99999999 {
            return done(self, self.target);
        }
        if held {
            crate::natives_tft::grid_moved_to(w, &self.unit, place, self.z0.get() + frac * (self.target_z - self.z0.get()));
        } else {
            crate::world::root_place(u, place, self.z0.get() + frac * (self.target_z - self.z0.get()));
        }
    }
}

impl MoveRoaming {
    /// The step's rotation at the share `frac` of the way: the velocity's (its height too), into the roam's one layer.
    fn turn(&self, w: &World, u: &ActorN, frac: f64) {
        let (p, len) = (self.path.get(), self.len.get());
        let way = at(&p, p.total * frac).1;
        let k = p.total * self.speed as f64 / len;
        let v = (way.0 * k, way.1 * k, (self.target_z - self.z0.get()) * self.speed as f64 / len);
        // the roam is ONE move request (told at activate) whose own step writes the facing the velocity's way each update,
        // only when a component of the velocity is not near zero; there is no new request per frame
        if self.rotate && (EPS4 < v.0.abs() || EPS4 < v.1.abs() || EPS4 < v.2.abs()) {
            let (to, pitch) = (crate::bionic::atan2(v.1, v.0), crate::bionic::atan2(v.2, (v.0 * v.0 + v.1 * v.1).sqrt()));
            if self.rot.get() == 0 || !crate::world::steer_rotation(u, w.now.get(), self.rot.get(), to, pitch) {
                let r = crate::world::RotRequest { prio: 4, mode: crate::world::RotMode::Teleport, to, turn: 0.0, dur: 0.0, blend_in: 0.0, blend_out: 0.0, persist: true, part: None, track: None };
                self.rot.set(crate::world::add_rotation(u, w.now.get(), r, self.rot.get()));
            }
        }
    }
}

pub fn register(w: &mut World) {
    reg(w, &["TFTAbilityTask_MoveRoaming::MoveRoaming"], |w, _, a| {
        let Some(unit) = arg(a, 1).as_obj().cloned() else { return Value::None };
        let loc = v3(&arg(a, 2));
        let (o, _) = new_task(w, n!("TFTAbilityTask_MoveRoaming"), &arg(a, 0), |base| MoveRoaming {
            base,
            unit,
            target: (loc[0], loc[1]),
            target_z: loc[2] - crate::natives_board::BOARD_Z,
            z0: Cell::new(0.0),
            radius: arg(a, 3).f() as f32,
            speed: arg(a, 4).f() as f32,
            rotate: opt(a, 5, b(true)).truthy(),
            path: Cell::new(Path::default()),
            t0: Cell::new(0.0),
            len: Cell::new(0.0),
            planned: Cell::new(false),
            rot: Cell::new(0),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTMovementSubsystem::StopMove"], |w, _, a| {
        let Some(unit) = arg(a, 0).as_obj().cloned() else { return b(false) };
        if actor_ext(&unit).is_none() {
            return b(false);
        }
        stop_move(w, &unit);
        b(true)
    });
}
