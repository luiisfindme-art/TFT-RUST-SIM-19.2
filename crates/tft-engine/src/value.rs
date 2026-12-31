//! The values the game's scripts and the engine work with:
//!   a struct          [`Value::Struct`]: an ordered map of field name -> value, shared by reference until copied
//!   an array, a set   [`Value::List`]
//!   a map             [`Value::Map`]: keyed by [`Key`] (a value frozen: a struct becomes its sorted items)
//!   an object         [`Value::Obj`] (identity), a class [`Value::Class`], an asset not loaded [`Value::Soft`],
//!                     a field of a class [`Value::Field`], a bound function [`Value::Delegate`]
//!   names and strings [`Value::Str`] (interned), enums and integers [`Value::Int`]
//!   engine objects    [`Value::Ext`]: a spec, an active effect, a timer ... (identity)
//! `copy_value` copies structs and arrays all the way down (what a script's assignment does); objects stay shared.

use std::any::Any;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::fx::IndexMap;
pub use tft_match::Name;

pub type Fields = IndexMap<Name, Value>;
pub type StructRef = Rc<RefCell<Fields>>;
/// a function's local variables by number (unset: not made yet)
pub type SlotsRef = Rc<RefCell<Vec<Option<Value>>>>;
pub type ListRef = Rc<RefCell<Vec<Value>>>;
pub type MapRef = Rc<RefCell<ScriptMap>>;
pub type ObjRef = Rc<Obj>;
pub type ExtRef = Rc<dyn ExtObj>;

/// A script's map (a TMap over Unreal's sparse array): the pairs in slot order. A removed pair leaves a hole and the
/// next new key goes into the hole made last, so it is walked where the removed one stood, not last; every walk and
/// index skips the holes. Reads go to the IndexMap.
#[derive(Clone, Default)]
pub struct ScriptMap {
    pairs: IndexMap<Key, Value>,
    /// each slot's key while there are holes (none: the pairs' own order is the slots')
    slots: Vec<Option<Key>>,
    /// the holes, the last made last
    free: Vec<usize>,
}

impl std::ops::Deref for ScriptMap {
    type Target = IndexMap<Key, Value>;
    fn deref(&self) -> &IndexMap<Key, Value> {
        &self.pairs
    }
}

impl From<IndexMap<Key, Value>> for ScriptMap {
    fn from(pairs: IndexMap<Key, Value>) -> ScriptMap {
        ScriptMap { pairs, slots: Vec::new(), free: Vec::new() }
    }
}

impl ScriptMap {
    pub fn insert(&mut self, k: Key, v: Value) -> Option<Value> {
        if let Some(x) = self.pairs.get_mut(&k) {
            return Some(std::mem::replace(x, v));
        }
        let Some(s) = self.free.pop() else {
            self.pairs.insert(k, v);
            return None;
        };
        let at = self.slots[..s].iter().filter(|x| x.is_some()).count();
        self.slots[s] = Some(k.clone());
        self.pairs.shift_insert(at, k, v);
        if self.free.is_empty() {
            self.slots.clear();
        }
        None
    }

    pub fn shift_remove(&mut self, k: &Key) -> Option<Value> {
        if self.free.is_empty() {
            self.slots = self.pairs.keys().cloned().map(Some).collect();
        }
        let s = self.slots.iter().position(|x| x.as_ref() == Some(k))?;
        self.slots[s] = None;
        self.free.push(s);
        self.pairs.shift_remove(k)
    }

    pub fn clear(&mut self) {
        *self = ScriptMap::default();
    }

    pub fn has_holes(&self) -> bool {
        !self.free.is_empty()
    }
}

/// An engine object carried in a script value or behind an object (compared by identity). The `as_*` methods give the
/// roles it can play (a task, a ticker ...).
pub trait ExtObj: Any {
    fn as_any(&self) -> &dyn Any;
    fn into_any(self: Rc<Self>) -> Rc<dyn Any>;
    fn type_name(&self) -> &'static str;
    /// the unit part of an actor kind (Actor, Item, Army, Projectile)
    fn actor(&self) -> Option<&crate::asc::ActorN> {
        None
    }
    fn as_task(self: Rc<Self>) -> Option<Rc<dyn crate::asc::Task>> {
        None
    }
    /// an item's holder
    fn holder(&self) -> Option<ObjRef> {
        None
    }
    /// Every strong reference it holds to an object, a value or an engine part, each named once (collect.rs); one left out
    /// keeps what it refers to in memory, one named twice would let go of something alive.
    fn trace(&self, _t: &mut crate::collect::Tracer) {}
    /// The game's collector has taken the object: what only a live one uses is let go (collect.rs).
    fn collected(&self) {}
}

/// ExtObj for a type: `ext_obj!(Type, "name");`
#[macro_export]
macro_rules! ext_obj {
    ($t:ty, $n:expr) => {
        impl $crate::value::ExtObj for $t {
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
            fn into_any(self: std::rc::Rc<Self>) -> std::rc::Rc<dyn std::any::Any> {
                self
            }
            fn type_name(&self) -> &'static str {
                $n
            }
        }
    };
}

/// The engine object of a value or an object's engine part, as its own type.
pub fn ext_as<T: 'static>(e: &ExtRef) -> Option<Rc<T>> {
    e.clone().into_any().downcast::<T>().ok()
}

#[derive(Clone, Default)]
pub enum Value {
    #[default]
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Name),
    Obj(ObjRef),
    Class(Name),
    Soft(Name),
    Field(Name, Name),
    Delegate(Option<ObjRef>, Name),
    Struct(StructRef),
    List(ListRef),
    Map(MapRef),
    /// ('function', class, name)
    Func(Name, Name),
    Ext(ExtRef),
    /// a place a value lives in: what a native gets for a pure output parameter
    Place(Rc<Place>),
}

/// A place a value lives in: container[key].
pub enum Place {
    /// a field of a struct or a local-variable table
    Field(StructRef, Name),
    /// a local variable of a function by its number
    Slot(SlotsRef, usize),
    /// an object's field (reading falls back to its defaults)
    ObjField(ObjRef, Name),
    List(ListRef, i64),
    Map(MapRef, Key),
    /// a value that has no place of its own
    Temp(RefCell<Value>),
}

impl Place {
    pub fn get(&self) -> Value {
        match self {
            Place::Field(s, k) => s.borrow().get(k).cloned().unwrap_or(Value::None),
            Place::Slot(s, i) => s.borrow()[*i].clone().unwrap_or(Value::None),
            Place::ObjField(o, k) => o.get(*k).unwrap_or(Value::None),
            Place::List(l, i) => {
                let l = l.borrow();
                if *i >= 0 && (*i as usize) < l.len() {
                    l[*i as usize].clone()
                } else {
                    Value::None
                }
            }
            Place::Map(m, k) => m.borrow().get(k).cloned().unwrap_or(Value::None),
            Place::Temp(v) => v.borrow().clone(),
        }
    }

    pub fn set(&self, v: Value) {
        match self {
            Place::Field(s, k) => {
                s.borrow_mut().insert(*k, v);
            }
            Place::Slot(s, i) => s.borrow_mut()[*i] = Some(v),
            Place::ObjField(o, k) => o.set(*k, v),
            Place::List(l, i) => {
                let mut l = l.borrow_mut();
                if *i >= 0 && (*i as usize) < l.len() {
                    l[*i as usize] = v;
                }
            }
            Place::Map(m, k) => {
                m.borrow_mut().insert(k.clone(), v);
            }
            Place::Temp(c) => *c.borrow_mut() = v,
        }
    }
}

pub fn name(s: &str) -> Name {
    Name::new(s)
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Str(Name::new(s))
    }
    pub fn new_struct(fields: Fields) -> Value {
        Value::Struct(Rc::new(RefCell::new(fields)))
    }
    pub fn new_list(items: Vec<Value>) -> Value {
        Value::List(Rc::new(RefCell::new(items)))
    }
    pub fn new_map(m: IndexMap<Key, Value>) -> Value {
        Value::Map(Rc::new(RefCell::new(m.into())))
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }

    /// The truth value: false for nothing, zero and what is empty.
    pub fn truthy(&self) -> bool {
        match self {
            Value::None => false,
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Float(f) => *f != 0.0,
            Value::Str(n) => !n.as_str().is_empty(),
            Value::Struct(s) => !s.borrow().is_empty(),
            Value::List(l) => !l.borrow().is_empty(),
            Value::Map(m) => !m.borrow().is_empty(),
            _ => true,
        }
    }

    pub fn as_obj(&self) -> Option<&ObjRef> {
        match self {
            Value::Obj(o) => Some(o),
            _ => None,
        }
    }

    /// A number as a float (int, float, bool); None for anything else.
    pub fn num(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            Value::Bool(b) => Some(*b as i64 as f64),
            _ => None,
        }
    }

    pub fn f(&self) -> f64 {
        self.num().unwrap_or(0.0)
    }

    /// The whole number of an int, bool or float (truncation).
    pub fn i(&self) -> i64 {
        match self {
            Value::Int(i) => *i,
            Value::Float(f) => *f as i64,
            Value::Bool(b) => *b as i64,
            _ => 0,
        }
    }

    pub fn name(&self) -> Option<Name> {
        match self {
            Value::Str(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&StructRef> {
        match self {
            Value::Struct(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&ListRef> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }

    /// A field of a struct, or of an object (its own value or its default); None for anything else or when it is not
    /// there.
    pub fn field(&self, key: &str) -> Value {
        self.get(Name::new(key))
    }

    pub fn get(&self, key: Name) -> Value {
        match self {
            Value::Struct(s) => s.borrow().get(&key).cloned().unwrap_or(Value::None),
            Value::Obj(o) => o.get(key).unwrap_or(Value::None),
            _ => Value::None,
        }
    }

    /// The class a value names (UClass), if it is one.
    pub fn class_name(&self) -> Option<Name> {
        match self {
            Value::Class(c) => Some(*c),
            _ => None,
        }
    }

    pub fn as_ext(&self) -> Option<&ExtRef> {
        match self {
            Value::Ext(e) => Some(e),
            _ => None,
        }
    }

    /// The items of a list value (a copy of the list of handles; empty for anything else).
    pub fn items(&self) -> Vec<Value> {
        match self {
            Value::List(l) => l.borrow().clone(),
            _ => Vec::new(),
        }
    }

    pub fn same(&self, other: &Value) -> bool {
        py_eq(self, other)
    }
}

/// Equality: objects and engine objects by identity, structs, lists and maps by their contents, numbers across
/// int/float/bool.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    use Value::*;
    match (a, b) {
        (None, None) => true,
        (Obj(x), Obj(y)) => Rc::ptr_eq(x, y),
        (Ext(x), Ext(y)) => Rc::ptr_eq(x, y),
        (Str(x), Str(y)) => x == y,
        (Class(x), Class(y)) => x == y,
        (Soft(x), Soft(y)) => x == y,
        (Field(a1, b1), Field(a2, b2)) => a1 == a2 && b1 == b2,
        (Func(a1, b1), Func(a2, b2)) => a1 == a2 && b1 == b2,
        (Delegate(o1, f1), Delegate(o2, f2)) => {
            f1 == f2
                && match (o1, o2) {
                    (Some(x), Some(y)) => Rc::ptr_eq(x, y),
                    (Option::None, Option::None) => true,
                    _ => false,
                }
        }
        (Struct(x), Struct(y)) => {
            if Rc::ptr_eq(x, y) {
                return true;
            }
            let (x, y) = (x.borrow(), y.borrow());
            // (the marker of a struct made field by field, image.rs struct_default, is no field of it)
            let mark = crate::n!("@s");
            let len = |m: &IndexMap<Name, Value>| m.len() - m.contains_key(&mark) as usize;
            len(&x) == len(&y) && x.iter().filter(|(k, _)| **k != mark).all(|(k, v)| y.get(k).map_or(false, |w| py_eq(v, w)))
        }
        (List(x), List(y)) => {
            if Rc::ptr_eq(x, y) {
                return true;
            }
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(v, w)| py_eq(v, w))
        }
        (Map(x), Map(y)) => {
            if Rc::ptr_eq(x, y) {
                return true;
            }
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).map_or(false, |w| py_eq(v, w)))
        }
        (Bool(_) | Int(_) | Float(_), Bool(_) | Int(_) | Float(_)) => a.num() == b.num(),
        _ => false,
    }
}

/// A struct or array copied as the game's scripts copy it: lists and structs anew all the way down, objects
/// shared.
pub fn copy_value(v: &Value) -> Value {
    match v {
        Value::Struct(s) => {
            // (the map copied whole, its fields' places with it, then what lies deeper: no field is hashed again)
            let mut s = s.borrow().clone();
            for x in s.values_mut() {
                if matches!(x, Value::Struct(_) | Value::List(_) | Value::Map(_)) {
                    *x = copy_value(x);
                }
            }
            Value::new_struct(s)
        }
        Value::List(l) => Value::new_list(l.borrow().iter().map(copy_value).collect()),
        Value::Map(m) => Value::new_map(m.borrow().iter().map(|(k, x)| (k.clone(), copy_value(x))).collect()),
        other => other.clone(),
    }
}

/// x as the game's 32-bit float holds it.
#[inline]
pub fn f32r(x: f64) -> f64 {
    x as f32 as f64
}

// ------------------------------------------------------------------------------------------------- map keys
/// A value frozen into a map key: a struct that is only a tag becomes the tag's name, any other struct its sorted
/// (field, value) pairs, a list a tuple.
#[derive(Clone)]
pub enum Key {
    None,
    Bool(bool),
    Int(i64),
    Float(u64),
    Str(Name),
    Obj(ObjRef),
    Class(Name),
    Soft(Name),
    Field(Name, Name),
    Frozen(Rc<Vec<(Name, Key)>>),
    Tuple(Rc<Vec<Key>>),
    Ext(ExtRef),
    Other(Rc<str>),
}

impl PartialEq for Key {
    fn eq(&self, other: &Key) -> bool {
        use Key::*;
        match (self, other) {
            (None, None) => true,
            (Bool(a), Bool(b)) => a == b,
            (Int(a), Int(b)) => a == b,
            (Float(a), Float(b)) => a == b,
            // 1, 1.0 and true are the same key
            (Int(a), Float(b)) | (Float(b), Int(a)) => (*a as f64).to_bits() == *b,
            (Bool(a), Int(b)) | (Int(b), Bool(a)) => (*a as i64) == *b,
            (Str(a), Str(b)) => a == b,
            (Obj(a), Obj(b)) => Rc::ptr_eq(a, b),
            (Ext(a), Ext(b)) => Rc::ptr_eq(a, b),
            (Class(a), Class(b)) => a == b,
            (Soft(a), Soft(b)) => a == b,
            (Field(a, b), Field(c, d)) => a == c && b == d,
            (Frozen(a), Frozen(b)) => a == b,
            (Tuple(a), Tuple(b)) => a == b,
            (Other(a), Other(b)) => a == b,
            _ => false,
        }
    }
}
impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, h: &mut H) {
        use Key::*;
        match self {
            None => 0u8.hash(h),
            // ints, whole floats and bools hash alike (they compare equal)
            Bool(b) => (*b as i64 as f64).to_bits().hash(h),
            Int(i) => (*i as f64).to_bits().hash(h),
            Float(f) => f.hash(h),
            Str(n) => (1u8, n).hash(h),
            Obj(o) => (2u8, Rc::as_ptr(o) as usize).hash(h),
            Ext(o) => (3u8, Rc::as_ptr(o) as *const () as usize).hash(h),
            Class(n) => (4u8, n).hash(h),
            Soft(n) => (5u8, n).hash(h),
            Field(a, b) => (6u8, a, b).hash(h),
            Frozen(v) => (7u8, v.as_ref()).hash(h),
            Tuple(v) => (8u8, v.as_ref()).hash(h),
            Other(s) => (9u8, s.as_ref()).hash(h),
        }
    }
}

pub fn freeze(v: &Value) -> Key {
    match v {
        Value::None => Key::None,
        Value::Bool(b) => Key::Bool(*b),
        Value::Int(i) => Key::Int(*i),
        Value::Float(f) => Key::Float(f.to_bits()),
        Value::Str(n) => Key::Str(*n),
        Value::Obj(o) => Key::Obj(o.clone()),
        Value::Ext(o) => Key::Ext(o.clone()),
        Value::Class(n) => Key::Class(*n),
        Value::Soft(n) => Key::Soft(*n),
        Value::Field(a, b) => Key::Field(*a, *b),
        Value::Struct(s) => {
            let s = s.borrow();
            let mark = crate::n!("@s"); // (no field: py_eq)
            if s.len() - s.contains_key(&mark) as usize == 1 {
                if let Some(Value::Str(t)) = s.get(&crate::n!("TagName")) {
                    return Key::Str(*t);
                }
            }
            let mut items: Vec<(Name, Key)> = s.iter().filter(|(k, _)| **k != mark).map(|(k, x)| (*k, freeze(x))).collect();
            items.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
            Key::Frozen(Rc::new(items))
        }
        Value::List(l) => Key::Tuple(Rc::new(l.borrow().iter().map(freeze).collect())),
        other => Key::Other(format!("{other:?}").into()),
    }
}

pub fn thaw(k: &Key) -> Value {
    match k {
        Key::None => Value::None,
        Key::Bool(b) => Value::Bool(*b),
        Key::Int(i) => Value::Int(*i),
        Key::Float(f) => Value::Float(f64::from_bits(*f)),
        Key::Str(n) => Value::Str(*n),
        Key::Obj(o) => Value::Obj(o.clone()),
        Key::Ext(o) => Value::Ext(o.clone()),
        Key::Class(n) => Value::Class(*n),
        Key::Soft(n) => Value::Soft(*n),
        Key::Field(a, b) => Value::Field(*a, *b),
        Key::Frozen(items) => Value::new_struct(items.iter().map(|(k, x)| (*k, thaw(x))).collect()),
        Key::Tuple(v) => Value::new_list(v.iter().map(thaw).collect()),
        Key::Other(_) => Value::None,
    }
}

// ---------------------------------------------------------------------------------------------------- objects
/// An object of the game: its class, its fields over the shared defaults of its class or data asset.
pub struct Obj {
    pub cls: Name,
    pub name: Name,
    pub path: Option<Name>,
    props: RefCell<Fields>,
    defaults: RefCell<Rc<Fields>>,
    pub outer: RefCell<Option<ObjRef>>,
    /// the event graph's own variables, kept between its runs
    pub uber: RefCell<Option<StructRef>>,
    /// the engine's own state for this object (not visible to scripts)
    pub n: RefCell<Value>,
    /// what the object is to the engine beyond a plain object (an actor, an ability system, an ability, a task ...)
    pub ext: RefCell<Option<ExtRef>>,
    /// marked as garbage (Unreal's MarkAsGarbage: an ended task, an ability made for one run, an evaluated rule; not a
    /// pooled actor): the number of the collector's run that takes it (World::collections), 0 while it lives
    garbage: Cell<u32>,
    /// the world it was made for (World::track), 0 none
    pub world: Cell<u32>,
}

impl Obj {
    pub fn new(cls: Name, name: Name, defaults: Rc<Fields>, outer: Option<ObjRef>, path: Option<Name>) -> ObjRef {
        Rc::new(Obj {
            cls,
            name,
            path,
            props: RefCell::new(IndexMap::default()),
            defaults: RefCell::new(defaults),
            outer: RefCell::new(outer),
            uber: RefCell::new(None),
            n: RefCell::new(Value::None),
            ext: RefCell::new(None),
            garbage: Cell::new(0),
            world: Cell::new(0),
        })
    }

    /// The object becomes garbage; `runs`: the collector's runs so far (World::collections).
    pub fn mark_garbage(&self, runs: u32) {
        if self.garbage.get() == 0 {
            self.garbage.set(runs + 1);
        }
    }

    pub fn is_garbage(&self) -> bool {
        self.garbage.get() != 0
    }

    /// The collector has run since the object became garbage: weak pointers to it are gone.
    pub fn is_collected(&self, runs: u32) -> bool {
        self.is_garbage() && self.garbage.get() <= runs
    }

    /// Its own value; else the default (a list or struct default copied into the object first).
    pub fn get(&self, key: Name) -> Option<Value> {
        if let Some(v) = self.props.borrow().get(&key) {
            return Some(v.clone());
        }
        let d = self.defaults.borrow().get(&key).cloned();
        match d {
            Some(v @ (Value::List(_) | Value::Struct(_) | Value::Map(_))) => {
                let c = copy_value(&v);
                self.props.borrow_mut().insert(key, c.clone());
                Some(c)
            }
            other => other,
        }
    }

    pub fn get_or(&self, key: &str) -> Value {
        self.get(Name::new(key)).unwrap_or(Value::None)
    }

    /// get_or by a name already interned (n!("...")).
    pub fn get_n(&self, key: Name) -> Value {
        self.get(key).unwrap_or(Value::None)
    }

    pub fn has(&self, key: Name) -> bool {
        self.props.borrow().contains_key(&key) || self.defaults.borrow().contains_key(&key)
    }

    pub fn has_own(&self, key: Name) -> bool {
        self.props.borrow().contains_key(&key)
    }

    pub fn has_default(&self, key: Name) -> bool {
        self.defaults.borrow().contains_key(&key)
    }

    #[track_caller]
    pub fn set(&self, key: Name, v: Value) {
        self.props.borrow_mut().insert(key, v);
    }

    pub fn set_str(&self, key: &str, v: Value) {
        self.set(Name::new(key), v);
    }

    pub fn props(&self) -> Ref<'_, Fields> {
        self.props.borrow()
    }

    pub fn props_mut(&self) -> RefMut<'_, Fields> {
        self.props.borrow_mut()
    }

    pub fn defaults(&self) -> Rc<Fields> {
        self.defaults.borrow().clone()
    }

    pub fn set_defaults(&self, d: Rc<Fields>) {
        *self.defaults.borrow_mut() = d;
    }

    pub fn outer(&self) -> Option<ObjRef> {
        self.outer.borrow().clone()
    }

    /// The engine part of the object as its own type, if it is one.
    pub fn ext<T: 'static>(&self) -> Option<Rc<T>> {
        let e = self.ext.borrow().clone()?;
        ext_as::<T>(&e)
    }

    pub fn ext_ref(&self) -> Option<ExtRef> {
        self.ext.borrow().clone()
    }

    pub fn set_ext(&self, e: ExtRef) {
        *self.ext.borrow_mut() = Some(e);
    }

    /// The references the object holds (collect.rs).
    pub fn trace(&self, t: &mut crate::collect::Tracer) {
        self.props.borrow().values().for_each(|v| t.value(v));
        if let Some(u) = self.uber.borrow().as_ref() {
            t.value(&Value::Struct(u.clone()));
        }
        t.value(&self.n.borrow());
        if let Some(e) = self.ext.borrow().as_ref() {
            t.ext(e);
        }
        t.held(&self.outer);
    }

    /// Everything the object holds let go (a world's end: what referred to what in circles is freed).
    pub fn clear(&self) {
        let _p = std::mem::take(&mut *self.props.borrow_mut());
        let _u = self.uber.borrow_mut().take();
        let _n = std::mem::take(&mut *self.n.borrow_mut());
        let _e = self.ext.borrow_mut().take();
        let _o = self.outer.borrow_mut().take();
    }
}

impl fmt::Debug for Obj {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = if !self.name.as_str().is_empty() {
            self.name.as_str()
        } else {
            self.path.map(|p| p.as_str()).unwrap_or("")
        };
        write!(f, "<{} {}>", self.cls, label)
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::None => write!(f, "None"),
            Value::Bool(b) => write!(f, "{}", if *b { "True" } else { "False" }),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x:?}"),
            Value::Str(n) => write!(f, "{:?}", n.as_str()),
            Value::Obj(o) => write!(f, "{:?}", o),
            Value::Class(n) => write!(f, "<class {n}>"),
            Value::Soft(n) => write!(f, "<soft {n}>"),
            Value::Field(a, b) => write!(f, "<field {a}.{b}>"),
            Value::Delegate(o, n) => write!(f, "<delegate {:?}.{n}>", o),
            Value::Struct(s) => {
                write!(f, "{{")?;
                for (i, (k, v)) in s.borrow().iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{:?}: {:?}", k.as_str(), v)?;
                }
                write!(f, "}}")
            }
            Value::List(l) => write!(f, "{:?}", l.borrow()),
            Value::Map(m) => write!(f, "<map of {}>", m.borrow().len()),
            Value::Func(c, n) => write!(f, "('function', {c}, {n})"),
            Value::Ext(e) => write!(f, "<{}>", e.type_name()),
            Value::Place(_) => write!(f, "<place>"),
        }
    }
}
