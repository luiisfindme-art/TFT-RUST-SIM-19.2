//! Flights without an actor: TFTActorlessProjectileSubsystem. A flight is a plain record in the world's one list: no
//! actor, no movement component, no collision body. Only the ability task of flight_task.rs makes them; in 19.2's data
//! only Mel's and Xayah's spells do. Places are the world's, in three dimensions (a unit's root stands at
//! natives_board::BOARD_Z plus its lift). No unit has a mesh here, so a socket is always the root.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::asc::actor_ext;
use crate::fx::HashMap;
use crate::n;
use crate::natives_board::{slot_of, td_valid, BOARD_Z};
use crate::natives_tft::{accelerated, accelerated_end, accelerated_straight, ball_on_way, box_on_way, capsule, collides, eased_percent, on_curve, rect_distance, spline_keys, spline_len, spline_param, spline_scale, SplineKey, Turn, UNIT_RADIUS};
use crate::py::*;
use crate::value::*;
use crate::world::World;

pub type V3 = [f64; 3];

const ZERO: V3 = [0.0; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn len(a: V3) -> f64 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// The three numbers of a vector value (X, Y, Z; 0 for none).
pub fn v3(v: &Value) -> V3 {
    [getf(v, "X", 0.0), getf(v, "Y", 0.0), getf(v, "Z", 0.0)]
}

pub fn vector(p: V3) -> Value {
    vec3(p[0], p[1], p[2])
}

/// A rotator value's rotation (yaw and pitch; no flight rolls).
pub fn turn_of(v: &Value) -> Turn {
    let (yaw, pitch) = (getf(v, "Yaw", 0.0).to_radians(), getf(v, "Pitch", 0.0).to_radians());
    Turn { x: yaw.cos(), y: yaw.sin(), pitch }
}

/// A vector turned by a rotation (X ahead, Y to its right, Z up).
pub fn turned(r: Turn, v: V3) -> V3 {
    let (sp, cp) = (r.pitch.sin(), r.pitch.cos());
    [v[0] * cp * r.x - v[1] * r.y - v[2] * sp * r.x, v[0] * cp * r.y + v[1] * r.x - v[2] * sp * r.y, v[0] * sp + v[2] * cp]
}

/// A rotation's X axis.
pub fn ahead(r: Turn) -> V3 {
    let cp = r.pitch.cos();
    [cp * r.x, cp * r.y, r.pitch.sin()]
}

/// Is the actor there: a live object, not back in its pool?
pub fn there(o: &ObjRef) -> bool {
    td_valid(&Value::Obj(o.clone()))
}

/// An actor's root: its place and its rotation (an actor without one: the zero vector and the identity).
pub fn root(o: &ObjRef) -> (V3, Turn) {
    if let Some(s) = slot_of(o) {
        return ([s.pos.0, s.pos.1, s.z], Turn::WORLD);
    }
    match actor_ext(o).as_ref().and_then(|e| e.actor()) {
        Some(a) => {
            // (its whole rotation: an offset is applied in the root as it is, tilted or not)
            let (p, f) = (a.pos.get(), a.tilt.get().map_or_else(|| a.forward.get(), crate::rotation::forward));
            ([p.0, p.1, BOARD_Z + a.pos_z.get()], Turn::along(f.0, f.1, f.2))
        }
        None => (ZERO, Turn::WORLD),
    }
}

// ---------------------------------------------------------------- handles
/// A flight's name: its slot and that slot's generation. The struct is empty to the scripts (TFTProjectileHandle has no
/// script fields): they only hand it on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    pub slot: i32,
    pub generation: i32,
}

impl Handle {
    /// the empty handle: slot -1, generation 0
    pub const NONE: Handle = Handle { slot: -1, generation: 0 };

    pub fn value(self) -> Value {
        st(&[("Slot", int(self.slot as i64)), ("Generation", int(self.generation as i64))])
    }

    pub fn of(v: &Value) -> Handle {
        match (v.get(n!("Slot")), v.get(n!("Generation"))) {
            (Value::Int(s), Value::Int(g)) => Handle { slot: s as i32, generation: g as i32 },
            _ => Handle::NONE,
        }
    }

    /// The scripts' own test of a handle: not the empty one.
    pub fn named(self) -> bool {
        self.generation != 0 && self.slot != -1
    }
}

/// What a flight tells (the event payload).
#[derive(Clone)]
pub struct Told {
    pub handle: Handle,
    /// its target actor, none when it is gone (a touch: the actor touched; a retarget: the new target)
    pub actor: Option<ObjRef>,
    pub place: V3,
    /// the X axis of its rotation
    pub forward: V3,
}

impl Told {
    /// the payload of nothing: no flight, no actor, the zero vector, forward (1, 0, 0)
    pub fn nothing() -> Told {
        Told { handle: Handle::NONE, actor: None, place: ZERO, forward: [1.0, 0.0, 0.0] }
    }

    /// The payload as the scripts get it.
    pub fn value(&self) -> Value {
        st(&[
            ("Handle", self.handle.value()),
            ("TargetActor", self.actor.clone().map_or(Value::None, Value::Obj)),
            ("Location", vector(self.place)),
            ("ForwardVector", vector(self.forward)),
        ])
    }
}

/// The delegates of a flight, all bound to its task (target check, arrived, destroyed, retargeted, overlap).
pub trait Hears {
    fn target_check(&self, w: &World, t: &Told);
    fn arrived(&self, w: &World, t: &Told);
    fn destroyed(&self, w: &World, t: &Told);
    fn retargeted(&self, w: &World, t: &Told);
    fn touched(&self, w: &World, t: &Told);
}

// ---------------------------------------------------------------- what may fly, and what a request holds
/// Is the movement mode one of the eight that can work from a record's numbers (each class exactly)?
pub fn flies_without_actor(cls: Name) -> bool {
    [
        n!("TFTFixedSpeedMovement"),
        n!("TFTFixedSpeedSplineMovement"),
        n!("TFTFixedSpeedWithHeightMovement"),
        n!("TFTAcceleratingMovement"),
        n!("TFTAcceleratingSplineMovement"),
        n!("TFTFixedTimeMovement"),
        n!("TFTFixedTimeSplineMovement"),
        n!("TFTFixedTimeWithHeightMovement"),
    ]
    .contains(&cls)
}

/// What SpawnProjectile is given (TFTProjectileParams): the timeline part's own ProjectileData with what the task wrote over
/// it. The numbers the part leaves alone come from the data asset (Params::number).
pub struct Params {
    /// the part's ProjectileData
    pub own: Value,
    /// ProjectileDataAsset
    pub data: Option<ObjRef>,
    /// Owner: what the flight never touches
    pub owner: Option<ObjRef>,
    pub source: Option<ObjRef>,
    /// SourceLocation and SourceRotation
    pub from: V3,
    pub from_turn: Turn,
    /// SourceOffset, TargetOffset: zero takes the asset's
    pub source_offset: V3,
    pub target_offset: V3,
    pub track_source: bool,
    pub target: Option<ObjRef>,
    /// TargetLocation
    pub to: V3,
    /// LifeSpan
    pub life: f32,
    /// the overlap delegate is bound
    pub touches: bool,
}

impl Params {
    fn asset(&self, key: Name) -> Value {
        self.data.as_ref().map_or(Value::None, |d| d.get_n(key))
    }

    /// The movement mode: the params', else the asset's.
    pub fn mode(&self, w: &World) -> Option<ObjRef> {
        let m = crate::natives_tft::soft(w, &self.own.get(n!("MovementMode")));
        m.as_obj().cloned().or_else(|| crate::natives_tft::soft(w, &self.asset(n!("MovementMode"))).as_obj().cloned())
    }

    /// Delay and Linger: the params' unless 0, else the asset's, at most 30, at least 0.
    fn wait(&self, key: Name) -> f32 {
        let own = self.own.get(key).f() as f32;
        let v = if own == 0.0 && self.data.is_some() { self.asset(key).f() as f32 } else { own };
        v.min(30.0).max(0.0)
    }

    /// LifeSpan: the params' unless it is the class's 30, else the asset's, at most 30, at least 0.
    fn lifespan(&self) -> f32 {
        let v = if self.life == 30.0 && self.data.is_some() { self.asset(n!("LifeSpan")).f() as f32 } else { self.life };
        v.min(30.0).max(0.0)
    }

    fn offset(own: V3, asset: Value) -> V3 {
        if own == ZERO { v3(&asset) } else { own }
    }

    /// The collision shape: the params' unless it is the class's own in every number, then the asset's.
    fn shape(&self) -> Shape {
        let own = self.own.get(n!("Shape"));
        let plain = own.is_none() || {
            let (e, r) = (own.get(n!("BoxExtent")), own.get(n!("Rotation")));
            getf(&own, "Shape", 0.0) == 0.0
                && v3(&e) == [50.0; 3]
                && getf(&own, "SphereRadius", 50.0) == 50.0
                && getf(&own, "CapsuleRadius", 50.0) == 50.0
                && getf(&own, "CapsuleHalfHeight", 100.0) == 100.0
                && [getf(&r, "Pitch", 0.0), getf(&r, "Yaw", 0.0), getf(&r, "Roll", 0.0)] == ZERO
        };
        let asset = self.asset(n!("CollisionShape"));
        Shape::of(if plain && !asset.is_none() { &asset } else { &own })
    }

    /// May this request be a flight without an actor?
    pub fn eligible(&self, mode: &ObjRef) -> bool {
        if !flies_without_actor(mode.cls) {
            return false;
        }
        // the travel effect's data channel (the params' with their flag, else the asset's with its flag when the params name
        // no TravelEffect), set when it names a channel asset; else there may be no Niagara TravelEffect at all
        let effect = self.own.get(n!("TravelEffect"));
        let channel = if self.own.get(n!("bUseTravelEffectDataChannel")).truthy() {
            self.own.get(n!("TravelEffectDataChannel"))
        } else if effect.is_none() && self.asset(n!("bUseTravelEffectDataChannel")).truthy() {
            self.asset(n!("TravelEffectDataChannel"))
        } else {
            Value::None
        };
        if channel.get(n!("NiagaraDataChannelAsset")).is_none() && !(effect.is_none() && self.asset(n!("TravelEffect")).is_none()) {
            return false;
        }
        let tagged = self.own.get(n!("TaggedEffects"));
        let tagged = if tagged.truthy() { tagged } else { self.asset(n!("TaggedEffects")) };
        // (the params' OnSpawn list and set-up function: the task binds neither)
        !tagged.truthy() && self.own.get(n!("SpringStiffness")).f() <= 0.0
    }
}

// ---------------------------------------------------------------- movement
/// How a flight goes (its mode's parameters). `turns`: bRotationFollowsVelocity. The arithmetic is the same as an actor
/// flight's, in three dimensions.
#[derive(Clone)]
pub enum Mode {
    /// TFTFixedSpeedMovement; with a height the arc of TFTFixedSpeedWithHeightMovement
    Speed { speed: f32, height: Option<f32>, turns: bool },
    /// TFTFixedTimeMovement, TFTFixedTimeWithHeightMovement (its PlusMinusRandomRollRadians and PlusMinusRandomHeight are 0
    /// in every object of 19.2's data)
    Timed { height: Option<f32>, turns: bool },
    /// TFTAcceleratingMovement: first speed, gain, top speed
    Gains { v0: f32, gain: f32, top: f32, turns: bool },
    /// the three spline modes
    Spline { curve: Rc<Curve>, pace: Pace, turns: bool },
}

#[derive(Clone, Copy)]
pub enum Pace {
    Speed(f32),
    Gains { v0: f32, gain: f32, top: f32 },
    /// by the share of its time; `even`: bUseConsistentSpeed
    Timed { even: bool },
}

pub struct Curve {
    keys: Vec<SplineKey>,
    mode: Value,
}

/// The time to cover a way: the first speed, the gain and the top speed single floats, the rest doubles.
fn gaining_time(way: f64, v0: f32, gain: f32, top: f32) -> f64 {
    if way <= 0.0 {
        return 0.0;
    }
    if gain <= 0.0 {
        return if v0 <= 0.0 { 0.0 } else { way / v0 as f64 };
    }
    if v0 < top {
        let t = ((top - v0) / gain) as f64;
        let d = v0 as f64 * t + (gain * 0.5) as f64 * t * t;
        if d < way {
            return (way - d) / top as f64 + t;
        }
    }
    let half = gain as f64 * 0.5;
    ((v0 as f64 * v0 as f64 + half * 4.0 * way).max(0.0).sqrt() - v0 as f64) / (half + half)
}

impl Mode {
    pub fn of(mode: &ObjRef) -> Option<Mode> {
        let f = |k: Name| mode.get_n(k).f() as f32;
        let turns = mode.get_n(n!("bRotationFollowsVelocity")).truthy();
        let curve = || Rc::new(Curve { keys: spline_keys(&Value::Obj(mode.clone())), mode: Value::Obj(mode.clone()) });
        Some(match mode.cls.as_str() {
            "TFTFixedSpeedMovement" => Mode::Speed { speed: f(n!("MoveSpeed")), height: None, turns },
            "TFTFixedSpeedWithHeightMovement" => Mode::Speed { speed: f(n!("MoveSpeed")), height: Some(f(n!("Height"))), turns },
            "TFTFixedTimeMovement" => Mode::Timed { height: None, turns },
            "TFTFixedTimeWithHeightMovement" => Mode::Timed { height: Some(f(n!("Height"))), turns },
            "TFTAcceleratingMovement" => Mode::Gains { v0: f(n!("InitialMoveSpeed")), gain: f(n!("Acceleration")), top: f(n!("MaxSpeed")), turns },
            "TFTFixedSpeedSplineMovement" => Mode::Spline { curve: curve(), pace: Pace::Speed(f(n!("MoveSpeed"))), turns },
            "TFTAcceleratingSplineMovement" => Mode::Spline { curve: curve(), pace: Pace::Gains { v0: f(n!("InitialSpeed")), gain: f(n!("Acceleration")), top: f(n!("MaxSpeed")) }, turns },
            "TFTFixedTimeSplineMovement" => Mode::Spline { curve: curve(), pace: Pace::Timed { even: mode.get_n(n!("bUseConsistentSpeed")).truthy() }, turns },
            _ => return None,
        })
    }

    /// its window follows from its way
    pub fn by_speed(&self) -> bool {
        !matches!(self, Mode::Timed { .. } | Mode::Spline { pace: Pace::Timed { .. }, .. })
    }

    /// Its end time from the way of now; nothing for a timed one.
    fn window(&self, i: &mut Move) {
        let way = sub(i.to, i.from);
        i.t1 = i.t0
            + match self {
                Mode::Speed { speed, .. } => len(way) / *speed as f64,
                Mode::Gains { v0, gain, top, .. } => gaining_time(len(way), *v0, *gain, *top),
                Mode::Spline { curve, pace, .. } => {
                    let l = spline_len(&curve.keys, spline_scale(&curve.mode, len(way)));
                    match pace {
                        Pace::Speed(v) => l as f64 / v.max(0.0001) as f64,
                        // (a slowing one's real end, or never when its speed is used up before)
                        Pace::Gains { v0, gain, top } => {
                            i.t1 = accelerated_end(i.t0, l as f64, *v0, *gain, *top);
                            return;
                        }
                        Pace::Timed { .. } => return,
                    }
                }
                Mode::Timed { .. } => return,
            };
    }

    /// Its place, rotation and arrived mark at the instance's time.
    fn evaluate(&self, i: &mut Move) {
        let way = sub(i.to, i.from);
        let share = i.share();
        let along = |k: f64| [i.from[0] + way[0] * k, i.from[1] + way[1] * k, i.from[2] + way[2] * k];
        match self {
            // toward the target point from the new place; within 1e-4 on every axis the last rotation stays
            Mode::Speed { height: None, turns, .. } => {
                i.place = along(share);
                let left = sub(i.to, i.place);
                if *turns && left.iter().any(|x| x.abs() > 9.999999747378752e-05) {
                    i.turn = Turn::along(left[0], left[1], left[2]);
                }
                i.arrived = share >= 0.99999999;
            }
            // toward the target point from the place of the update before
            Mode::Timed { height: None, turns } => {
                let left = sub(i.to, i.place);
                if *turns {
                    i.turn = Turn::along(left[0], left[1], left[2]);
                }
                i.place = along(share);
                i.arrived = share >= 0.99999999;
            }
            // a parabola over the straight way; along the velocity
            Mode::Speed { height: Some(h), turns, .. } | Mode::Timed { height: Some(h), turns } => {
                let h = *h as f64;
                i.place = along(share);
                if share < 1.0 {
                    i.place[2] += h + h * -4.0 * (share - 0.5) * (share - 0.5);
                }
                if *turns {
                    let span = i.t1 - i.t0;
                    i.turn = if span > 0.0001 { Turn::along(way[0] / span, way[1] / span, way[2] / span + (4.0 - 8.0 * share) * h / span) } else { Turn::WORLD };
                }
                i.arrived = share >= 0.99999999;
            }
            Mode::Gains { v0, gain, top, turns } => {
                let l = len(way) as f32;
                let dir = if l <= 1e-8 { ZERO } else { way.map(|x| x * (1.0 / l) as f64) };
                let gone = accelerated_straight((i.t - i.t0).max(0.0), *v0, *gain, *top).min(l as f64);
                i.place = add(i.from, dir.map(|x| x * gone));
                if *turns {
                    i.turn = Turn::along(dir[0], dir[1], dir[2]);
                }
                i.arrived = i.t1 - 1e-8 <= i.t;
                if i.arrived {
                    i.place = i.to;
                }
            }
            // the curve in the frame that points from the start to the target point
            Mode::Spline { curve, pace, turns } => {
                let scale = spline_scale(&curve.mode, len(way));
                let l = spline_len(&curve.keys, scale);
                let gone = match pace {
                    Pace::Speed(v) => (i.t - i.t0) * *v as f64,
                    Pace::Gains { v0, gain, top } => accelerated((i.t - i.t0).max(0.0), *v0, *gain, *top),
                    Pace::Timed { .. } => share * l as f64,
                };
                let u = match pace {
                    Pace::Timed { even: false } => share as f32,
                    _ => spline_param(&curve.keys, scale, if l as f64 <= gone { l } else { gone as f32 }),
                };
                let (p, t) = on_curve(&curve.keys, scale, u, way);
                i.place = add(i.from, p);
                if *turns {
                    i.turn = Turn::along(t[0], t[1], t[2]);
                }
                i.arrived = match pace {
                    Pace::Timed { .. } => share >= 0.99999999,
                    _ => l as f64 - 1e-8 <= gone,
                };
            }
        }
    }

    /// A new target: the four straight modes move the start point so that the way to the new target passes through the
    /// present place at the share flown, the speed ones with a new window; and the first arrival reported after it is
    /// dropped. The accelerating one and the splines have none.
    fn new_target(&self, i: &mut Move) {
        let (height, timed) = match self {
            Mode::Speed { height, .. } => (height.map(|h| h as f64), false),
            Mode::Timed { height, .. } => (height.map(|h| h as f64), true),
            _ => return,
        };
        i.sourced = false;
        let share = i.share();
        let left = 1.0 - share;
        i.track = false;
        i.reaimed = true;
        if left <= 0.0 {
            i.from = i.place;
            i.arrived = false;
            return;
        }
        let mut at = i.place;
        if let Some(h) = height {
            at[2] += h * -4.0 * share * left;
        }
        i.from = if timed && height.is_none() {
            let k = 1.0 / left;
            [0, 1, 2].map(|a| i.to[a] - (i.to[a] - at[a]) * k)
        } else if left > if timed { 9.999999747378752e-05 } else { 0.0 } {
            let k = 1.0 / left;
            [0, 1, 2].map(|a| (at[a] - i.to[a] * share) * k)
        } else {
            at
        };
        let span = match self {
            Mode::Speed { speed, .. } => len(sub(i.to, i.from)) / *speed as f64,
            Mode::Timed { height: Some(_), .. } => i.t1 - i.t0,
            _ => return,
        };
        i.t0 = i.t - share * span;
        i.t1 = span + i.t0;
    }
}

/// A flight's movement instance.
#[derive(Clone, Copy)]
pub struct Move {
    /// StartTime and EndTime
    pub t0: f64,
    pub t1: f64,
    /// start point and target point
    pub from: V3,
    pub to: V3,
    /// it knows its source actor; bTrackSourceActor
    sourced: bool,
    pub track: bool,
    easing: u8,
    /// arrived; re-aimed (the next arrival is dropped)
    pub arrived: bool,
    pub reaimed: bool,
    /// the eased time of its last update and the clock of it
    t: f64,
    now: f64,
    /// what the last update wrote
    pub place: V3,
    pub turn: Turn,
}

impl Move {
    /// The share of its window flown at its last update, 0 to 1.
    fn share(&self) -> f64 {
        let span = self.t1 - self.t0;
        let k = if span.abs() <= 1e-8 { if self.t < self.t1 { 0.0 } else { 1.0 } } else { (self.t - self.t0) / span };
        k.min(1.0).max(0.0)
    }
}

// ---------------------------------------------------------------- shapes and touches
/// A flight's collision shape, half sizes and radii single floats of at least 1e-4 (a box's height as it is).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Box { x: f64, y: f64, z: f64 },
    Ball(f64),
    Capsule { radius: f64, half: f64 },
}

impl Shape {
    /// (No collision shape of 19.2's data has a rotation of its own: every one's Rotation is zero.)
    fn of(v: &Value) -> Shape {
        let least = |x: f64| (x as f32).max(0.0001) as f64;
        match getf(v, "Shape", 0.0) as i64 {
            2 => Shape::Capsule { radius: least(getf(v, "CapsuleRadius", 50.0)), half: getf(v, "CapsuleHalfHeight", 100.0) as f32 as f64 },
            1 => Shape::Ball(least(getf(v, "SphereRadius", 50.0))),
            _ => {
                let e = v.get(n!("BoxExtent"));
                Shape::Box { x: least(getf(&e, "X", 50.0)), y: least(getf(&e, "Y", 50.0)), z: getf(&e, "Z", 50.0) as f32 as f64 }
            }
        }
    }

    /// Its outline on the ground, lying as `r`: the half sizes of a rectangle along its heading and across it, and how far
    /// its edge is rounded. THE PITCH COUNTS: a box that comes down on its target reaches X cos p + Z sin p ahead. A unit's
    /// capsule is 1500 tall, so its height decides nothing.
    fn outline(&self, r: Turn) -> ((f64, f64), f64) {
        let (sp, cp) = (r.pitch.sin().abs(), r.pitch.cos().abs());
        match *self {
            Shape::Box { x, y, z } => ((x * cp + z * sp, y), 0.0),
            Shape::Ball(r) => ((0.0, 0.0), r),
            Shape::Capsule { radius, half } => (((half - radius).max(0.0) * sp, 0.0), radius),
        }
    }

    /// Where on the way from `a` to `b`, lying as `r`, it meets a unit of capsule radius `unit` at p: the distance gone along
    /// the ground, negative for one it held from the start (natives_tft box_on_way, ball_on_way).
    fn on_way(&self, p: (f64, f64), unit: f64, a: V3, b: V3, r: Turn) -> Option<f64> {
        let (half, round) = self.outline(r);
        if half == (0.0, 0.0) && (a[0], a[1]) != (b[0], b[1]) {
            return ball_on_way(p, (a[0], a[1]), (b[0], b[1]), round + unit);
        }
        box_on_way((p.0 - a[0], p.1 - a[1]), (b[0] - a[0], b[1] - a[1]), (r.x, r.y), half, round + unit)
    }

    /// Does it hold the unit where it stands (the overlap question: a single float, with the slack of the longest side of the
    /// two shapes' boxes)?
    fn at(&self, p: (f64, f64), unit: f64, at: V3, r: Turn) -> bool {
        let (half, round) = self.outline(r);
        let side = 2.0
            * match *self {
                Shape::Box { x, y, z } => x.max(y).max(z),
                Shape::Ball(r) => r,
                Shape::Capsule { half, .. } => half,
            };
        let gap = rect_distance((p.0 - at[0], p.1 - at[1]), (r.x, r.y), half);
        (gap as f32) < (round + unit + 1e-6 * side.max(1500.0 / UNIT_RADIUS * unit)) as f32
    }
}

/// The overlap entry of a flight that asks for touches.
struct Touch {
    shape: Shape,
    /// where its last pass left it
    at: V3,
    owner: Option<ObjRef>,
    /// whom it has told already
    told: Vec<ObjRef>,
}

// ---------------------------------------------------------------- the records
/// A flight's states: 3 fired and waiting, 4 flying, 5 arrived, 7 lingering, 9 destroyed.
pub const FIRED: u8 = 3;
pub const FLYING: u8 = 4;
const ARRIVED: u8 = 5;
const LINGERS: u8 = 7;
const DESTROYED: u8 = 9;

/// One record (TFTProjectileRecord).
pub struct Flight {
    pub handle: Handle,
    pub data: Option<ObjRef>,
    mode: Mode,
    pub src: RefCell<Option<ObjRef>>,
    pub tgt: RefCell<Option<ObjRef>>,
    src_offset: V3,
    tgt_offset: V3,
    /// fire clock, Delay, LifeSpan, Linger, stop clock: single floats
    pub clock: f32,
    pub delay: f32,
    pub life: Cell<f32>,
    linger: f32,
    stopped: Cell<f32>,
    pub state: Cell<u8>,
    pub i: Cell<Move>,
    /// the delegate entry; none once its task has let go of it
    ears: RefCell<Option<Weak<dyn Hears>>>,
    touch: RefCell<Option<Touch>>,
    /// a place holder for another board's flight (Elsewhere): its number there
    elsewhere: Option<u32>,
    /// the fight's frame it was made in, and whether its place in the list is settled (Flights::settle)
    born: i64,
    settled: Cell<bool>,
}

/// A flight that joined the list in a given frame: another board's by its number, one of this board's by who threw it
#[derive(Clone)]
enum Joined {
    Beside(u32),
    Own(Name),
}

/// What a given frame did with the other boards' flights.
struct Elsewhere {
    /// the frame's new flights in the order they joined the list
    joined: Vec<Joined>,
    /// so many of them surely before the frame's pass
    before: usize,
    /// the ones that ended in the pass, each with the rear feather it threw first
    ends: Vec<(u32, Option<u32>)>,
}

impl Flight {
    /// Its deadline: fire clock + Delay + LifeSpan, summed in doubles.
    fn deadline(&self) -> f64 {
        self.clock as f64 + self.delay as f64 + self.life.get() as f64
    }

    pub fn told(&self) -> Told {
        let i = self.i.get();
        Told { handle: self.handle, actor: self.tgt.borrow().clone().filter(there), place: i.place, forward: ahead(i.turn) }
    }

    /// One of this world, no place holder for another board's.
    pub fn is_own(&self) -> bool {
        self.elsewhere.is_none()
    }

    fn hears(&self) -> Option<Rc<dyn Hears>> {
        self.ears.borrow().as_ref().and_then(|e| e.upgrade())
    }

    /// Its ends looked up again: the start only with bTrackSourceActor, the target point while its actor is there.
    fn look_up(&self, i: &mut Move) {
        if i.track {
            if let Some(s) = self.src.borrow().as_ref().filter(|s| there(s)) {
                i.from = point_on(s, self.src_offset);
            }
        }
        if let Some(t) = self.tgt.borrow().as_ref().filter(|t| there(t)) {
            i.to = point_on(t, self.tgt_offset);
        }
    }
}

/// An actor's root with an offset applied in it (every root's scale is 1).
fn point_on(o: &ObjRef, offset: V3) -> V3 {
    let (p, r) = root(o);
    if offset == ZERO { p } else { add(p, turned(r, offset)) }
}

/// The world's flights without an actor. ONE list for every board of the world: a flight that ends on one board moves the
/// last record of the whole list into its place.
#[derive(Default)]
pub struct Flights {
    list: RefCell<Vec<Rc<Flight>>>,
    /// each slot's place in the list (-1 free) and its generation
    slots: RefCell<Vec<(i32, i32)>>,
    /// the free slots, the one freed last on top
    free: RefCell<Vec<i32>>,
    /// the other boards of a fight played on its own, by frame; the last frame taken; what is left of its joining; whether
    /// the pass runs
    beside: RefCell<HashMap<i64, Elsewhere>>,
    taken: Cell<Option<i64>>,
    rest: RefCell<Vec<Joined>>,
    passing: Cell<bool>,
}

pub fn flights(w: &World) -> Rc<Flights> {
    w.part::<Flights>("flights without an actor")
}

impl Flights {
    /// The records in the list's order.
    pub fn list(&self) -> Vec<Rc<Flight>> {
        self.list.borrow().clone()
    }

    /// None of this world's own (a place holder keeps nothing going).
    pub fn none(&self) -> bool {
        self.list.borrow().iter().all(|f| f.elsewhere.is_some())
    }

    /// A fight played on its own holds the flights of the round's other boards in the list (its data's "flights_elsewhere"):
    /// places only, which touch and tell nobody, taken and left as given, so that this board's are walked in the game's order.
    pub fn play_beside(&self, w: &World, rows: &serde_json::Value) {
        let mut beside = self.beside.borrow_mut();
        beside.clear();
        self.taken.set(None);
        let number = |v: &serde_json::Value| v.as_u64().map(|n| n as u32);
        for r in rows.as_array().into_iter().flatten() {
            let (Some(at), Some(joined), Some(ends)) = (r[0].as_i64(), r[1].as_array(), r[3].as_array()) else { continue };
            let e = beside.entry(at).or_insert_with(|| Elsewhere { joined: Vec::new(), before: 0, ends: Vec::new() });
            e.joined.extend(joined.iter().map(|v| number(v).map_or_else(|| Joined::Own(Name::new(v.as_str().unwrap_or(""))), Joined::Beside)));
            e.before += r[2].as_u64().unwrap_or(0) as usize;
            e.ends.extend(ends.iter().filter_map(|x| Some((number(&x[0])?, number(&x[1])))));
        }
        if !beside.is_empty() {
            w.handle_projectiles(pass);
        }
    }

    /// Before a pass: what joined the list since the last one stands in the order given, the other boards' among it.
    /// (This world's own were made in this frame before the pass, or in the last one after it.)
    fn settle(&self, frame: i64) {
        if self.beside.borrow().is_empty() {
            return;
        }
        let new: Vec<Rc<Flight>> = {
            let mut list = self.list.borrow_mut();
            let n = list.iter().rposition(|f| f.settled.get()).map_or(0, |i| i + 1);
            list.split_off(n)
        };
        let (late, early): (Vec<_>, Vec<_>) = new.into_iter().partition(|f| f.born < frame);
        let rest = std::mem::take(&mut *self.rest.borrow_mut());
        self.join(&rest, late, frame);
        let beside = self.beside.borrow();
        // (past the given frames the number stands still: each is taken once)
        let entry = beside.get(&frame).filter(|_| self.taken.replace(Some(frame)) != Some(frame));
        let (joined, before) = entry.map_or((&[][..], 0), |e| (&e.joined[..], e.before));
        // as many of this board's as were made now came before the pass, and what the given order has between them
        let own = joined.iter().enumerate().filter(|x| matches!(x.1, Joined::Own(_))).map(|x| x.0 + 1).take(early.len()).last().unwrap_or(0);
        let cut = before.max(own);
        *self.rest.borrow_mut() = joined[cut..].to_vec();
        self.join(&joined[..cut], early, frame);
    }

    fn join(&self, order: &[Joined], mut own: Vec<Rc<Flight>>, frame: i64) {
        let thrown_by = |f: &Rc<Flight>, who: Name| f.src.borrow().as_ref().and_then(crate::asc::actor_ext).is_some_and(|e| e.actor().unwrap().key == who);
        for x in order {
            match x {
                Joined::Beside(n) => self.hold(*n, frame),
                // (its thrower's next one)
                Joined::Own(who) => {
                    if let Some(i) = own.iter().position(|f| who.as_str().is_empty() || thrown_by(f, *who)) {
                        self.put(own.remove(i));
                    }
                }
            }
        }
        own.into_iter().for_each(|f| self.put(f));
    }

    fn put(&self, f: Rc<Flight>) {
        f.settled.set(true);
        self.slots.borrow_mut()[f.handle.slot as usize].0 = self.list.borrow().len() as i32;
        self.list.borrow_mut().push(f);
    }

    /// A slot for a new record and its handle.
    fn new_handle(&self) -> Handle {
        let mut slots = self.slots.borrow_mut();
        let slot = self.free.borrow_mut().pop().unwrap_or_else(|| {
            slots.push((-1, 1));
            slots.len() as i32 - 1
        });
        Handle { slot, generation: slots[slot as usize].1 }
    }

    /// A place for another board's flight.
    fn hold(&self, number: u32, frame: i64) {
        let still = Move { t0: 0.0, t1: 0.0, from: ZERO, to: ZERO, sourced: false, track: false, easing: 0, arrived: false, reaimed: false, t: 0.0, now: 0.0, place: ZERO, turn: Turn::WORLD };
        self.put(Rc::new(Flight {
            handle: self.new_handle(),
            data: None,
            mode: Mode::Timed { height: None, turns: false },
            src: RefCell::default(),
            tgt: RefCell::default(),
            src_offset: ZERO,
            tgt_offset: ZERO,
            clock: 0.0,
            delay: 0.0,
            life: Cell::new(0.0),
            linger: 0.0,
            stopped: Cell::new(0.0),
            state: Cell::new(FLYING),
            i: Cell::new(still),
            ears: RefCell::default(),
            touch: RefCell::default(),
            elsewhere: Some(number),
            born: frame,
            settled: Cell::new(true),
        }));
    }

    pub fn find(&self, h: Handle) -> Option<Rc<Flight>> {
        if h.slot < 0 || h.generation == 0 {
            return None;
        }
        let (at, generation) = *self.slots.borrow().get(h.slot as usize)?;
        if generation != h.generation || at < 0 {
            return None;
        }
        self.list.borrow().get(at as usize).cloned()
    }

    /// SpawnProjectile: a request that may not fly without an actor gives the empty handle. The new record stands at its
    /// start until the next pass and has told nothing.
    pub fn spawn(&self, w: &World, p: &Params, ears: Weak<dyn Hears>) -> Handle {
        let Some((mode, how)) = p.mode(w).filter(|m| p.eligible(m)).and_then(|m| Mode::of(&m).map(|h| (m, h))) else {
            w.emit("flight refused", || serde_json::json!({"data": p.data.as_ref().map(|d| d.name.as_str())}));
            return Handle::NONE;
        };
        crate::vm::note_live("movement mode", mode.cls.as_str());
        w.handle_projectiles(pass);
        let (src, tgt) = (p.source.clone().filter(there), p.target.clone().filter(there));
        let (src_offset, tgt_offset) = (Params::offset(p.source_offset, p.asset(n!("SourceOffset"))), Params::offset(p.target_offset, p.asset(n!("TargetOffset"))));
        // the start: the place given, else the source's root with the offset; a place without a rotation takes the source's
        let (from, turn) = match &src {
            Some(s) if p.from == ZERO => (point_on(s, src_offset), root(s).1),
            Some(s) if p.from_turn.same(&Turn::WORLD) => (p.from, root(s).1),
            _ => (p.from, p.from_turn),
        };
        let to = tgt.as_ref().map_or(p.to, |t| point_on(t, tgt_offset));
        // the params' StartTime when above 0, else the clock, a single float
        let start = p.own.get(n!("StartTime")).f() as f32;
        let clock = if start > 0.0 { start } else { w.now.get() as f32 };
        let (delay, life) = (p.wait(n!("Delay")), p.lifespan());
        let t0 = clock as f64 + delay as f64;
        let mut i = Move {
            t0,
            t1: t0 + life as f64,
            from,
            to,
            sourced: src.is_some(),
            track: p.track_source,
            easing: p.own.get(n!("Easing")).i() as u8,
            arrived: false,
            reaimed: false,
            t: clock as f64,
            now: clock as f64,
            place: from,
            turn,
        };
        if how.by_speed() {
            how.window(&mut i);
        }
        let handle = self.new_handle();
        let mut list = self.list.borrow_mut();
        self.slots.borrow_mut()[handle.slot as usize].0 = list.len() as i32;
        let touch = p.touches.then(|| Touch { shape: p.shape(), at: from, owner: p.owner.clone().filter(there), told: Vec::new() });
        list.push(Rc::new(Flight {
            handle,
            data: p.data.clone(),
            mode: how,
            src: RefCell::new(src),
            tgt: RefCell::new(tgt),
            src_offset,
            tgt_offset,
            clock,
            delay,
            life: Cell::new(life),
            linger: p.wait(n!("Linger")),
            stopped: Cell::new(0.0),
            state: Cell::new(FIRED),
            i: Cell::new(i),
            ears: RefCell::new(Some(ears)),
            touch: RefCell::new(touch),
            elsewhere: None,
            born: frame_of(w),
            // (one made in the pass, a rear feather, keeps the place it takes there)
            settled: Cell::new(self.passing.get()),
        }));
        handle
    }

    /// The delegates and overlap entries of a task's flights are taken out: they fly on, nobody hears them and they touch
    /// nothing.
    pub fn unbind(&self, h: Handle) {
        if let Some(f) = self.find(h) {
            f.ears.borrow_mut().take();
            f.touch.borrow_mut().take();
        }
    }

    /// A flight's end: false for an unknown handle. Its delegates go first, then its record: the last one of the list takes
    /// its place, its slot gets the next generation and goes on top of the free ones; only then it is told, so a listener
    /// that asks the handle finds nothing.
    pub fn destroy(&self, w: &World, h: Handle, tell: bool) -> bool {
        let Some(f) = self.find(h) else { return false };
        f.state.set(DESTROYED);
        let told = f.told();
        let ears = f.ears.borrow_mut().take().and_then(|e| e.upgrade());
        f.touch.borrow_mut().take();
        {
            let (mut list, mut slots) = (self.list.borrow_mut(), self.slots.borrow_mut());
            let (at, generation) = slots[h.slot as usize];
            list.swap_remove(at as usize);
            if let Some(moved) = list.get(at as usize) {
                slots[moved.handle.slot as usize].0 = at;
            }
            slots[h.slot as usize] = (-1, if generation == i32::MAX { 1 } else { generation + 1 });
            self.free.borrow_mut().push(h.slot);
        }
        if let Some(e) = ears.filter(|_| tell) {
            e.destroyed(w, &told);
        }
        true
    }

    /// A new target; `place` is the target point when there is no actor. False for an unknown handle or a flight that has
    /// arrived.
    pub fn retarget(&self, w: &World, h: Handle, place: V3, actor: Option<&ObjRef>) -> bool {
        let Some(f) = self.find(h) else { return false };
        if f.state.get() > FLYING {
            return false;
        }
        let actor = actor.filter(|a| there(a));
        let same = actor.is_some_and(|a| f.tgt.borrow().as_ref().is_some_and(|t| Rc::ptr_eq(a, t)));
        if !same {
            *f.tgt.borrow_mut() = actor.cloned();
            let mut i = f.i.get();
            i.to = actor.map_or(place, |a| point_on(a, f.tgt_offset));
            let span = i.t1 - i.t0;
            if f.state.get() != FIRED {
                // its share of the way with the window of before; one that has arrived is whole
                let whole = i.arrived || i.share() >= 1.0;
                f.mode.new_target(&mut i);
                if whole {
                    i.from = i.place;
                    i.sourced = false;
                    i.track = false;
                    i.reaimed = false;
                    i.t0 = i.now;
                    i.t = i.now;
                }
                if !i.sourced {
                    f.src.borrow_mut().take();
                }
            }
            if f.mode.by_speed() {
                f.mode.window(&mut i);
            } else if f.state.get() != FIRED {
                i.t1 = i.t1.max(i.t0 + span);
            }
            // the deadline never cuts it: LifeSpan raised to its new window, the next float up
            let needs = i.t1 - f.clock as f64 - f.delay as f64;
            if f.life.get() > 0.0 && (f.life.get() as f64) < needs {
                let up = needs as f32;
                f.life.set(if (up as f64) < needs { f32::from_bits(up.to_bits() + 1) } else { up });
            }
            i.arrived = false;
            f.i.set(i);
            if let (Some(a), Some(t)) = (actor, f.touch.borrow_mut().as_mut()) {
                t.told.retain(|x| !Rc::ptr_eq(x, a));
            }
        }
        if let Some(e) = f.hears() {
            let told = Told { handle: h, actor: actor.cloned(), place: actor.map_or(place, |a| root(a).0), forward: ahead(f.i.get().turn) };
            e.retargeted(w, &told);
        }
        true
    }

    /// One flight's step of the frame's pass.
    fn step(&self, w: &World, h: Handle, now: f64) {
        let Some(f) = self.find(h) else { return };
        if let Some(n) = f.elsewhere {
            let frame = frame_of(w);
            let end = self.beside.borrow().get(&frame).and_then(|e| e.ends.iter().find(|x| x.0 == n).copied());
            if let Some((_, thrown)) = end {
                if let Some(t) = thrown {
                    self.hold(t, frame);
                }
                self.destroy(w, h, false);
            }
            return;
        }
        if f.state.get() == FIRED {
            if f.life.get() > 0.0 && now > f.deadline() {
                self.destroy(w, h, true);
                return;
            }
            // StartTime holds the fire clock cut to a FLOAT: rounded up it lies above the clock of its own frame
            if now < f.i.get().t0 {
                return;
            }
            f.state.set(FLYING);
        }
        if f.state.get() == FLYING {
            let mut i = f.i.get();
            f.look_up(&mut i);
            f.mode.window(&mut i);
            let end = f.deadline();
            let t = if f.life.get() > 0.0 && end <= now { end } else { now };
            i.t = i.t0 + eased_percent(t, i.t0, i.t1, i.easing) * (i.t1 - i.t0);
            i.now = now;
            f.mode.evaluate(&mut i);
            f.i.set(i);
            if f.touch.borrow().is_some() && !self.touches(w, &f) {
                return;
            }
            let i = f.i.get();
            if i.reaimed {
                if i.arrived {
                    f.i.set(Move { arrived: false, reaimed: false, ..i });
                }
            } else if i.arrived {
                // its target is looked at first: turned to another one it has not arrived
                if let Some(e) = f.hears() {
                    e.target_check(w, &f.told());
                    if self.find(h).is_none() || !f.i.get().arrived {
                        return;
                    }
                }
                f.state.set(ARRIVED);
                if let Some(e) = f.hears() {
                    e.arrived(w, &f.told());
                }
                if self.find(h).is_none() {
                    return;
                }
                if f.linger <= 0.0 {
                    self.destroy(w, h, true);
                    return;
                }
                f.state.set(LINGERS);
                f.stopped.set(now as f32);
            }
        }
        let over = match f.state.get() {
            FLYING => f.life.get() > 0.0 && f.deadline() < now,
            LINGERS => f.stopped.get() as f64 + f.linger as f64 <= now,
            _ => false,
        };
        if over {
            self.destroy(w, h, true);
        }
    }

    /// What a flight touches: its shape swept from where the last pass left it to its new place against the units' capsules,
    /// or asked where it stands when it did not move (1e-4 on every axis); the first ones it held from the start, the deepest
    /// first, then by the distance gone as a single float. Each unit is told once. False when a listener ended the flight.
    /// (Equal distances keep the boards' order. No tie can show with today's data: a feather hears its own target only.)
    fn touches(&self, w: &World, f: &Rc<Flight>) -> bool {
        let i = f.i.get();
        let hits: Vec<(ObjRef, V3)> = {
            let mut touch = f.touch.borrow_mut();
            let Some(t) = touch.as_mut() else { return true };
            let from = std::mem::replace(&mut t.at, i.place);
            let way = sub(i.place, from);
            let moved = way.iter().any(|x| x.abs() > 9.999999747378752e-05);
            let (flat, whole) = ((way[0] * way[0] + way[1] * way[1]).sqrt(), len(way));
            let mut met: Vec<(f32, ObjRef)> = Vec::new();
            let boards: Vec<Rc<crate::world::Board>> = w.boards.borrow().clone();
            for b in &boards {
                let units = b.overlap_candidates(w).into_iter().filter(collides).map(|u| (actor_ext(&u).and_then(|e| e.actor().map(|a| a.pos.get())).unwrap_or((0.0, 0.0)), u));
                for (p, u) in units.chain(crate::augments::board_props(w, b)) {
                    if t.owner.as_ref().is_some_and(|o| Rc::ptr_eq(o, &u)) || t.told.iter().any(|x| Rc::ptr_eq(x, &u)) || !there(&u) {
                        continue;
                    }
                    if !moved {
                        if t.shape.at(p, capsule(&u), i.place, i.turn) {
                            met.push((0.0, u));
                        }
                    } else if let Some(d) = t.shape.on_way(p, capsule(&u), from, i.place, i.turn) {
                        // along the three-dimensional way, as the sweep counts it
                        let d = if d > 0.0 && flat > 0.0 { d * whole / flat } else { d };
                        met.push((d as f32, u));
                    }
                }
            }
            met.sort_by(|a, b| a.0.total_cmp(&b.0));
            met.into_iter()
                .map(|(d, u)| {
                    t.told.push(u.clone());
                    // where the middle of the shape stands at the touch
                    let k = if moved { (d.max(0.0) / whole as f32) as f64 } else { 1.0 };
                    (u, add(from, way.map(|x| x * k)))
                })
                .collect()
        };
        let forward = ahead(i.turn);
        for (u, place) in hits {
            match f.touch.borrow_mut().as_mut() {
                None => return true,
                // put in again right before it is told: one that an earlier listener made the new target is told now, and once
                Some(t) => {
                    if !t.told.iter().any(|x| Rc::ptr_eq(x, &u)) {
                        t.told.push(u.clone());
                    }
                }
            }
            if let Some(e) = f.hears() {
                e.touched(w, &Told { handle: f.handle, actor: Some(u), place, forward });
            }
            if self.find(f.handle).is_none() {
                return false;
            }
        }
        true
    }
}

/// The frame's pass (World::handle_projectiles): every flight of a copy of the list's handles; one fired in it waits for
/// the next frame, one ended in it is skipped.
pub fn pass(w: &World) {
    let all = flights(w);
    all.settle(frame_of(w));
    let handles: Vec<Handle> = all.list.borrow().iter().map(|f| f.handle).collect();
    all.passing.set(true);
    for h in handles {
        all.step(w, h, w.now.get());
    }
    all.passing.set(false);
}

/// The fight's frame.
fn frame_of(w: &World) -> i64 {
    w.part::<crate::world::TickOrder>("tick order").cur.get()
}

pub fn register(w: &mut World) {
    // RetargetProjectileToActor: false for a null, garbage or pooled actor
    reg(w, &["TFTActorlessProjectileSubsystem::RetargetProjectileToActor"], |w, _, a| {
        let h = Handle::of(&arg(a, 0));
        let Value::Obj(t) = arg(a, 1) else { return b(false) };
        b(h.named() && there(&t) && flights(w).retarget(w, h, root(&t).0, Some(&t)))
    });
}
