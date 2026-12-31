//! Unreal's Blueprint standard library as the game's scripts use it: KismetMathLibrary, KismetArrayLibrary,
//! BlueprintMapLibrary, BlueprintSetLibrary, KismetStringLibrary, KismetTextLibrary and the plain-value parts of
//! KismetSystemLibrary.

use std::cell::RefCell;
use crate::fx::HashMap;
use std::rc::Rc;

use crate::board::py_hypot;
use crate::latent::Wait;
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::vm::Ctx;
use crate::world::{Timer, World};

pub fn i32w(v: i64) -> i64 {
    (v as u64 & 0xFFFF_FFFF) as u32 as i32 as i64
}

fn name_lower(v: &Value) -> String {
    match v {
        Value::None => "none".into(),
        other => pstr(other).to_lowercase(),
    }
}

/// A fight can be played with given draws in place of the world's own random numbers. These are the damage code's
/// dice: by unit and kind (0 a damage crit, 1 a dodge, 2 a heal crit, 3 a shield crit), the draws and how many are
/// used. asc.rs draw_of takes a unit's next one of a kind; past the given ones, the world's own.
#[derive(Default)]
pub struct DrawScript(pub RefCell<HashMap<(Name, u64), (Vec<u64>, usize)>>);

/// Given results of the script library's random functions: by (owner, kind) the results and how many are used.
/// krand_of takes the calling script owner's next one of a kind; past the given ones, the world's own draw. Kinds: 0
/// RandomFloat, 1 RandomFloatInRange (a float's bits), 2 RandomInteger, 3 RandomIntegerInRange, 4 RandomBool.
#[derive(Default)]
pub struct KrandScript(pub RefCell<HashMap<(Name, u64), (Vec<u64>, usize)>>);

/// The owner a script's given results go under: the ability's owner's key; for a trait's script (one trait actor per
/// team) "team{t}|script class".
fn krand_key(c: &Ctx) -> Option<Name> {
    let caller = c.caller.as_ref()?;
    let asc = crate::asc::ability_of(caller)?.asc();
    let owner = asc.owner();
    if let Some(k) = trait_key(&owner, caller) {
        return Some(k);
    }
    // an item's script: "holder|script class" (as queue_key)
    if let Some(it) = crate::items::item_of(&owner) {
        let holder = it.held_by().as_ref().and_then(crate::asc::actor_ext).and_then(|e| e.actor().map(|a| a.key))?;
        return Some(Name::new(&format!("{holder}|{}", caller.cls)));
    }
    Some(asc.owner_key())
}

/// "team{t}|script class" for a script whose owner is a trait actor.
fn trait_key(owner: &ObjRef, caller: &ObjRef) -> Option<Name> {
    if owner.cls != crate::n!("TFTTrait") {
        return None;
    }
    let team = crate::asc::actor_ext(owner)?.actor()?.team.get();
    Some(Name::new(&format!("team{team}|{}", caller.cls)))
}

/// the kind of the RandomBoolWithWeight rolls of scripts other than GA_AutoAttack_C
pub const KRAND_WROLL: u64 = 5;

fn krand_of(w: &World, c: &Ctx, kind: u64) -> Option<u64> {
    let ks = w.part::<KrandScript>("krand script");
    let mut m = ks.0.borrow_mut();
    // nothing given: the world's own draw; when every draw must be given (draw_strict) an empty queue is a missing
    // draw (draw_audit.rs)
    if m.is_empty() && !w.draw_strict.get() {
        return None;
    }
    let key = krand_key(c)?;
    static SHOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let show = *SHOW.get_or_init(|| std::env::var("FE_KRANDS").is_ok());
    let got = crate::draw_audit::take(w, "krand", (key, kind), m.get_mut(&(key, kind)).map(|(l, u)| (&*l, u)));
    if show {
        eprintln!("KRAND {:.3} {key} kind {kind} = {got:?} ({})", w.now.get(), c.caller.as_ref().map_or("?", |o| o.cls.as_str()));
    }
    got
}

/// Given rand() values of whole calls: by ("unit|script class", kind) the calls in order, each its rand() values, and
/// how many calls are used. Kinds: the QUEUE_ constants below.
#[derive(Default)]
pub struct QueueScript(pub RefCell<HashMap<(Name, u64), (Vec<Vec<u64>>, usize)>>);

pub const QUEUE_TIMER: u64 = 0;
pub const QUEUE_VECTOR: u64 = 1;
pub const QUEUE_SHUFFLE: u64 = 2;
pub const QUEUE_PERIMETER: u64 = 3;
/// KismetArrayLibrary::Array_Random
pub const QUEUE_ARRAY_RANDOM: u64 = 4;
/// TFTDataSubsystem::PickDataTableResultFromDataTable
pub const QUEUE_TABLE_PICK: u64 = 5;
/// TFTDataSubsystem::PickFromDataTable and PickSingleRowFromDataTable (the same weighted pick)
pub const QUEUE_PICK_FROM_TABLE: u64 = 6;
pub const QUEUE_PICK_SINGLE_ROW: u64 = 7;
/// A timeline's TFTRandomGroupCondition pick: key "unit|ChronoDef", its one value the picked Tracks index (chrono.rs
/// Player::random_pick)
pub const QUEUE_RGROUP: u64 = 20;

/// The given draws of the table pick running now: tables::pick takes its weighted draws from them in order; None: the
/// world's own draws
#[derive(Default)]
pub struct TablePickDraws(pub RefCell<Option<(Vec<u64>, usize)>>);

/// Whether the fight's draws, or some of them, are given ones.
pub fn replays_a_record(w: &World) -> bool {
    w.draw_strict.get() || !w.part::<KrandScript>("krand script").0.borrow().is_empty() || !w.part::<QueueScript>("queue script").0.borrow().is_empty()
}

/// The queue key of a calling script: "unit|script class", the unit being the ability's owner, or for an item's
/// ability (the item has its own ability system) the item's holder; a script that is no ability: its outer (its
/// actor's key, else its name).
pub fn queue_key(c: &Ctx) -> Option<Name> {
    let caller = c.caller.as_ref()?;
    let actor_key = |o: &ObjRef| crate::asc::actor_ext(o).and_then(|e| e.actor().map(|a| a.key));
    let unit = match crate::asc::ability_of(caller) {
        Some(ab) => {
            let owner = ab.asc().owner();
            if let Some(k) = trait_key(&owner, caller) {
                return Some(k);
            }
            match crate::items::item_of(&owner) {
                Some(it) => actor_key(&it.held_by()?)?,
                None => ab.asc().owner_key(),
            }
        }
        None => {
            let o = caller.outer()?;
            actor_key(&o).unwrap_or(o.name)
        }
    };
    Some(Name::new(&format!("{unit}|{}", caller.cls)))
}

/// The rand() values given for the calling script's next call of a queue kind. None: nothing is given (the world's
/// own draws), or, when every draw must be given (draw_strict), a missing draw (flagged by draw_audit::take_call; the
/// caller then draws from World::rand_raw).
pub fn queue_of(w: &World, c: &Ctx, kind: u64) -> Option<Vec<u64>> {
    let qs = w.part::<QueueScript>("queue script");
    let mut m = qs.0.borrow_mut();
    if m.is_empty() && !w.draw_strict.get() {
        return None;
    }
    let Some(key) = queue_key(c) else {
        if w.draw_strict.get() {
            crate::draw_audit::flag(w, crate::draw_audit::Flag::DrawMissing, format!("queue kind {kind} of a script with no unit"));
        }
        return None;
    };
    crate::draw_audit::take_call(w, (key, kind), m.get_mut(&(key, kind)).map(|(l, u)| (&*l, u)))
}

/// A given call's next value, or past its values a missing draw (flagged once per call) and the world's raw draw.
pub fn next_of(w: &World, vals: &[u64], used: &mut usize, what: &str) -> u32 {
    let v = vals.get(*used).map(|v| *v as u32);
    *used += 1;
    match v {
        Some(v) => v,
        None => {
            if *used == vals.len() + 1 {
                crate::draw_audit::flag(w, crate::draw_audit::Flag::DrawMissing, format!("{what}: the given call has {} numbers", vals.len()));
            }
            w.rand_raw()
        }
    }
}

/// FMath::RandHelper's index from an FRand: min(trunc(f x n), n - 1) in 32-bit floats (as World::rand_helper)
pub fn index_of_frand(f: f32, n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    (((f * n as f32) as f64).trunc() as i64).min(n - 1)
}

/// Unreal's FMath::FRand from one rand(): (r & 0xFFFFFF) / 16777215 in 32-bit floats.
pub fn frand_of(r: u32) -> f32 {
    (r & 0xFF_FFFF) as f32 / 16_777_215.0f32
}

/// KismetMathLibrary::RandomUnitVector: three rand() a try, each FRand() * 2 - 1 in 32-bit floats (f + f - 1),
/// widened to doubles; tried again while the squared length is over 1 or under 1e-4 (as a float); the result is the
/// three over the length's root (1 / sqrt(l) x each, doubles).
pub fn unit_vector_of(mut next: impl FnMut() -> u32) -> [f64; 3] {
    loop {
        let mut p = [0.0f64; 3];
        for x in p.iter_mut() {
            let f = frand_of(next());
            *x = (f + f + -1.0f32) as f64;
        }
        let l = p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
        if l > 1.0 || l < 1e-4f32 as f64 {
            continue;
        }
        let k = 1.0 / l.sqrt();
        return [k * p[0], k * p[1], k * p[2]];
    }
}

/// KismetArrayLibrary::Array_Shuffle: for i = 0 .. n - 1 (the last item too), one rand() each: k = min(trunc(FRand()
/// x (n - i)), n - i - 1), and item i swaps with item i + k when k is not 0. The swaps, in order, as (i, i + k)
/// pairs.
pub fn shuffle_swaps(n: usize, mut next: impl FnMut() -> u32) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for i in 0..n {
        let left = (n - i) as i64;
        let k = ((frand_of(next()) * left as f32) as i64).min(left - 1);
        if k != 0 {
            out.push((i, i + k as usize));
        }
    }
    out
}

#[derive(Default)]
pub struct CritScript(pub RefCell<Option<HashMap<Name, Vec<bool>>>>, pub RefCell<Option<HashMap<Name, usize>>>);

#[derive(Default)]
pub struct TimerHandles(pub RefCell<crate::fx::IndexMap<i64, Rc<Timer>>>);

/// Whom each K2_SetTimerDelegate timer calls: handle -> (object, function).
#[derive(Default)]
pub struct TimerOwners(pub RefCell<crate::fx::IndexMap<i64, (ObjRef, Name)>>);

/// Delay, RetriggerableDelay, DelayUntilNextTick, DelayUntilNextFrame: one latent action per waiting object and node
/// (its Uuid; latent.rs). While one waits the node adds nothing; RetriggerableDelay sets its time anew.
fn start_latent(w: &World, info: Value, wait: Wait, retrigger: bool) {
    let target = info.get(crate::n!("CallbackTarget"));
    let uuid = match info.get(crate::n!("Uuid")) {
        Value::None => -1,
        v => v.i(),
    };
    if let Some(old) = target.as_obj().and_then(|o| w.latents.borrow().find(o, uuid)) {
        if retrigger {
            old.wait.set(wait);
        }
        return;
    }
    w.latents.borrow_mut().add(target.as_obj(), uuid, wait, w.frame.get(), Box::new(move |w: &World| resume(w, &info)));
    if let Some(o) = target.as_obj().filter(|_| wait == Wait::NextTick && w.latents.borrow().in_pass()) {
        if let Some(now) = recorded_turn(w, o) {
            w.latents.borrow_mut().turn_by_record(o, now);
        }
    }
}

/// Does the wait for the next tick that this ability asked for inside a latent pass end in that same pass
/// (Latents::turn_by_record)? Asked for a fight whose effect ends are given (PhaseEnds): Vladimir's passive takes his
/// Captivate off a unit that lost its last debuff, so that effect's end tells the frame. None: nothing is given, or
/// it does not tell.
fn recorded_turn(w: &World, ability: &ObjRef) -> Option<bool> {
    if ability.cls != crate::n!("GA_Vladimir19_Passive_C") {
        return None;
    }
    let payload = ability.uber.borrow().as_ref()?.borrow().get(&crate::n!("K2Node_CustomEvent_Payload")).cloned()?;
    let unit = crate::asc::asc_of(payload.get(crate::n!("Target")).as_obj()?)?.owner_key();
    let ends = w.part::<crate::world::PhaseEnds>("phase ends");
    let ends = ends.0.borrow();
    let now = w.part::<crate::world::TickOrder>("tick order").cur.get();
    let goes = |f: i64| ends.iter().any(|x| x.0 == f && x.1 == unit && x.2 == crate::n!("GE_Virtuosos19_Captivate_C"));
    if goes(now) {
        Some(true)
    } else {
        goes(now + 1).then_some(false)
    }
}

/// An ability has ended: its latent actions (gone at the next latent pass's start) and the timers bound to it end
/// with it.
pub fn drop_latent(w: &World, obj: &ObjRef) {
    w.latents.borrow_mut().remove_object(obj);
    let owners = w.part::<TimerOwners>("timer owners");
    let handles = w.part::<TimerHandles>("timer handles");
    for (h, (o, _f)) in owners.0.borrow().iter() {
        if Rc::ptr_eq(o, obj) {
            if let Some(t) = handles.0.borrow().get(h) {
                t.dead.set(true);
            }
        }
    }
}

/// FVector::GetSafeNormal: the squares added (X*X + Y*Y) + Z*Z; a length of exactly 1 gives the vector back as it is;
/// a square sum under the tolerance (the tolerance itself, not its square) gives the zero vector; else each part
/// times 1 / sqrt(the sum), not a division by the length.
fn safe_normal(a: [f64; 3], tol: f64) -> [f64; 3] {
    let ss = a[0] * a[0] + a[1] * a[1] + a[2] * a[2];
    if ss == 1.0 {
        return a;
    }
    if ss < tol {
        return [0.0, 0.0, 0.0];
    }
    let s = 1.0 / ss.sqrt();
    [a[0] * s, a[1] * s, a[2] * s]
}

/// FMath::GetRangePct: ends within 1e-8 of each other make the range a point: 1 when the value is at or past its end
/// B, else 0.
fn range_pct(v: f64, a: f64, b: f64) -> f64 {
    if (b - a).abs() <= 1e-8 {
        return if b <= v { 1.0 } else { 0.0 };
    }
    (v - a) / (b - a)
}

/// A string's UTF-16 characters (an unset one: none)
fn utf16(v: &Value) -> Vec<u16> {
    if v.is_none() {
        return Vec::new();
    }
    pstr(v).encode_utf16().collect()
}

/// FMath::Fmod: C's fmod, 0 when the divisor is within 1e-8 of 0
fn fmod(x: f64, y: f64) -> f64 {
    if y.abs() <= 1e-8 {
        0.0
    } else {
        x % y
    }
}

fn rot(pitch: f64, yaw: f64, roll: f64) -> Value {
    st(&[("Pitch", fl(pitch)), ("Yaw", fl(yaw)), ("Roll", fl(roll))])
}

fn look_rot(d: [f64; 3]) -> Value {
    rot(d[2].atan2(py_hypot(d[0], d[1])).to_degrees(), d[1].atan2(d[0]).to_degrees(), 0.0)
}

fn list(v: &Value) -> Option<ListRef> {
    match v {
        Value::List(l) => Some(l.clone()),
        _ => None,
    }
}

fn len_of(v: &Value) -> i64 {
    match v {
        Value::List(l) => l.borrow().len() as i64,
        Value::Map(m) => m.borrow().len() as i64,
        Value::Str(s) => s.as_str().chars().count() as i64,
        Value::Struct(s) => s.borrow().len() as i64,
        _ => 0,
    }
}

fn resume(w: &World, info: &Value) {
    let target = info.get(crate::n!("CallbackTarget"));
    let f = info.get(crate::n!("ExecutionFunction"));
    let link = match info.get(crate::n!("Linkage")) {
        Value::None => -1,
        v => v.i(),
    };
    if let (Value::Obj(t), Value::Str(fname)) = (&target, &f) {
        // a garbage target is skipped
        if t.is_garbage() {
            return;
        }
        if !fname.as_str().is_empty() && fname.as_str() != "None" && link != -1 {
            w.call(t, fname.as_str(), vec![Value::Int(link)]);
        }
    }
}

/// Conv_SoftObjectReferenceToObject and its kin: an asset named but not loaded, looked up in the image.
pub fn soft_to_object(w: &World, r: &Value) -> Value {
    match r {
        Value::Obj(_) | Value::Class(_) | Value::None => r.clone(),
        Value::Soft(path) => match w.image.object(*path) {
            Some(o) => Value::Obj(o),
            None => {
                let last = path.as_str().rsplit('.').next().unwrap_or("");
                if last.ends_with("_C") {
                    Value::Class(Name::new(last))
                } else {
                    Value::None
                }
            }
        },
        _ => w.raise("soft reference expected"),
    }
}

/// InverseTransformLocation / InverseTransformDirection (registered in register below; `position`: the Location form).
fn inverse_transform(a: &[Value], position: bool) -> Value {
    let t = arg(a, 0);
    let [px, py, pz] = v3(&arg(a, 1));
    let tr = t.get(crate::n!("Translation"));
    let (x, y, z) = if position { (px - getf(&tr, "X", 0.0), py - getf(&tr, "Y", 0.0), pz - getf(&tr, "Z", 0.0)) } else { (px, py, pz) };
    let r = t.get(crate::n!("Rotation"));
    let (ux, uy, uz) = if matches!(&r, Value::Struct(s) if s.borrow().contains_key(&crate::n!("W"))) {
        // the conjugate quaternion: q* v q
        let (qx, qy, qz, qw) = (-getf(&r, "X", 0.0), -getf(&r, "Y", 0.0), -getf(&r, "Z", 0.0), getf(&r, "W", 1.0));
        let (tx, ty, tz) = (2.0 * (qy * z - qz * y), 2.0 * (qz * x - qx * z), 2.0 * (qx * y - qy * x));
        (x + qw * tx + (qy * tz - qz * ty), y + qw * ty + (qz * tx - qx * tz), z + qw * tz + (qx * ty - qy * tx))
    } else {
        // the rotator's axes (TransformLocation's fx, fy, fz): turning back is the transposed matrix
        let (yaw, pitch, roll) = (getf(&r, "Yaw", 0.0).to_radians(), getf(&r, "Pitch", 0.0).to_radians(), getf(&r, "Roll", 0.0).to_radians());
        let (cy, sy, cp, sp, cr, sr) = (yaw.cos(), yaw.sin(), pitch.cos(), pitch.sin(), roll.cos(), roll.sin());
        let fx = (cp * cy, cp * sy, sp);
        let fy = (sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, -sr * cp);
        let fz = (-(cr * sp * cy + sr * sy), cy * sr - cr * sp * sy, cr * cp);
        (x * fx.0 + y * fx.1 + z * fx.2, x * fy.0 + y * fy.1 + z * fy.2, x * fz.0 + y * fz.1 + z * fz.2)
    };
    let sc = t.get(crate::n!("Scale3D"));
    let (sx, sy, sz) = if sc.truthy() { (getf(&sc, "X", 1.0), getf(&sc, "Y", 1.0), getf(&sc, "Z", 1.0)) } else { (1.0, 1.0, 1.0) };
    let inv = |s: f64| if s.abs() <= 1e-8_f32 as f64 { 0.0 } else { 1.0 / s };
    vec3(ux * inv(sx), uy * inv(sy), uz * inv(sz))
}

pub fn register(w: &mut World) {
    // ---------------------------------------------------------------- booleans, comparisons
    reg(w, &["KismetMathLibrary::BooleanAND"], |_, _, a| b(arg(a, 0).truthy() && arg(a, 1).truthy()));
    reg(w, &["KismetMathLibrary::BooleanOR"], |_, _, a| b(arg(a, 0).truthy() || arg(a, 1).truthy()));
    reg(w, &["KismetMathLibrary::BooleanXOR"], |_, _, a| b(arg(a, 0).truthy() != arg(a, 1).truthy()));
    reg(w, &["KismetMathLibrary::BooleanNAND"], |_, _, a| b(!(arg(a, 0).truthy() && arg(a, 1).truthy())));
    reg(w, &["KismetMathLibrary::BooleanNOR"], |_, _, a| b(!(arg(a, 0).truthy() || arg(a, 1).truthy())));
    reg(w, &["KismetMathLibrary::Not_PreBool"], |_, _, a| b(!arg(a, 0).truthy()));
    reg(w, &["KismetMathLibrary::EqualEqual_BoolBool"], |_, _, a| b(arg(a, 0).truthy() == arg(a, 1).truthy()));
    reg(w, &["KismetMathLibrary::NotEqual_BoolBool"], |_, _, a| b(arg(a, 0).truthy() != arg(a, 1).truthy()));
    for t in ["IntInt", "ByteByte", "Int64Int64", "DoubleDouble", "FloatFloat"] {
        let n = |op: &str| format!("KismetMathLibrary::{op}_{t}");
        w.register_native(&[&n("EqualEqual")], |_, _, a| b(py_eq(&arg(a, 0), &arg(a, 1))));
        w.register_native(&[&n("NotEqual")], |_, _, a| b(!py_eq(&arg(a, 0), &arg(a, 1))));
        w.register_native(&[&n("Less")], |_, _, a| b(lt(&arg(a, 0), &arg(a, 1))));
        w.register_native(&[&n("LessEqual")], |_, _, a| b(le(&arg(a, 0), &arg(a, 1))));
        w.register_native(&[&n("Greater")], |_, _, a| b(lt(&arg(a, 1), &arg(a, 0))));
        w.register_native(&[&n("GreaterEqual")], |_, _, a| b(le(&arg(a, 1), &arg(a, 0))));
    }
    reg(w, &["KismetMathLibrary::EqualEqual_NameName"], |_, _, a| b(name_lower(&arg(a, 0)) == name_lower(&arg(a, 1))));
    reg(w, &["KismetMathLibrary::NotEqual_NameName"], |_, _, a| b(name_lower(&arg(a, 0)) != name_lower(&arg(a, 1))));
    reg(w, &["KismetMathLibrary::EqualEqual_ObjectObject"], |_, _, a| b(is(&arg(a, 0), &arg(a, 1))));
    reg(w, &["KismetMathLibrary::NotEqual_ObjectObject"], |_, _, a| b(!is(&arg(a, 0), &arg(a, 1))));
    reg(w, &["KismetMathLibrary::EqualEqual_ClassClass"], |_, _, a| b(py_eq(&arg(a, 0), &arg(a, 1))));
    reg(w, &["KismetMathLibrary::NotEqual_ClassClass"], |_, _, a| b(!py_eq(&arg(a, 0), &arg(a, 1))));
    reg(w, &["KismetStringLibrary::EqualEqual_StrStr"], |_, _, a| b(py_eq(&arg(a, 0), &arg(a, 1))));
    // only the ASCII letters are folded
    reg(w, &["KismetStringLibrary::EqualEqual_StriStri"], |_, _, a| b(pstr(&arg(a, 0)).eq_ignore_ascii_case(&pstr(&arg(a, 1)))));
    reg(w, &["KismetStringLibrary::NotEqual_StrStr"], |_, _, a| b(!py_eq(&arg(a, 0), &arg(a, 1))));

    // ---------------------------------------------------------------- integers
    reg(w, &["KismetMathLibrary::Add_IntInt"], |_, _, a| int(i32w(arg(a, 0).i() + arg(a, 1).i())));
    reg(w, &["KismetMathLibrary::Subtract_IntInt"], |_, _, a| int(i32w(arg(a, 0).i() - arg(a, 1).i())));
    reg(w, &["KismetMathLibrary::Multiply_IntInt"], |_, _, a| int(i32w(arg(a, 0).i().wrapping_mul(arg(a, 1).i()))));
    reg(w, &["KismetMathLibrary::Add_Int64Int64"], |_, _, a| add(&arg(a, 0), &arg(a, 1)));
    reg(w, &["KismetMathLibrary::Subtract_Int64Int64"], |_, _, a| sub(&arg(a, 0), &arg(a, 1)));
    reg(w, &["KismetMathLibrary::Add_ByteByte"], |_, _, a| int((arg(a, 0).i() + arg(a, 1).i()) & 0xFF));
    reg(w, &["KismetMathLibrary::Subtract_ByteByte"], |_, _, a| int((arg(a, 0).i() - arg(a, 1).i()) & 0xFF));
    reg(w, &["KismetMathLibrary::Divide_IntInt"], |_, _, a| {
        let (x, y) = (arg(a, 0).i(), arg(a, 1).i());
        if y == 0 {
            return int(0);
        }
        let q = x.abs() / y.abs();
        int(if (x >= 0) == (y >= 0) { q } else { -q })
    });
    reg(w, &["KismetMathLibrary::Percent_IntInt"], |_, _, a| {
        let (x, y) = (arg(a, 0).i(), arg(a, 1).i());
        if y == 0 {
            return int(0);
        }
        int(((x as f64) % (y as f64)).trunc() as i64)
    });
    reg(w, &["KismetMathLibrary::And_IntInt"], |_, _, a| int(arg(a, 0).i() & arg(a, 1).i()));
    reg(w, &["KismetMathLibrary::Or_IntInt"], |_, _, a| int(arg(a, 0).i() | arg(a, 1).i()));
    reg(w, &["KismetMathLibrary::Xor_IntInt"], |_, _, a| int(arg(a, 0).i() ^ arg(a, 1).i()));
    reg(w, &["KismetMathLibrary::Not_Int"], |_, _, a| int(!arg(a, 0).i()));
    reg(w, &["KismetMathLibrary::Abs_Int"], |_, _, a| vabs(&arg(a, 0)));
    reg(w, &["KismetMathLibrary::Min"], |_, _, a| vmin(&arg(a, 0), &arg(a, 1)));
    reg(w, &["KismetMathLibrary::Max"], |_, _, a| vmax(&arg(a, 0), &arg(a, 1)));
    // Clamp: x = Max <= V ? Max : V, then x <= Min ? Min : x, in ints
    reg(w, &["KismetMathLibrary::Clamp"], |_, _, a| {
        let (v, lo, hi) = (arg(a, 0), arg(a, 1), arg(a, 2));
        let x = if lt(&v, &hi) { v } else { hi };
        if lt(&lo, &x) {
            x
        } else {
            lo
        }
    });
    // Max <= V gives Max, then V <= Min gives Min; a NaN fails both tests and stays NaN
    reg(w, &["KismetMathLibrary::FClamp"], |_, _, a| {
        let (v, lo, hi) = (arg(a, 0).f(), arg(a, 1).f(), arg(a, 2).f());
        let x = if hi <= v { hi } else { v };
        fl(if x <= lo { lo } else { x })
    });
    reg(w, &["KismetMathLibrary::SignOfInteger"], |_, _, a| {
        let x = arg(a, 0).i();
        int((x > 0) as i64 - (x < 0) as i64)
    });
    reg(w, &["KismetMathLibrary::InRange_IntInt", "KismetMathLibrary::InRange_FloatFloat"], |_, _, a| {
        let (v, lo, hi) = (arg(a, 0), arg(a, 1), arg(a, 2));
        let inc_lo = opt(a, 3, Value::Bool(true)).truthy();
        let inc_hi = opt(a, 4, Value::Bool(true)).truthy();
        b((if inc_lo { le(&lo, &v) } else { lt(&lo, &v) }) && (if inc_hi { le(&v, &hi) } else { lt(&v, &hi) }))
    });

    // ---------------------------------------------------------------- conversions
    reg(
        w,
        &[
            "KismetMathLibrary::Conv_IntToDouble",
            "KismetMathLibrary::Conv_IntToFloat",
            "KismetMathLibrary::Conv_ByteToDouble",
            "KismetMathLibrary::Conv_ByteToFloat",
            "KismetMathLibrary::Conv_Int64ToDouble",
            "KismetMathLibrary::Conv_FloatToDouble",
        ],
        |w, _, a| match arg(a, 0).num() {
            Some(x) => fl(x),
            None => w.raise("float() of a non-number"),
        },
    );
    reg(w, &["KismetMathLibrary::Conv_BoolToDouble", "KismetMathLibrary::Conv_BoolToFloat"], |_, _, a| fl(if arg(a, 0).truthy() { 1.0 } else { 0.0 }));
    reg(w, &["KismetMathLibrary::Conv_BoolToInt", "KismetMathLibrary::Conv_BoolToByte"], |_, _, a| int(arg(a, 0).truthy() as i64));
    reg(w, &["KismetMathLibrary::Conv_IntToBool"], |_, _, a| b(!py_eq(&arg(a, 0), &Value::Int(0))));
    reg(w, &["KismetMathLibrary::Conv_ByteToInt", "KismetMathLibrary::Conv_IntToInt64", "KismetMathLibrary::Conv_ByteToInt64"], |_, _, a| int(arg(a, 0).i()));
    reg(w, &["KismetMathLibrary::Conv_IntToByte", "KismetMathLibrary::Conv_Int64ToByte"], |_, _, a| int(arg(a, 0).i() & 0xFF));
    reg(w, &["KismetMathLibrary::Conv_Int64ToInt"], |_, _, a| int(i32w(arg(a, 0).i())));
    reg(w, &["KismetMathLibrary::Conv_DoubleToFloat"], |_, _, a| fl(f32r(arg(a, 0).f())));
    reg(w, &["KismetMathLibrary::Conv_DoubleToInt64", "KismetMathLibrary::FTrunc64"], |_, _, a| int(arg(a, 0).f().trunc() as i64));
    reg(w, &["KismetMathLibrary::FTrunc"], |_, _, a| int(i32w(arg(a, 0).f().trunc() as i64)));
    // floor(A + 0.5), 32 bits kept
    reg(w, &["KismetMathLibrary::Round"], |_, _, a| int(i32w((arg(a, 0).f() + 0.5).floor() as i64)));
    // (int64)(A + 0.5), cut toward 0, not a floor (-2.7 gives -2)
    reg(w, &["KismetMathLibrary::Round64"], |_, _, a| int((arg(a, 0).f() + 0.5) as i64));
    // FFloor and FCeil: 32 bits kept
    reg(w, &["KismetMathLibrary::FFloor"], |_, _, a| int(i32w(arg(a, 0).f().floor() as i64)));
    reg(w, &["KismetMathLibrary::FFloor64"], |_, _, a| int(arg(a, 0).f().floor() as i64));
    reg(w, &["KismetMathLibrary::FCeil"], |_, _, a| int(i32w(arg(a, 0).f().ceil() as i64)));
    reg(w, &["KismetMathLibrary::FCeil64"], |_, _, a| int(arg(a, 0).f().ceil() as i64));

    // ---------------------------------------------------------------- reals
    reg(w, &["KismetMathLibrary::Add_DoubleDouble", "KismetMathLibrary::Add_FloatFloat"], |_, _, a| add(&arg(a, 0), &arg(a, 1)));
    reg(w, &["KismetMathLibrary::Subtract_DoubleDouble", "KismetMathLibrary::Subtract_FloatFloat"], |_, _, a| sub(&arg(a, 0), &arg(a, 1)));
    reg(
        w,
        &["KismetMathLibrary::Multiply_DoubleDouble", "KismetMathLibrary::Multiply_FloatFloat", "KismetMathLibrary::Multiply_IntFloat"],
        |_, _, a| mul(&arg(a, 0), &arg(a, 1)),
    );
    reg(w, &["KismetMathLibrary::Divide_DoubleDouble", "KismetMathLibrary::Divide_FloatFloat", "KismetMathLibrary::SafeDivide"], |_, _, a| {
        let y = arg(a, 1).f();
        fl(if y != 0.0 { arg(a, 0).f() / y } else { 0.0 })
    });
    reg(w, &["KismetMathLibrary::MultiplyMultiply_FloatFloat"], |_, _, a| {
        let (x, y) = (arg(a, 0).f(), arg(a, 1).f());
        fl(if !(x < 0.0 && y != y.trunc()) { x.powf(y) } else { f64::NAN })
    });
    // log(A) with no guard: 0 gives -inf, below 0 NaN
    reg(w, &["KismetMathLibrary::Loge"], |_, _, a| fl(arg(a, 0).f().ln()));
    reg(w, &["KismetMathLibrary::MultiplyByPi"],|_, _, a| fl(arg(a, 0).f() * std::f64::consts::PI));
    reg(w, &["KismetMathLibrary::Abs"], |_, _, a| vabs(&arg(a, 0)));
    reg(w, &["KismetMathLibrary::Sqrt"], |_, _, a| {
        let x = arg(a, 0).f();
        fl(if x > 0.0 { x.sqrt() } else { 0.0 })
    });
    reg(w, &["KismetMathLibrary::Square"], |_, _, a| mul(&arg(a, 0), &arg(a, 0)));
    // FMin: A < B ? A : B; FMax: B < A ? A : B
    reg(w, &["KismetMathLibrary::FMin"], |_, _, a| if lt(&arg(a, 0), &arg(a, 1)) { arg(a, 0) } else { arg(a, 1) });
    reg(w, &["KismetMathLibrary::FMax"], |_, _, a| if lt(&arg(a, 1), &arg(a, 0)) { arg(a, 0) } else { arg(a, 1) });
    reg(w, &["KismetMathLibrary::Lerp"], |_, _, a| add(&arg(a, 0), &mul(&arg(a, 2), &sub(&arg(a, 1), &arg(a, 0)))));
    reg(w, &["KismetMathLibrary::SignOfFloat"], |_, _, a| {
        let x = arg(a, 0).f();
        fl(((x > 0.0) as i64 - (x < 0.0) as i64) as f64)
    });
    reg(w, &["KismetMathLibrary::NearlyEqual_FloatFloat"], |_, _, a| {
        let tol = opt(a, 2, fl(1e-6)).f();
        b((arg(a, 0).f() - arg(a, 1).f()).abs() <= tol)
    });
    reg(w, &["KismetMathLibrary::DegSin"], |_, _, a| fl(arg(a, 0).f().to_radians().sin()));
    reg(w, &["KismetMathLibrary::DegCos"], |_, _, a| fl(arg(a, 0).f().to_radians().cos()));
    reg(w, &["KismetMathLibrary::DegTan"], |_, _, a| fl(arg(a, 0).f().to_radians().tan()));
    reg(w, &["KismetMathLibrary::DegAtan"], |_, _, a| fl(arg(a, 0).f().atan().to_degrees()));
    reg(w, &["KismetMathLibrary::DegAtan2"], |_, _, a| fl(arg(a, 0).f().atan2(arg(a, 1).f()).to_degrees()));
    reg(w, &["KismetMathLibrary::Sin"], |_, _, a| fl(arg(a, 0).f().sin()));
    reg(w, &["KismetMathLibrary::Cos"], |_, _, a| fl(arg(a, 0).f().cos()));
    // the remainder is FMath::Fmod's
    reg(w, &["KismetMathLibrary::FMod"], |_, _, a| {
        let (x, y) = (arg(a, 0).f(), arg(a, 1).f());
        if y == 0.0 {
            out(a, 2, fl(0.0));
            return int(0);
        }
        out(a, 2, fl(fmod(x, y)));
        int((x / y).trunc() as i64)
    });
    reg(w, &["KismetMathLibrary::MapRangeClamped"], |_, _, a| {
        let (v, lo, hi, x, y) = (arg(a, 0).f(), arg(a, 1).f(), arg(a, 2).f(), arg(a, 3).f(), arg(a, 4).f());
        let t = crate::asc::pmax(0.0, crate::asc::pmin(1.0, range_pct(v, lo, hi)));
        fl(x + t * (y - x))
    });
    reg(w, &["KismetMathLibrary::MapRangeUnclamped"], |_, _, a| {
        let (v, lo, hi, x, y) = (arg(a, 0).f(), arg(a, 1).f(), arg(a, 2).f(), arg(a, 3).f(), arg(a, 4).f());
        let t = range_pct(v, lo, hi);
        fl(x + t * (y - x))
    });
    for t in ["Float", "Int", "String", "Vector", "Rotator", "Object", "Class", "Name", "Color", "Transform", "Text"] {
        w.register_native(&[&format!("KismetMathLibrary::Select{t}")], |_, _, a| if arg(a, 2).truthy() { arg(a, 0) } else { arg(a, 1) });
    }

    // ---------------------------------------------------------------- random numbers (the world's generator)
    reg(w, &["KismetMathLibrary::RandomFloat"], |w, c, _| {
        if let Some(v) = krand_of(w, c, 0) {
            return fl(f32::from_bits(v as u32) as f64);
        }
        w.note_draw(&format!("RandomFloat {}", c.caller.as_ref().map_or("?".to_string(), |o| o.cls.as_str().to_string())));
        fl(w.frand())
    });
    reg(w, &["KismetMathLibrary::RandomFloatInRange"], |w, c, a| {
        if let Some(v) = krand_of(w, c, 1) {
            return fl(f32::from_bits(v as u32) as f64);
        }
        w.note_draw(&format!("RandomFloatInRange {}", c.caller.as_ref().map_or("?".to_string(), |o| o.cls.as_str().to_string())));
        let (lo, hi) = (arg(a, 0).f(), arg(a, 1).f());
        fl(lo + (hi - lo) * w.frand())
    });
    reg(w, &["KismetMathLibrary::RandomBool"], |w, c, _| {
        if let Some(v) = krand_of(w, c, 4) {
            return b(v != 0);
        }
        w.note_draw(&format!("RandomBool {}", c.caller.as_ref().map_or("?".to_string(), |o| o.cls.as_str().to_string())));
        b(w.rand_helper(2) == 1)
    });
    reg(w, &["KismetMathLibrary::RandomBoolWithWeight"], random_bool_with_weight);
    reg(w, &["KismetMathLibrary::RandomInteger"], |w, c, a| {
        if let Some(v) = krand_of(w, c, 2) {
            return int(v as u32 as i32 as i64);
        }
        w.note_draw(&format!("RandomInteger {}", c.caller.as_ref().map_or("?".to_string(), |o| o.cls.as_str().to_string())));
        int(w.rand_helper(arg(a, 0).i()))
    });
    reg(w, &["KismetMathLibrary::RandomIntegerInRange"], |w, c, a| {
        if let Some(v) = krand_of(w, c, 3) {
            return int(v as u32 as i32 as i64);
        }
        w.note_draw(&format!("RandomIntegerInRange {}", c.caller.as_ref().map_or("?".to_string(), |o| o.cls.as_str().to_string())));
        let (lo, hi) = (arg(a, 0).i(), arg(a, 1).i());
        int(lo + w.rand_helper(hi - lo + 1))
    });

    // ---------------------------------------------------------------- vectors, rotators
    reg(w, &["KismetMathLibrary::MakeVector"], |_, _, a| st(&[("X", arg(a, 0)), ("Y", arg(a, 1)), ("Z", arg(a, 2))]));
    reg(w, &["KismetMathLibrary::MakeVector2D"], |_, _, a| st(&[("X", arg(a, 0)), ("Y", arg(a, 1))]));
    reg(w, &["KismetMathLibrary::Conv_DoubleToVector", "KismetMathLibrary::Conv_FloatToVector", "KismetMathLibrary::Conv_IntToVector"], |_, _, a| {
        let x = arg(a, 0).f();
        vec3(x, x, x)
    });
    reg(w, &["KismetMathLibrary::Conv_DoubleToVector2D"], |_, _, a| st(&[("X", arg(a, 0)), ("Y", arg(a, 0))]));
    reg(w, &["KismetMathLibrary::Conv_VectorToVector2D"], |_, _, a| {
        let v = v3(&arg(a, 0));
        st(&[("X", fl(v[0])), ("Y", fl(v[1]))])
    });
    reg(w, &["KismetMathLibrary::Conv_Vector2DToVector"], |_, _, a| {
        let v = arg(a, 0);
        st(&[("X", fl(getf(&v, "X", 0.0))), ("Y", fl(getf(&v, "Y", 0.0))), ("Z", opt(a, 1, fl(0.0)))])
    });
    reg(w, &["KismetMathLibrary::Vector_Forward"], |_, _, _| vec3(1.0, 0.0, 0.0));
    reg(w, &["KismetMathLibrary::Vector_Zero"], |_, _, _| vec3(0.0, 0.0, 0.0));
    reg(w, &["KismetMathLibrary::Vector_Up"], |_, _, _| vec3(0.0, 0.0, 1.0));
    reg(w, &["KismetMathLibrary::Add_VectorVector"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        vec3(x[0] + y[0], x[1] + y[1], x[2] + y[2])
    });
    reg(w, &["KismetMathLibrary::Subtract_VectorVector"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        vec3(x[0] - y[0], x[1] - y[1], x[2] - y[2])
    });
    reg(w, &["KismetMathLibrary::Multiply_VectorVector"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        vec3(x[0] * y[0], x[1] * y[1], x[2] * y[2])
    });
    reg(w, &["KismetMathLibrary::Divide_VectorVector"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        // (any part of B 0: the zero vector)
        if y.contains(&0.0) { vec3(0.0, 0.0, 0.0) } else { vec3(x[0] / y[0], x[1] / y[1], x[2] / y[2]) }
    });
    reg(w, &["KismetMathLibrary::Multiply_VectorFloat", "KismetMathLibrary::Multiply_VectorInt"], |_, _, a| {
        let (x, k) = (v3(&arg(a, 0)), arg(a, 1).f());
        vec3(x[0] * k, x[1] * k, x[2] * k)
    });
    reg(w, &["KismetMathLibrary::Divide_VectorFloat"], |_, _, a| {
        let (x, k) = (v3(&arg(a, 0)), arg(a, 1).f());
        let d = |p: f64| if k != 0.0 { p / k } else { 0.0 };
        vec3(d(x[0]), d(x[1]), d(x[2]))
    });
    reg(w, &["KismetMathLibrary::NegateVector"], |_, _, a| {
        let x = v3(&arg(a, 0));
        vec3(-x[0], -x[1], -x[2])
    });
    reg(w, &["KismetMathLibrary::VSize"], |_, _, a| {
        let x = v3(&arg(a, 0));
        fl((0.0 + x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt())
    });
    // sqrt(x * x + y * y), not hypot
    reg(w, &["KismetMathLibrary::VSizeXY"], |_, _, a| {
        let x = v3(&arg(a, 0));
        fl((x[0] * x[0] + x[1] * x[1]).sqrt())
    });
    reg(w, &["KismetMathLibrary::Vector_Distance"], |w, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let d = [x[0] - y[0], x[1] - y[1], x[2] - y[2]];
        let r = (0.0 + d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        if crate::env_once!("FC_VDIST").is_some() {
            eprintln!("VDIST f{} {:?} {:?} -> {:?}", w.frame.get(), x, y, r);
        }
        fl(r)
    });
    reg(w, &["KismetMathLibrary::Vector_DistanceSquared"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let d = [x[0] - y[0], x[1] - y[1], x[2] - y[2]];
        fl(0.0 + d[0] * d[0] + d[1] * d[1] + d[2] * d[2])
    });
    // sqrt(dx * dx + dy * dy), not hypot, which rounds differently. In an exact tie the last bit decides:
    // TR_Sort_BySafetyScore sums these distances and compares the sums with ==.
    reg(w, &["KismetMathLibrary::Vector_Distance2D"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let (dx, dy) = (y[0] - x[0], y[1] - x[1]);
        fl((dx * dx + dy * dy).sqrt())
    });
    reg(w, &["KismetMathLibrary::Vector_Distance2DSquared"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        fl((x[0] - y[0]) * (x[0] - y[0]) + (x[1] - y[1]) * (x[1] - y[1]))
    });
    // sqrt(dx * dx + dy * dy), not hypot
    reg(w, &["KismetMathLibrary::Distance2D"], |_, _, a| {
        let (x, y) = (arg(a, 0), arg(a, 1));
        let (dx, dy) = (getf(&y, "X", 0.0) - getf(&x, "X", 0.0), getf(&y, "Y", 0.0) - getf(&x, "Y", 0.0));
        fl((dx * dx + dy * dy).sqrt())
    });
    reg(w, &["KismetMathLibrary::Dot_VectorVector"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        fl(0.0 + x[0] * y[0] + x[1] * y[1] + x[2] * y[2])
    });
    // FVector::CrossProduct
    reg(w, &["KismetMathLibrary::Cross_VectorVector"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        vec3(x[1] * y[2] - x[2] * y[1], x[2] * y[0] - x[0] * y[2], x[0] * y[1] - x[1] * y[0])
    });
    // MirrorVectorByNormal (FMath::GetReflectionVector): the normal made safe (a square length of exactly 1 kept,
    // under 1e-8 the zero vector, else times 1 / sqrt), then V - N * (d + d) with d = N.X*V.X + N.Y*V.Y + N.Z*V.Z
    reg(w, &["KismetMathLibrary::MirrorVectorByNormal"], |_, _, a| {
        let (v, n) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let ss = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
        let n = if ss == 1.0 {
            n
        } else if ss < 9.99999993922529e-09 {
            [0.0, 0.0, 0.0]
        } else {
            let k = 1.0 / ss.sqrt();
            [n[0] * k, n[1] * k, n[2] * k]
        };
        let d = n[0] * v[0] + n[1] * v[1] + n[2] * v[2];
        vec3(v[0] - n[0] * (d + d), v[1] - n[1] * (d + d), v[2] - n[2] * (d + d))
    });
    reg(w, &["KismetMathLibrary::VLerp"], |_, _, a| {
        let (x, y, t) = (v3(&arg(a, 0)), v3(&arg(a, 1)), arg(a, 2).f());
        vec3(x[0] + t * (y[0] - x[0]), x[1] + t * (y[1] - x[1]), x[2] + t * (y[2] - x[2]))
    });
    reg(w, &["KismetMathLibrary::Multiply_Vector2DVector2D"], |_, _, a| {
        let (x, y) = (arg(a, 0), arg(a, 1));
        st(&[("X", fl(getf(&x, "X", 0.0) * getf(&y, "X", 0.0))), ("Y", fl(getf(&x, "Y", 0.0) * getf(&y, "Y", 0.0)))])
    });
    reg(w, &["KismetMathLibrary::NotEqual_VectorVector"], |_, _, a| {
        let (x, y, tol) = (v3(&arg(a, 0)), v3(&arg(a, 1)), opt(a, 2, fl(1e-4)).f());
        b((0..3).any(|i| (x[i] - y[i]).abs() > tol))
    });
    reg(w, &["KismetMathLibrary::EqualEqual_VectorVector"], |_, _, a| {
        let (x, y, tol) = (v3(&arg(a, 0)), v3(&arg(a, 1)), opt(a, 2, fl(1e-4)).f());
        b((0..3).all(|i| (x[i] - y[i]).abs() <= tol))
    });
    // FVector::IsZero: every part exactly 0
    reg(w, &["KismetMathLibrary::Vector_IsZero"], |_, _, a| b(v3(&arg(a, 0)).iter().all(|v| *v == 0.0)));
    reg(w, &["KismetMathLibrary::Vector_IsNearlyZero"], |_, _, a| {
        let (x, tol) = (v3(&arg(a, 0)), opt(a, 1, fl(1e-4)).f());
        b(x.iter().all(|v| v.abs() <= tol))
    });
    reg(w, &["KismetMathLibrary::BreakVector"], |_, _, a| {
        let x = v3(&arg(a, 0));
        out(a, 1, fl(x[0]));
        out(a, 2, fl(x[1]));
        out(a, 3, fl(x[2]));
        Value::None
    });
    reg(w, &["KismetMathLibrary::BreakVector2D"], |_, _, a| {
        let v = arg(a, 0);
        out(a, 1, fl(getf(&v, "X", 0.0)));
        out(a, 2, fl(getf(&v, "Y", 0.0)));
        Value::None
    });
    // the tolerance: the script's float (its 32-bit value, widened)
    reg(w, &["KismetMathLibrary::Normal"], |_, _, a| {
        let n = safe_normal(v3(&arg(a, 0)), f32r(opt(a, 1, fl(1e-4)).f()));
        vec3(n[0], n[1], n[2])
    });
    // FVector::GetSafeNormal2D: X and Y only; a length of exactly 1 keeps X and Y and a Z of 0 (else 0); under the
    // tolerance the zero vector; else X and Y times 1 / sqrt(X*X + Y*Y), Z 0
    reg(w, &["KismetMathLibrary::Vector_Normal2D"], |_, _, a| {
        let [x, y, z] = v3(&arg(a, 0));
        let ss = x * x + y * y;
        if ss == 1.0 {
            return vec3(x, y, if z == 0.0 { z } else { 0.0 });
        }
        if ss < f32r(opt(a, 1, fl(1e-4)).f()) {
            return vec3(0.0, 0.0, 0.0);
        }
        let s = 1.0 / ss.sqrt();
        vec3(x * s, y * s, 0.0)
    });
    // (To - From).GetSafeNormal() with Unreal's default tolerance UE_SMALL_NUMBER, a float: 1e-8 widened
    reg(w, &["KismetMathLibrary::GetDirectionUnitVector"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let n = safe_normal([y[0] - x[0], y[1] - x[1], y[2] - x[2]], f32r(1e-8));
        vec3(n[0], n[1], n[2])
    });
    // (Point, LineOrigin, LineDirection): the direction made safe (tolerance 1e-8 against its squared length), the
    // nearest point LineOrigin + dir x (dir . (Point - LineOrigin)), the distance to it narrowed to a float. Ionic
    // Spark's wave of fans asks it.
    reg(w, &["KismetMathLibrary::GetPointDistanceToLine"], |_, _, a| {
        let (p, o) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let d = safe_normal(v3(&arg(a, 2)), f32r(1e-8));
        let t = d[0] * (p[0] - o[0]) + d[1] * (p[1] - o[1]) + d[2] * (p[2] - o[2]);
        let q = [o[0] + d[0] * t - p[0], o[1] + d[1] * t - p[1], o[2] + d[2] * t - p[2]];
        fl(f32r((q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt()))
    });
    // the three sums in doubles from 0 in the array's order, then r = 1.0 / count and each sum TIMES r: not a
    // division per part, which differs in the last bit (5 / 3 != 5 * (1 / 3))
    reg(w, &["KismetMathLibrary::GetVectorArrayAverage"], |_, _, a| {
        let vs = arg(a, 0).items();
        if vs.is_empty() {
            return vec3(0.0, 0.0, 0.0);
        }
        let r = 1.0 / (vs.len() as f32 as f64);
        let mut s = [0.0f64; 3];
        for i in 0..3 {
            let mut t = 0.0;
            for v in &vs {
                t += v3(v)[i];
            }
            s[i] = r * t;
        }
        vec3(s[0], s[1], s[2])
    });
    reg(w, &["KismetMathLibrary::MakeRotator"], |_, _, a| st(&[("Pitch", arg(a, 1)), ("Yaw", arg(a, 2)), ("Roll", arg(a, 0))]));
    // the three outputs are floats
    reg(w, &["KismetMathLibrary::BreakRotator"], |_, _, a| {
        let r = arg(a, 0);
        out(a, 1, fl(f32r(getf(&r, "Roll", 0.0))));
        out(a, 2, fl(f32r(getf(&r, "Pitch", 0.0))));
        out(a, 3, fl(f32r(getf(&r, "Yaw", 0.0))));
        Value::None
    });
    reg(w, &["KismetMathLibrary::FindLookAtRotation"], |_, _, a| {
        let (x, y) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        look_rot([y[0] - x[0], y[1] - x[1], y[2] - x[2]])
    });
    reg(w, &["KismetMathLibrary::Conv_VectorToRotator", "KismetMathLibrary::MakeRotFromX"], |_, _, a| look_rot(v3(&arg(a, 0))));
    reg(w, &["KismetMathLibrary::GetForwardVector", "KismetMathLibrary::Conv_RotatorToVector"], |_, _, a| {
        let r = arg(a, 0);
        let (p, y) = (getf(&r, "Pitch", 0.0).to_radians(), getf(&r, "Yaw", 0.0).to_radians());
        vec3(p.cos() * y.cos(), p.cos() * y.sin(), p.sin())
    });
    reg(w, &["KismetMathLibrary::GreaterGreater_VectorRotator"], |_, _, a| {
        let [x, y, z] = v3(&arg(a, 0));
        let r = arg(a, 1);
        let (yaw, pitch, roll) = (getf(&r, "Yaw", 0.0).to_radians(), getf(&r, "Pitch", 0.0).to_radians(), getf(&r, "Roll", 0.0).to_radians());
        let (cy, sy, cp, sp, cr, sr) = (yaw.cos(), yaw.sin(), pitch.cos(), pitch.sin(), roll.cos(), roll.sin());
        let fx = (cp * cy, cp * sy, sp);
        let fy = (sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, -sr * cp);
        let fz = (-(cr * sp * cy + sr * sy), cy * sr - cr * sp * sy, cr * cp);
        vec3(x * fx.0 + y * fy.0 + z * fz.0, x * fx.1 + y * fy.1 + z * fz.1, x * fx.2 + y * fy.2 + z * fz.2)
    });
    // RotateAngleAxis(vector, degrees, axis): Rodrigues' formula around the axis made safe, as
    // FVector::RotateAngleAxis writes it
    reg(w, &["KismetMathLibrary::RotateAngleAxis"], |_, _, a| {
        let [vx, vy, vz] = v3(&arg(a, 0));
        let [mut ax, mut ay, mut az] = v3(&arg(a, 2));
        let n = ax * ax + ay * ay + az * az;
        if n > 1e-8 {
            let k = 1.0 / n.sqrt();
            (ax, ay, az) = (ax * k, ay * k, az * k);
        } else {
            (ax, ay, az) = (0.0, 0.0, 0.0);
        }
        let ang = arg(a, 1).f().to_radians();
        let (s, c) = (ang.sin(), ang.cos());
        let (xx, yy, zz, xy, yz, zx) = (ax * ax, ay * ay, az * az, ax * ay, ay * az, az * ax);
        let (xs, ys, zs, omc) = (ax * s, ay * s, az * s, 1.0 - c);
        vec3(
            (omc * xx + c) * vx + (omc * xy - zs) * vy + (omc * zx + ys) * vz,
            (omc * xy + zs) * vx + (omc * yy + c) * vy + (omc * yz - xs) * vz,
            (omc * zx - ys) * vx + (omc * yz + xs) * vy + (omc * zz + c) * vz,
        )
    });
    // Percent_FloatFloat(A, B): FMath::Fmod, 0 for a B of 0
    reg(w, &["KismetMathLibrary::Percent_FloatFloat"], |_, _, a| fl(fmod(arg(a, 0).f(), arg(a, 1).f())));
    // TransformLocation(T, Location): the rotation applied to Scale3D * Location, plus Translation; the rotation a
    // quaternion (X, Y, Z, W) or, made by MakeTransform, a rotator
    reg(w, &["KismetMathLibrary::TransformLocation"], |_, _, a| {
        let t = arg(a, 0);
        let [px, py, pz] = v3(&arg(a, 1));
        let sc = t.get(crate::n!("Scale3D"));
        let (sx, sy, sz) = if sc.truthy() { (getf(&sc, "X", 1.0), getf(&sc, "Y", 1.0), getf(&sc, "Z", 1.0)) } else { (1.0, 1.0, 1.0) };
        let (x, y, z) = (px * sx, py * sy, pz * sz);
        let r = t.get(crate::n!("Rotation"));
        let (rx, ry, rz) = if matches!(&r, Value::Struct(s) if s.borrow().contains_key(&crate::n!("W"))) {
            // q v q*: v + 2w (u x v) + 2 u x (u x v)
            let (qx, qy, qz, qw) = (getf(&r, "X", 0.0), getf(&r, "Y", 0.0), getf(&r, "Z", 0.0), getf(&r, "W", 1.0));
            let (tx, ty, tz) = (2.0 * (qy * z - qz * y), 2.0 * (qz * x - qx * z), 2.0 * (qx * y - qy * x));
            (x + qw * tx + (qy * tz - qz * ty), y + qw * ty + (qz * tx - qx * tz), z + qw * tz + (qx * ty - qy * tx))
        } else {
            let (yaw, pitch, roll) = (getf(&r, "Yaw", 0.0).to_radians(), getf(&r, "Pitch", 0.0).to_radians(), getf(&r, "Roll", 0.0).to_radians());
            let (cy, sy, cp, sp, cr, sr) = (yaw.cos(), yaw.sin(), pitch.cos(), pitch.sin(), roll.cos(), roll.sin());
            let fx = (cp * cy, cp * sy, sp);
            let fy = (sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, -sr * cp);
            let fz = (-(cr * sp * cy + sr * sy), cy * sr - cr * sp * sy, cr * cp);
            (x * fx.0 + y * fy.0 + z * fz.0, x * fx.1 + y * fy.1 + z * fz.1, x * fx.2 + y * fy.2 + z * fz.2)
        };
        let tr = t.get(crate::n!("Translation"));
        vec3(rx + getf(&tr, "X", 0.0), ry + getf(&tr, "Y", 0.0), rz + getf(&tr, "Z", 0.0))
    });
    // InverseTransformLocation(T, Location) and InverseTransformDirection(T, Direction): (Location - Translation), or
    // Direction alone, turned back by the rotation (its inverse), then times the scale's safe reciprocal (a component
    // with |s| <= 1e-8 gives 0). The rotation a quaternion or, made by MakeTransform, a rotator, as TransformLocation
    // above. Callers: Yasuo's spell (which side of the target he dashes from), Smeech's spell (the beat missiles'
    // spawn offset and hover offsets).
    reg(w, &["KismetMathLibrary::InverseTransformLocation"], |_, _, a| inverse_transform(a, true));
    reg(w, &["KismetMathLibrary::InverseTransformDirection"], |_, _, a| inverse_transform(a, false));
    // TFTMathFunctionLibrary's ray functions. GetRayPoint(Ray, Distance): Origin + Direction * Distance, in doubles.
    reg(w, &["TFTMathFunctionLibrary::GetRayPoint"], |_, _, a| {
        let r = arg(a, 0);
        let ([ox, oy, oz], [dx, dy, dz], t) = (v3(&r.get(crate::n!("Origin"))), v3(&r.get(crate::n!("Direction"))), arg(a, 1).f());
        vec3(ox + dx * t, oy + dy * t, oz + dz * t)
    });
    // GetRaySphereIntersection(ray, centre, radius, >Distance1, >Distance2) -> Bool: both outputs start at the
    // largest float; d = Origin - Centre, b = d . Direction, disc = R * R - |d|^2 + b * b; disc < 0: no hit; disc ==
    // 0: one root -b; else -b - sqrt(disc) and sqrt(disc) - b. The larger root < 0: no hit (the outputs stay at the
    // largest float); the smaller < 0: it takes the larger's value and the count drops. A hit: Distance1 = the
    // smaller, Distance2 = the larger with two roots, else Distance1. Taliyah's spell picks the side of her wave by
    // the two ray points' distances to the safest hex.
    reg(w, &["TFTMathFunctionLibrary::GetRaySphereIntersection"], |_, _, a| {
        let r = arg(a, 0);
        let (o, d, c, rad) = (v3(&r.get(crate::n!("Origin"))), v3(&r.get(crate::n!("Direction"))), v3(&arg(a, 1)), arg(a, 2).f());
        let far = f32::MAX as f64;
        let (dx, dy, dz) = (o[0] - c[0], o[1] - c[1], o[2] - c[2]);
        let bb = dx * d[0] + dy * d[1] + dz * d[2];
        let disc = (rad * rad - (dx * dx + dy * dy + dz * dz)) + bb * bb;
        let roots = if disc < 0.0 {
            None
        } else if disc <= 0.0 {
            Some((-bb, -bb, 1))
        } else {
            Some((-bb - disc.sqrt(), disc.sqrt() - bb, 2))
        };
        let hit = match roots {
            Some((lo, hi, n)) if hi >= 0.0 => Some(if lo < 0.0 { (hi, hi, n - 1) } else { (lo, hi, n) }),
            _ => None,
        };
        let (d1, d2) = match hit {
            Some((lo, hi, n)) => (lo, if n < 2 { lo } else { hi }),
            None => (far, far),
        };
        out(a, 3, fl(d1));
        out(a, 4, fl(d2));
        b(hit.is_some())
    });
    // MakeRayFromPointDirection(origin, direction, is it normalized): without the flag a direction whose squared
    // length is over 1e-8 (as a float) is made a unit vector, else it is kept as it is
    reg(w, &["TFTMathFunctionLibrary::MakeRayFromPointDirection"], |_, _, a| {
        let mut d = v3(&arg(a, 1));
        let sq = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
        if !arg(a, 2).truthy() && sq > 9.99999993922529e-09 {
            let k = 1.0 / sq.sqrt();
            d = d.map(|x| x * k);
        }
        st(&[("Origin", arg(a, 0)), ("Direction", vec3(d[0], d[1], d[2]))])
    });
    // MakeRayFromPoints(A, B): from A toward B; closer than FLT_EPSILON: straight up
    reg(w, &["TFTMathFunctionLibrary::MakeRayFromPoints"], |_, _, a| {
        let (p, q) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let d = [q[0] - p[0], q[1] - p[1], q[2] - p[2]];
        let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        let d = if len >= 1.1920928955078125e-07 { d.map(|x| x * (1.0 / len)) } else { [0.0, 0.0, 1.0] };
        st(&[("Origin", arg(a, 0)), ("Direction", vec3(d[0], d[1], d[2]))])
    });
    reg(w, &["KismetMathLibrary::GetRotated2D"], |_, _, a| {
        let v = arg(a, 0);
        let ang = arg(a, 1).f().to_radians();
        let (x, y) = (getf(&v, "X", 0.0), getf(&v, "Y", 0.0));
        st(&[("X", fl(x * ang.cos() - y * ang.sin())), ("Y", fl(x * ang.sin() + y * ang.cos()))])
    });
    reg(w, &["KismetMathLibrary::ComposeRotators"], |_, _, a| {
        let (p, q) = (arg(a, 0), arg(a, 1));
        rot(
            getf(&p, "Pitch", 0.0) + getf(&q, "Pitch", 0.0),
            getf(&p, "Yaw", 0.0) + getf(&q, "Yaw", 0.0),
            getf(&p, "Roll", 0.0) + getf(&q, "Roll", 0.0),
        )
    });
    reg(w, &["KismetMathLibrary::MakeTransform"], |_, _, a| st(&[("Translation", arg(a, 0)), ("Rotation", arg(a, 1)), ("Scale3D", arg(a, 2))]));
    reg(w, &["KismetMathLibrary::BreakTransform"], |_, _, a| {
        let t = arg(a, 0);
        let or = |v: Value, d: Value| if v.truthy() { v } else { d };
        out(a, 1, or(t.get(crate::n!("Translation")), vec3(0.0, 0.0, 0.0)));
        out(a, 2, or(t.get(crate::n!("Rotation")), rot(0.0, 0.0, 0.0)));
        out(a, 3, or(t.get(crate::n!("Scale3D")), vec3(1.0, 1.0, 1.0)));
        Value::None
    });
    reg(w, &["KismetMathLibrary::RandomPointInBoundingBox"], |w, c, a| {
        w.note_draw(&format!("RandomPointInBoundingBox {}", c.caller.as_ref().map_or("?".to_string(), |o| o.cls.as_str().to_string())));
        // Min = Centre - Half, Max = Centre + Half; X, Y, Z drawn in turn, each Min + (Max - Min) * FRand()
        let (c, h) = (v3(&arg(a, 0)), v3(&arg(a, 1)));
        let mut o = [0.0; 3];
        for i in 0..3 {
            let (lo, hi) = (c[i] - h[i], c[i] + h[i]);
            o[i] = lo + (hi - lo) * w.frand();
        }
        vec3(o[0], o[1], o[2])
    });
    reg(w, &["KismetMathLibrary::MinOfIntArray"], |_, _, a| {
        let arr = arg(a, 0).items();
        if arr.is_empty() {
            out(a, 1, int(-1));
            out(a, 2, int(0));
            return Value::None;
        }
        let mut best = 0;
        for k in 1..arr.len() {
            if lt(&arr[k], &arr[best]) {
                best = k;
            }
        }
        out(a, 1, int(best as i64));
        out(a, 2, arr[best].clone());
        Value::None
    });
    reg(w, &["KismetMathLibrary::MaxOfIntArray"], |_, _, a| {
        let arr = arg(a, 0).items();
        if arr.is_empty() {
            out(a, 1, int(-1));
            out(a, 2, int(0));
            return Value::None;
        }
        let mut best = 0;
        for k in 1..arr.len() {
            if lt(&arr[best], &arr[k]) {
                best = k;
            }
        }
        out(a, 1, int(best as i64));
        out(a, 2, arr[best].clone());
        Value::None
    });
    for n in [
        "Conv_SRGBColorToVector",
        "Conv_ColorToLinearColor",
        "Conv_DoubleToLinearColor",
        "Conv_VectorToLinearColor",
        "Multiply_LinearColorLinearColor",
        "MakeColor",
        "Conv_RotatorToQuaternion",
    ] {
        w.register_native(&[&format!("KismetMathLibrary::{n}")], |_, _, _| Value::new_struct(Default::default()));
    }
    reg(w, &["KismetMathLibrary::BreakColor"], |_, _, a| {
        for i in 1..a.len() {
            out(a, i, fl(0.0));
        }
        Value::None
    });

    // ---------------------------------------------------------------- arrays
    // An array, map or set holds its items by value: what a script puts in is copied, a struct and the arrays in it
    // too, and so is what it takes out. The script goes on with its own local, which it often uses again for the next
    // item: Luden's Tempest keeps whom each corpse's bolts have been sent at, from one local struct for all.
    reg(w, &["KismetArrayLibrary::Array_Add"], |w, _, a| match list(&arg(a, 0)) {
        Some(l) => {
            l.borrow_mut().push(copy_value(&arg(a, 1)));
            int(l.borrow().len() as i64 - 1)
        }
        None => w.raise("Array_Add on nothing"),
    });
    reg(w, &["KismetArrayLibrary::Array_AddUnique"], |w, _, a| match list(&arg(a, 0)) {
        Some(l) => {
            let item = arg(a, 1);
            if index_of(&l.borrow(), &item) >= 0 {
                return int(-1);
            }
            l.borrow_mut().push(copy_value(&item));
            int(l.borrow().len() as i64 - 1)
        }
        None => w.raise("Array_AddUnique on nothing"),
    });
    reg(w, &["KismetArrayLibrary::Array_Append"], |w, _, a| match list(&arg(a, 0)) {
        Some(l) => {
            let more: Vec<Value> = arg(a, 1).items().iter().map(copy_value).collect();
            l.borrow_mut().extend(more);
            Value::None
        }
        None => w.raise("Array_Append on nothing"),
    });
    reg(w, &["KismetArrayLibrary::Array_Get"], |_, _, a| {
        // out of range: the item keeps the zero of its type the interpreter put in (vm INIT_OUTS)
        let i = arg(a, 1).i();
        if let Some(l) = list(&arg(a, 0)) {
            let v = {
                let l = l.borrow();
                if i >= 0 && (i as usize) < l.len() {
                    Some(l[i as usize].clone())
                } else {
                    None
                }
            };
            if let Some(v) = v {
                out(a, 2, copy_value(&v));
            }
        }
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Length"], |_, _, a| int(len_of(&arg(a, 0))));
    reg(w, &["KismetArrayLibrary::Array_LastIndex"], |_, _, a| int(len_of(&arg(a, 0)) - 1));
    reg(w, &["KismetArrayLibrary::Array_IsEmpty"], |_, _, a| b(!arg(a, 0).truthy()));
    reg(w, &["KismetArrayLibrary::Array_IsNotEmpty"], |_, _, a| b(arg(a, 0).truthy()));
    reg(w, &["KismetArrayLibrary::Array_IsValidIndex"], |_, _, a| {
        let i = arg(a, 1).i();
        b(!arg(a, 0).is_none() && i >= 0 && i < len_of(&arg(a, 0)))
    });
    // TFTMathSubsystem::GetElementCount: the items identical to the element
    reg(w, &["TFTMathSubsystem::GetElementCount"], |_, _, a| int(arg(a, 0).items().iter().filter(|x| same(x, &arg(a, 1))).count() as i64));
    // TFTMathSubsystem::GetArrayMode(Values, out Mode, out Count): for each item not identical to an earlier one, its
    // identical items from it to the end counted; the first with a strictly higher count is the mode (an empty array:
    // the zero value and 0)
    reg(w, &["TFTMathSubsystem::GetArrayMode"], |_, _, a| {
        let items = arg(a, 0).items();
        let (mut best, mut at) = (0i64, None);
        for i in 0..items.len() {
            if items[..i].iter().any(|x| same(x, &items[i])) {
                continue;
            }
            let n = items[i..].iter().filter(|x| same(x, &items[i])).count() as i64;
            if best < n {
                best = n;
                at = Some(i);
            }
        }
        out(a, 1, at.map_or(Value::None, |i| items[i].clone()));
        out(a, 2, int(best));
        Value::None
    });
    // TFTMathSubsystem::GetRayBoxIntersections(Box, Start, Direction): a 2D slab test. Nothing when X and Y of the
    // direction are both within 1e-4 (a float's). Per axis: a direction within 1e-8 must start inside the box (1e-4
    // slack) or nothing; else t at the box's two sides, sorted, near = max, far = min. When far >= 0 and near <= far:
    // the entry (Start + Dir * near) if near > 0, then the exit (Start + Dir * far) if far > near + 1e-4; each at Z =
    // (Min.Z + Max.Z) * 0.5
    reg(w, &["TFTMathSubsystem::GetRayBoxIntersections"], |_, _, a| {
        let bx = arg(a, 0);
        let (lo, hi) = (v3(&bx.get(crate::n!("Min"))), v3(&bx.get(crate::n!("Max"))));
        let (s, d) = (v3(&arg(a, 1)), v3(&arg(a, 2)));
        let eps = 9.999999747378752e-05;
        let mut outv = Vec::new();
        if !(eps < d[0].abs() || eps < d[1].abs()) {
            return Value::new_list(outv);
        }
        let (mut near, mut far) = (f64::MIN, f64::MAX);
        for k in 0..2 {
            if d[k].abs() <= 1e-08 {
                if s[k] < lo[k] - eps || hi[k] + eps < s[k] {
                    return Value::new_list(outv);
                }
            } else {
                let (t0, t1) = ((1.0 / d[k]) * (lo[k] - s[k]), (1.0 / d[k]) * (hi[k] - s[k]));
                let (a0, a1) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
                if near <= a0 {
                    near = a0;
                }
                if a1 <= far {
                    far = a1;
                }
            }
        }
        if 0.0 <= far && near <= far {
            let z = (lo[2] + hi[2]) * 0.5;
            if 0.0 < near {
                outv.push(vec3(s[0] + d[0] * near, s[1] + d[1] * near, z));
            }
            if near + eps < far {
                outv.push(vec3(s[0] + d[0] * far, s[1] + d[1] * far, z));
            }
        }
        Value::new_list(outv)
    });
    // TFTMathSubsystem::GetRandomPointOnBoxPerimeter(Box): r = FRand(), s = 2 (W + H) r on the 2D box's perimeter: up
    // the Min.X side, along Max.Y, down the Max.X side, back along Min.Y; Z = Min.Z + Max.Z * 0.5
    reg(w, &["TFTMathSubsystem::GetRandomPointOnBoxPerimeter"], |w, c, a| {
        let bx = arg(a, 0);
        let (lo, hi) = (v3(&bx.get(crate::n!("Min"))), v3(&bx.get(crate::n!("Max"))));
        // one rand() a call, or a given call's number
        let r = match queue_of(w, c, QUEUE_PERIMETER) {
            Some(vals) => {
                let mut used = 0;
                let r = frand_of(next_of(w, &vals, &mut used, "GetRandomPointOnBoxPerimeter"));
                crate::draw_audit::left_in_call(w, "GetRandomPointOnBoxPerimeter", vals.len(), used);
                (r + 0.0) as f64
            }
            None if w.draw_strict.get() => (frand_of(w.rand_raw()) + 0.0) as f64,
            None => {
                w.note_draw("GetRandomPointOnBoxPerimeter");
                (w.frand32() + 0.0) as f64
            }
        };
        let (wd, ht) = (hi[0] - lo[0], hi[1] - lo[1]);
        let half = wd + ht;
        let s = (half + half) * r;
        let (x, y) = if s < ht {
            (lo[0], lo[1] + s)
        } else if s < half {
            (lo[0] + (s - ht), hi[1])
        } else if s < wd + ht + ht {
            (hi[0], hi[1] - (s - half))
        } else {
            (hi[0] - (s - (wd + ht + ht)), lo[1])
        };
        vec3(x, y, lo[2] + hi[2] * 0.5)
    });
    // Array_Identical(A, B): two arrays of one type with the same length whose entries, each with the one at its
    // place, are equal; two empty ones are. Cheat Code finds with it how much of the sequence the player's last
    // actions make up.
    reg(w, &["KismetArrayLibrary::Array_Identical"], |_, _, a| {
        let (x, y) = (arg(a, 0).items(), arg(a, 1).items());
        b(x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| same(p, q)))
    });
    reg(w, &["KismetArrayLibrary::Array_Contains"], |_, _, a| b(index_of(&arg(a, 0).items(), &arg(a, 1)) >= 0));
    reg(w, &["KismetArrayLibrary::Array_Find"], |_, _, a| int(index_of(&arg(a, 0).items(), &arg(a, 1))));
    reg(w, &["KismetArrayLibrary::Array_Clear", "BlueprintSetLibrary::Set_Clear"], |_, _, a| {
        if let Some(l) = list(&arg(a, 0)) {
            l.borrow_mut().clear();
        }
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_RemoveItem"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_RemoveItem on nothing") };
        let item = arg(a, 1);
        let mut found = false;
        loop {
            let i = index_of(&l.borrow(), &item);
            if i < 0 {
                break;
            }
            l.borrow_mut().remove(i as usize);
            found = true;
        }
        b(found)
    });
    reg(w, &["KismetArrayLibrary::Array_Remove"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_Remove on nothing") };
        let i = arg(a, 1).i();
        if i >= 0 && (i as usize) < l.borrow().len() {
            l.borrow_mut().remove(i as usize);
        }
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Insert"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_Insert on nothing") };
        let i = arg(a, 2).i();
        if i >= 0 && (i as usize) <= l.borrow().len() {
            l.borrow_mut().insert(i as usize, copy_value(&arg(a, 1)));
        }
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Set"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_Set on nothing") };
        let i = arg(a, 1).i();
        let fit = opt(a, 3, b(false)).truthy();
        let mut l = l.borrow_mut();
        if i >= l.len() as i64 && fit {
            l.resize((i + 1) as usize, Value::None);
        }
        if i >= 0 && (i as usize) < l.len() {
            l[i as usize] = copy_value(&arg(a, 2));
        }
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Resize"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_Resize on nothing") };
        let n = arg(a, 1).i().max(0) as usize;
        l.borrow_mut().resize(n, Value::None);
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Swap"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_Swap on nothing") };
        let (i, j) = (arg(a, 1).i(), arg(a, 2).i());
        let n = l.borrow().len() as i64;
        if 0 <= i && i < n && 0 <= j && j < n {
            l.borrow_mut().swap(i as usize, j as usize);
        }
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Reverse"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_Reverse on nothing") };
        l.borrow_mut().reverse();
        Value::None
    });
    // SortIntArray(&array, stable, order): order 0 ascending, 1 descending. Equal integers are alike, so the stable
    // and the unstable sort give the same list.
    reg(w, &["KismetArrayLibrary::SortIntArray"], |_, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return Value::None };
        let desc = opt(a, 2, int(0)).i() != 0;
        l.borrow_mut().sort_by(|x, y| if desc { y.i().cmp(&x.i()) } else { x.i().cmp(&y.i()) });
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Random"], |w, c, a| {
        let arr = arg(a, 0).items();
        if arr.is_empty() {
            out(a, 2, int(-1)); // the item keeps the zero of its type (vm INIT_OUTS)
            return Value::None;
        }
        // one rand(), index = min(trunc(FRand x n), n - 1). A given call gives the number; a missing one is flagged
        // (queue_of) and the world draws, unaudited
        let n = arr.len() as i64;
        // (which line an army's voice says: nothing hangs on it, so its draws are never given ones)
        let voice = c.caller.as_ref().is_some_and(|o| o.cls == crate::n!("GA_ArmyVOEvents_C"));
        let i = match (!voice).then(|| queue_of(w, c, QUEUE_ARRAY_RANDOM)).flatten() {
            Some(vals) => {
                let mut used = 0;
                let r = next_of(w, &vals, &mut used, "Array_Random");
                crate::draw_audit::left_in_call(w, "Array_Random", vals.len(), used);
                index_of_frand(frand_of(r), n)
            }
            None if w.draw_strict.get() => index_of_frand(frand_of(w.rand_raw()), n),
            None => {
                tft_rng::tape::say("Array_Random", || c.caller.as_ref().map_or(String::new(), |o| o.cls.as_str().to_owned()));
                w.rand_range(0, n - 1)
            }
        };
        out(a, 1, copy_value(&arr[i as usize]));
        out(a, 2, int(i));
        Value::None
    });
    reg(w, &["KismetArrayLibrary::Array_Shuffle"], |w, c, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Array_Shuffle on nothing") };
        // a given call: its numbers, turned into swaps by shuffle_swaps
        if let Some(vals) = queue_of(w, c, QUEUE_SHUFFLE) {
            let n = l.borrow().len();
            let mut used = 0;
            for (i, j) in shuffle_swaps(n, || next_of(w, &vals, &mut used, "Array_Shuffle")) {
                l.borrow_mut().swap(i, j);
            }
            crate::draw_audit::left_in_call(w, "Array_Shuffle", vals.len(), used);
            return Value::None;
        }
        if w.draw_strict.get() {
            // the missing call is flagged (queue_of); the stand-in numbers are the world's, unaudited
            let n = l.borrow().len();
            for (i, j) in shuffle_swaps(n, || w.rand_raw()) {
                l.borrow_mut().swap(i, j);
            }
            return Value::None;
        }
        // for i in 0..=last, the last one too (its draw changes nothing): a shuffle of n items draws n numbers
        let last = l.borrow().len() as i64 - 1;
        for i in 0..=last {
            tft_rng::tape::say("Array_Shuffle", || c.caller.as_ref().map_or(String::new(), |o| o.cls.as_str().to_owned()));
            let j = w.rand_range(i, last);
            if i != j {
                l.borrow_mut().swap(i as usize, j as usize);
            }
        }
        Value::None
    });

    // ---------------------------------------------------------------- maps and sets
    reg(w, &["BlueprintMapLibrary::Map_Find"], |_, _, a| {
        let k = freeze(&arg(a, 1));
        if let Value::Map(m) = arg(a, 0) {
            let got = m.borrow().get(&k).cloned();
            if let Some(v) = got {
                out(a, 2, copy_value(&v));
                return b(true);
            }
        }
        b(false)
    });
    reg(w, &["BlueprintMapLibrary::Map_Add"], |w, _, a| match arg(a, 0) {
        Value::Map(m) => {
            m.borrow_mut().insert(freeze(&arg(a, 1)), copy_value(&arg(a, 2)));
            Value::None
        }
        _ => w.raise("Map_Add on nothing"),
    });
    reg(w, &["BlueprintMapLibrary::Map_Remove"], |w, _, a| match arg(a, 0) {
        Value::Map(m) => b(m.borrow_mut().shift_remove(&freeze(&arg(a, 1))).is_some()),
        _ => w.raise("Map_Remove on nothing"),
    });
    reg(w, &["BlueprintTypeConversions::ConvertMapType"], |_, _, a| match arg(a, 0) {
        Value::Map(m) => Value::new_map(
            m.borrow()
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        match v {
                            Value::Float(f) => Value::Float(f32r(*f)),
                            other => other.clone(),
                        },
                    )
                })
                .collect(),
        ),
        _ => Value::new_map(Default::default()),
    });
    reg(w, &["BlueprintMapLibrary::Map_Contains"], |_, _, a| match arg(a, 0) {
        Value::Map(m) => b(m.borrow().contains_key(&freeze(&arg(a, 1)))),
        _ => b(false),
    });
    reg(w, &["BlueprintMapLibrary::Map_Length", "BlueprintSetLibrary::Set_Length"], |_, _, a| int(len_of(&arg(a, 0))));
    reg(w, &["BlueprintMapLibrary::Map_IsEmpty", "BlueprintSetLibrary::Set_IsEmpty"], |_, _, a| b(!arg(a, 0).truthy()));
    reg(w, &["BlueprintMapLibrary::Map_IsNotEmpty"], |_, _, a| b(arg(a, 0).truthy()));
    reg(w, &["BlueprintMapLibrary::Map_Clear"], |w, _, a| match arg(a, 0) {
        Value::Map(m) => {
            m.borrow_mut().clear();
            Value::None
        }
        _ => w.raise("Map_Clear on nothing"),
    });
    reg(w, &["BlueprintMapLibrary::Map_Keys"], |_, _, a| {
        let keys = match arg(a, 0) {
            Value::Map(m) => m.borrow().keys().map(thaw).collect(),
            _ => Vec::new(),
        };
        out(a, 1, Value::new_list(keys));
        Value::None
    });
    reg(w, &["BlueprintMapLibrary::Map_Values"], |_, _, a| {
        let vals = match arg(a, 0) {
            Value::Map(m) => m.borrow().values().map(copy_value).collect(),
            _ => Vec::new(),
        };
        out(a, 1, Value::new_list(vals));
        Value::None
    });
    // Scripts walk maps by index: the index is logical, the i-th live pair in slot order (value.rs ScriptMap), so
    // Map_GetLastIndex is the live count - 1, -1 when empty
    reg(w, &["BlueprintMapLibrary::Map_GetLastIndex"], |_, _, a| match arg(a, 0) {
        Value::Map(m) => Value::Int(m.borrow().len() as i64 - 1),
        _ => Value::Int(-1),
    });
    reg(w, &["BlueprintMapLibrary::Map_IsValidIndex"], |_, _, a| match arg(a, 0) {
        Value::Map(m) => {
            let i = arg(a, 1).i();
            Value::Bool(i >= 0 && (i as usize) < m.borrow().len())
        }
        _ => Value::Bool(false),
    });
    reg(w, &["BlueprintMapLibrary::Map_GetKeyValueByIndex"], |_, _, a| {
        if let Value::Map(m) = arg(a, 0) {
            let m = m.borrow();
            // a negative index steps no pair of a map with holes: its first pair
            let i = if m.has_holes() { arg(a, 1).i().max(0) } else { arg(a, 1).i() };
            if i >= 0 && (i as usize) < m.len() {
                let (k, v) = m.get_index(i as usize).unwrap();
                out(a, 2, thaw(k));
                out(a, 3, copy_value(v));
            }
        }
        Value::None
    });
    reg(w, &["BlueprintSetLibrary::Set_Add"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Set_Add on nothing") };
        let item = arg(a, 1);
        if index_of(&l.borrow(), &item) < 0 {
            l.borrow_mut().push(copy_value(&item));
        }
        Value::None
    });
    reg(w, &["BlueprintSetLibrary::Set_AddItems"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Set_AddItems on nothing") };
        for item in arg(a, 1).items() {
            if index_of(&l.borrow(), &item) < 0 {
                l.borrow_mut().push(copy_value(&item));
            }
        }
        Value::None
    });
    reg(w, &["BlueprintSetLibrary::Set_Remove"], |w, _, a| {
        let Some(l) = list(&arg(a, 0)) else { return w.raise("Set_Remove on nothing") };
        let i = index_of(&l.borrow(), &arg(a, 1));
        if i >= 0 {
            l.borrow_mut().remove(i as usize);
            return b(true);
        }
        b(false)
    });
    reg(w, &["BlueprintSetLibrary::Set_Contains"], |_, _, a| b(index_of(&arg(a, 0).items(), &arg(a, 1)) >= 0));
    reg(w, &["BlueprintSetLibrary::Set_ToArray"], |_, _, a| {
        out(a, 1, copy_value(&Value::new_list(arg(a, 0).items())));
        Value::None
    });
    reg(w, &["BlueprintSetLibrary::Set_GetItemByIndex"], |_, _, a| {
        let l = arg(a, 0).items();
        let i = arg(a, 1).i();
        if i >= 0 && (i as usize) < l.len() {
            out(a, 2, copy_value(&l[i as usize])); // else the item stays as it was
        }
        Value::None
    });
    reg(w, &["BlueprintSetLibrary::Set_Difference"], |_, _, a| {
        let (x, y) = (arg(a, 0).items(), arg(a, 1).items());
        out(a, 2, copy_value(&Value::new_list(x.into_iter().filter(|v| index_of(&y, v) < 0).collect())));
        Value::None
    });
    reg(w, &["BlueprintSetLibrary::Set_Union"], |_, _, a| {
        let mut o = arg(a, 0).items();
        for v in arg(a, 1).items() {
            if index_of(&o, &v) < 0 {
                o.push(v);
            }
        }
        out(a, 2, copy_value(&Value::new_list(o)));
        Value::None
    });
    reg(w, &["BlueprintSetLibrary::Set_Intersection"], |_, _, a| {
        let (x, y) = (arg(a, 0).items(), arg(a, 1).items());
        out(a, 2, copy_value(&Value::new_list(x.into_iter().filter(|v| index_of(&y, v) >= 0).collect())));
        Value::None
    });

    // ---------------------------------------------------------------- strings, text, names
    reg(w, &["KismetStringLibrary::Concat_StrStr"], |_, _, a| s(&(pstr(&arg(a, 0)) + &pstr(&arg(a, 1)))));
    reg(
        w,
        &[
            "KismetStringLibrary::Conv_IntToString",
            "KismetStringLibrary::Conv_ByteToString",
            "KismetStringLibrary::Conv_Int64ToString",
            "KismetStringLibrary::Conv_NameToString",
            "KismetStringLibrary::Conv_StringToName",
            "KismetStringLibrary::Conv_VectorToString",
            "KismetStringLibrary::Conv_RotatorToString",
        ],
        |_, _, a| s(&pstr(&arg(a, 0))),
    );
    reg(w, &["KismetStringLibrary::Conv_DoubleToString", "KismetStringLibrary::Conv_FloatToString"], |_, _, a| s(&float_repr(arg(a, 0).f())));
    reg(w, &["KismetStringLibrary::Conv_BoolToString"], |_, _, a| s(if arg(a, 0).truthy() { "true" } else { "false" }));
    reg(w, &["KismetStringLibrary::Conv_ObjectToString", "KismetTextLibrary::Conv_ObjectToText"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) => Value::Str(o.name),
        _ => s("None"),
    });
    // base 10: leading blanks, one sign, then the digits up to the first other character ("12abc" 12, "3.7" 3, none
    // 0)
    reg(w, &["KismetStringLibrary::Conv_StringToInt"], |_, _, a| {
        let t = pstr(&arg(a, 0));
        let t = t.trim_start();
        let (neg, t) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        let n = t.chars().map_while(|c| c.to_digit(10)).fold(0i64, |n, d| n.saturating_mul(10).saturating_add(d as i64));
        int(i32w(if neg { -n } else { n }))
    });
    // On UTF-16 characters: GetSubstring(S, Start, Length): a Length below 0 gives "", else from Start held to [0,
    // len] up to min(len, the unheld Start + Length); Left(S, N) the first N, held to [0, len];
    // GetCharacterArrayFromString one string per character
    reg(w, &["KismetStringLibrary::GetSubstring"], |_, _, a| {
        let t = utf16(&arg(a, 0));
        let (start, n, len) = (arg(a, 1).i(), arg(a, 2).i(), t.len() as i64);
        if n < 0 {
            return s("");
        }
        let from = start.clamp(0, len);
        let to = (start + n).min(len).max(from);
        s(&String::from_utf16_lossy(&t[from as usize..to as usize]))
    });
    reg(w, &["KismetStringLibrary::Left"], |_, _, a| {
        let t = utf16(&arg(a, 0));
        s(&String::from_utf16_lossy(&t[..arg(a, 1).i().clamp(0, t.len() as i64) as usize]))
    });
    reg(w, &["KismetStringLibrary::GetCharacterArrayFromString"], |_, _, a| {
        let t = utf16(&arg(a, 0));
        Value::new_list(t.iter().map(|c| s(&String::from_utf16_lossy(&[*c]))).collect())
    });
    reg(w, &["KismetStringLibrary::Len"], |_, _, a| int(if arg(a, 0).truthy() { pstr(&arg(a, 0)).chars().count() as i64 } else { 0 }));
    reg(w, &["KismetStringLibrary::Contains"], |_, _, a| {
        let (t, sub) = (pstr(&arg(a, 0)), pstr(&arg(a, 1)));
        if opt(a, 2, b(false)).truthy() {
            b(t.contains(&sub))
        } else {
            b(t.to_lowercase().contains(&sub.to_lowercase()))
        }
    });
    reg(w, &["KismetStringLibrary::IsEmpty", "KismetTextLibrary::TextIsEmpty"], |_, _, a| b(!arg(a, 0).truthy()));
    reg(
        w,
        &[
            "KismetStringLibrary::BuildString_Int",
            "KismetStringLibrary::BuildString_Double",
            "KismetStringLibrary::BuildString_Name",
            "KismetStringLibrary::BuildString_Object",
            "KismetStringLibrary::BuildString_Bool",
        ],
        |_, _, a| s(&format!("{}{}{}{}", pstr(&arg(a, 0)), pstr(&arg(a, 1)), pstr(&arg(a, 2)), pstr(&arg(a, 3)))),
    );
    reg(w, &["KismetTextLibrary::Conv_TextToString", "KismetTextLibrary::Conv_StringToText", "KismetTextLibrary::Conv_NameToText"], |_, _, a| {
        match arg(a, 0) {
            Value::None => s(""),
            v => s(&pstr(&v)),
        }
    });
    for n in ["Conv_IntToText", "Conv_DoubleToText", "Conv_NumericPropertyToText", "Conv_ByteToText", "Conv_BoolToText", "AsPercent_Float", "AsCurrencyBase"] {
        w.register_native(&[&format!("KismetTextLibrary::{n}")], |_, _, a| s(&pstr(&arg(a, 0))));
    }
    reg(w, &["KismetTextLibrary::Format"], |_, _, a| s(&pstr(&arg(a, 0))));
    reg(w, &["KismetTextLibrary::GetEmptyText"], |_, _, _| s(""));
    // a new container of the input's explicit tags, in their order, each once, that stand under Root and are not Root
    // itself; no Root: none
    reg(w, &["RGIGameplayTagsBlueprintLibrary::GetTagsUnderRoot"], |_, _, a| {
        let root = T::name_of(&arg(a, 1));
        T::container(T::names(&arg(a, 0)).into_iter().filter(|t| T::valid_name(root) && *t != root && T::matches(*t, root)))
    });

    // ---------------------------------------------------------------- KismetSystemLibrary: plain values
    reg(w, &["KismetSystemLibrary::IsValid"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) => {
            // a null or garbage object only ("@destroyed": an ended ability instance, a rule after its evaluation, an
            // actor taken away by K2_DestroyActor). An actor back in its pool (ActorN::destroyed: a dead summon, a
            // sold unit, a finished projectile) is valid: what refuses it is the native called next (pool_tested.rs)
            let flag = matches!(o.props().get(&crate::n!("@destroyed")), Some(Value::Bool(true)));
            // an ended gameplay task is garbage, so IsValid is false: Twisted Fate's spell ends its card's timeline
            // task at the hit and its arrival handler hits again only while that task is valid
            let ended = o.ext_ref().and_then(|e| e.as_task()).map_or(false, |t| t.base().ended.get());
            b(!flag && !ended)
        }
        _ => b(false),
    });
    reg(w, &["KismetSystemLibrary::IsValidClass"], |_, _, a| b(matches!(arg(a, 0), Value::Class(_))));
    reg(w, &["KismetSystemLibrary::IsValidSoftObjectReference", "KismetSystemLibrary::IsValidSoftClassReference"], |_, _, a| {
        b(matches!(arg(a, 0), Value::Soft(_) | Value::Obj(_) | Value::Class(_)))
    });
    reg(
        w,
        &[
            "KismetSystemLibrary::MakeLiteralByte",
            "KismetSystemLibrary::MakeLiteralInt",
            "KismetSystemLibrary::MakeLiteralBool",
            "KismetSystemLibrary::MakeLiteralDouble",
            "KismetSystemLibrary::MakeLiteralFloat",
            "KismetSystemLibrary::MakeLiteralString",
            "KismetSystemLibrary::MakeLiteralName",
            "KismetSystemLibrary::MakeLiteralText",
            "KismetSystemLibrary::MakeLiteralInt64",
            "KismetSystemLibrary::Conv_ObjectToSoftObjectReference",
            // Conv_SoftObjRefToSoftObjPath: a soft reference and its path are the same value here (an asset by its path)
            "KismetSystemLibrary::Conv_SoftObjRefToSoftObjPath",
            "KismetSystemLibrary::Conv_ClassToSoftClassReference",
        ],
        |_, _, a| arg(a, 0),
    );
    reg(w, &["KismetSystemLibrary::GetObjectName", "KismetSystemLibrary::GetDisplayName"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) => Value::Str(o.name),
        _ => s("None"),
    });
    reg(w, &["KismetSystemLibrary::GetPathName"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) => Value::Str(o.path.filter(|p| !p.as_str().is_empty()).unwrap_or(o.name)),
        _ => s("None"),
    });
    reg(w, &["KismetSystemLibrary::GetOuterObject"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) => o.outer().map(Value::Obj).unwrap_or(Value::None),
        _ => Value::None,
    });
    reg(w, &["KismetSystemLibrary::GetObjectClass", "GameplayStatics::GetObjectClass"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) => Value::Class(o.cls),
        _ => Value::None,
    });
    reg(w, &["KismetSystemLibrary::GetClassDisplayName"], |_, _, a| match arg(a, 0) {
        Value::Class(c) => Value::Str(c),
        _ => s("None"),
    });
    reg(w, &["KismetSystemLibrary::IsServer", "KismetSystemLibrary::IsDedicatedServer"], |_, _, _| b(true));
    reg(w, &["KismetSystemLibrary::IsStandalone"], |_, _, _| b(false));
    reg(w, &["KismetSystemLibrary::NotEqual_SoftObjectReference"], |_, _, a| b(!py_eq(&arg(a, 0), &arg(a, 1))));
    reg(w, &["KismetSystemLibrary::EqualEqual_SoftObjectReference"], |_, _, a| b(py_eq(&arg(a, 0), &arg(a, 1))));
    for n in [
        "PrintString",
        "PrintText",
        "PrintWarning",
        "RaiseScriptError",
        "DrawDebugSphere",
        "DrawDebugString",
        "DrawDebugLine",
        "DrawDebugBox",
        "DrawDebugPoint",
        "DrawDebugArrow",
        "DrawDebugCircle",
        "ExecuteConsoleCommand",
        "LogString",
    ] {
        w.register_native(&[&format!("KismetSystemLibrary::{n}")], |_, _, _| Value::None);
    }
    reg(w, &["KismetSystemLibrary::ClassIsChildOf", "KismetMathLibrary::ClassIsChildOf"], |w, _, a| match (arg(a, 0), arg(a, 1)) {
        (Value::Class(t), Value::Class(p)) => b(w.image.is_a(t, p)),
        _ => b(false),
    });
    reg(
        w,
        &[
            "KismetSystemLibrary::Conv_SoftObjectReferenceToObject",
            "KismetSystemLibrary::LoadAsset_Blocking",
            "KismetSystemLibrary::Conv_SoftClassReferenceToClass",
            "KismetSystemLibrary::LoadClassAsset_Blocking",
        ],
        |w, _, a| soft_to_object(w, &arg(a, 0)),
    );
    let by_name: crate::vm::NativeFn = |_, _, a| {
        if let (Value::Obj(o), n) = (arg(a, 0), arg(a, 1)) {
            o.set(Name::new(&text(&n)), arg(a, 2));
        }
        Value::None
    };
    for n in [
        "Bool", "Int", "Int64", "Byte", "Double", "Float", "Object", "Class", "Name", "String", "Text", "Vector", "Rotator", "LinearColor",
        "Transform", "Structure", "SoftObject", "SoftClass", "Interface", "Vector3f", "CollisionProfileName", "FieldPath",
    ] {
        w.register_native(&[&format!("KismetSystemLibrary::Set{n}PropertyByName")], by_name);
    }
    reg(w, &["KismetArrayLibrary::SetArrayPropertyByName", "BlueprintMapLibrary::SetMapPropertyByName", "BlueprintSetLibrary::SetSetPropertyByName"], by_name);

    // ---------------------------------------------------------------- latent actions
    reg(w, &["KismetSystemLibrary::Delay"], |w, _, a| {
        start_latent(w, arg(a, 2), Wait::Delay(arg(a, 1).f() as f32), false);
        Value::None
    });
    reg(w, &["KismetSystemLibrary::RetriggerableDelay"], |w, _, a| {
        start_latent(w, arg(a, 2), Wait::Delay(arg(a, 1).f() as f32), true);
        Value::None
    });
    reg(w, &["KismetSystemLibrary::DelayUntilNextTick"], |w, _, a| {
        start_latent(w, arg(a, 1), Wait::NextTick, false);
        Value::None
    });
    reg(w, &["KismetSystemLibrary::DelayUntilNextFrame"], |w, _, a| {
        start_latent(w, arg(a, 1), Wait::NextFrame, false);
        Value::None
    });
    reg(w, &["KismetSystemLibrary::GetGameTimeInSeconds"], |w, _, _| fl(w.now.get()));
    // an unbound delegate sets and draws nothing; ONE rand() drawn on every call (the first delay +=
    // FMath::RandRange(-Variance, Variance), a variance of 0 too) in 32-bit floats; the timer already set for the
    // same delegate is cleared; a Time of 0 or less sets no timer; a first delay below 0 is the Time.
    reg(w, &["KismetSystemLibrary::K2_SetTimerDelegate"], |w, c, a| {
        let d = arg(a, 0);
        let Value::Delegate(Some(obj), func) = d else { return st(&[("Handle", int(0))]) };
        if w.image.find_function(obj.cls, func).is_none() {
            return st(&[("Handle", int(0))]);
        }
        let t0 = arg(a, 1).f() as f32;
        let looping = opt(a, 2, b(false)).truthy();
        let sd = opt(a, 4, fl(0.0)).f() as f32;
        let v = opt(a, 5, fl(0.0)).f() as f32;
        // one rand() on every call whose delegate is bound and whose object has a world, at set time, a variance of 0
        // too; a given call gives its number
        let r = match queue_of(w, c, QUEUE_TIMER) {
            Some(vals) => {
                let mut used = 0;
                let r = frand_of(next_of(w, &vals, &mut used, "K2_SetTimerDelegate"));
                crate::draw_audit::left_in_call(w, "K2_SetTimerDelegate", vals.len(), used);
                r
            }
            None if w.draw_strict.get() => frand_of(w.rand_raw()),
            None => {
                if v != 0.0 {
                    w.note_draw("K2_SetTimerDelegate deviation");
                }
                tft_rng::tape::say("timer", || c.caller.as_ref().map_or(String::new(), |o| o.cls.as_str().to_owned()));
                w.frand32()
            }
        };
        let first = (v + v) * r - v + sd + t0;
        // the timer already set for the same delegate is cleared
        {
            let owners = w.part::<TimerOwners>("timer owners");
            let handles = w.part::<TimerHandles>("timer handles");
            for (h0, (o0, f0)) in owners.0.borrow().iter() {
                if Rc::ptr_eq(o0, &obj) && *f0 == func {
                    if let Some(t0) = handles.0.borrow().get(h0) {
                        t0.dead.set(true);
                    }
                }
            }
        }
        if t0 <= 0.0 {
            return st(&[("Handle", int(0))]);
        }
        let owner = (obj.clone(), func);
        let t = w.set_timer(
            if first >= 0.0 { first as f64 } else { t0 as f64 },
            Box::new(move |w: &World| {
                w.call(&obj, func.as_str(), vec![]);
            }),
            if looping { t0 as f64 } else { 0.0 },
        );
        t.once.set(opt(a, 3, b(false)).truthy()); // once per frame at most
        *t.object.borrow_mut() = Rc::downgrade(&owner.0);
        // its name for the order of timers due at the same time (World::pop_tied): the ability's owner and
        // "class::function" (an item's ability system is keyed "DA_Item@holder": its timer is named by the holder; a
        // trait's, "DA_KDA19@1", keeps its whole name)
        if let Some(ab) = crate::asc::ability_of(&owner.0) {
            let k = ab.asc().owner_key();
            let item = crate::items::item_of(&ab.asc().owner()).is_some();
            let unit = k.as_str().rsplit_once('@').filter(|_| item).map_or(k, |(_, h)| Name::new(h));
            *t.key.borrow_mut() = Some((unit, Name::new(&format!("{}::{}", owner.0.cls.as_str(), func.as_str()))));
        }
        let h = w.handle();
        w.part::<TimerHandles>("timer handles").0.borrow_mut().insert(h, t);
        w.part::<TimerOwners>("timer owners").0.borrow_mut().insert(h, owner);
        st(&[("Handle", int(h))])
    });
    reg(w, &["KismetSystemLibrary::K2_ClearAndInvalidateTimerHandle", "KismetSystemLibrary::K2_ClearTimerHandle"], |w, _, a| {
        let handle = arg(a, 1);
        let h = match handle.get(crate::n!("Handle")) {
            Value::None => 0,
            v => v.i(),
        };
        let t = w.part::<TimerHandles>("timer handles").0.borrow_mut().shift_remove(&h);
        if let Some(t) = t {
            t.dead.set(true);
        }
        set_field(&handle, "Handle", int(0));
        Value::None
    });
    // the handle is not 0 (whether its timer still runs is not asked)
    reg(w, &["KismetSystemLibrary::K2_IsValidTimerHandle"], |_, _, a| {
        let h = match arg(a, 0).get(crate::n!("Handle")) {
            Value::None => 0,
            v => v.i(),
        };
        b(h != 0)
    });
    reg(w, &["KismetSystemLibrary::K2_InvalidateTimerHandle"], |_, _, a| {
        let handle = arg(a, 0);
        set_field(&handle, "Handle", int(0));
        handle
    });
}

/// False when the weight is 0 or less (no number drawn), else rand <= weight; an auto attack takes its given crit
/// when crits are given.
fn random_bool_with_weight(w: &World, c: &Ctx, a: &[Value]) -> Value {
    let weight = arg(a, 0).f();
    let script = w.part::<CritScript>("crit script");
    if let Some(sc) = script.0.borrow().as_ref() {
        if let Some(caller) = &c.caller {
            if caller.cls == crate::n!("GA_AutoAttack_C") {
                if let Some(ab) = crate::asc::ability_of(caller) {
                    let key = ab.asc().owner_key();
                    let n = match script.1.borrow_mut().as_mut() {
                        Some(calls) => {
                            let k = calls.entry(key.clone()).or_insert(0);
                            *k += 1;
                            *k - 1
                        }
                        None => w.launches.borrow().get(&key).copied().unwrap_or(0) as usize,
                    };
                    // past the given rolls when every draw must be given: a missing draw (draw_audit.rs), not a
                    // silent "no crit"
                    if w.draw_strict.get() && script.1.borrow().is_some() && sc.get(&key).map_or(0, |v| v.len()) <= n {
                        crate::draw_audit::flag(w, crate::draw_audit::Flag::DrawMissing, format!("auto-attack roll {n} of {key}"));
                    }
                    return b(weight > 0.0 && sc.get(&key).and_then(|v| v.get(n)).copied().unwrap_or(false));
                }
            }
        }
    }
    // a given roll of this script: the owner's rolls in order. Taken before the weight test: the given list holds
    // every call, a weight-0 call too
    if w.part::<KrandScript>("krand script").0.borrow().contains_key(&(crate::n!("@wrolls"), KRAND_WROLL)) && krand_key(c).is_some() {
        if let Some(v) = krand_of(w, c, KRAND_WROLL) {
            return b(weight > 0.0 && v != 0);
        }
    }
    if weight <= 0.0 {
        return b(false);
    }
    // (on a tape: whose roll it is)
    let whose = tft_rng::tape::on().then(|| c.caller.as_ref().and_then(crate::asc::ability_of).map(|ab| format!("@{}", ab.asc().owner_key().as_str().replace(' ', "_")))).flatten().unwrap_or_default();
    w.note_draw(&format!("RandomBoolWithWeight (not an attack's crit) {}{whose}", c.caller.as_ref().map_or("?".to_string(), |o| o.cls.as_str().to_string())));
    b(w.frand32() <= weight as f32)
}
