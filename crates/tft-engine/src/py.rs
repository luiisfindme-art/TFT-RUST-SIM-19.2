//! Rules for the values scripts work with: numbers that stay whole until a float joins in, min and max that keep the
//! first of equals, values as text, and the helpers natives use for arguments.

use std::rc::Rc;

use crate::fx::IndexMap;

use crate::value::*;
use crate::vm::NativeFn;
use crate::world::World;

pub fn reg(w: &mut World, names: &[&str], f: NativeFn) {
    w.register_native(names, f);
}

/// The i-th argument (None when the call gave fewer).
pub fn arg(a: &[Value], i: usize) -> Value {
    a.get(i).cloned().unwrap_or(Value::None)
}

/// An optional argument: its default when the call gave fewer.
pub fn opt(a: &[Value], i: usize, default: Value) -> Value {
    a.get(i).cloned().unwrap_or(default)
}

/// Write a native's output parameter (a place the caller gave).
pub fn out(a: &[Value], i: usize, v: Value) {
    if let Some(Value::Place(p)) = a.get(i) {
        p.set(v);
    }
}

pub fn b(x: bool) -> Value {
    Value::Bool(x)
}

pub fn fl(x: f64) -> Value {
    Value::Float(x)
}

pub fn int(x: i64) -> Value {
    Value::Int(x)
}

pub fn s(x: &str) -> Value {
    Value::str(x)
}

pub fn is_int(v: &Value) -> bool {
    matches!(v, Value::Int(_) | Value::Bool(_))
}

fn ival(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        Value::Bool(b) => *b as i64,
        _ => 0,
    }
}

/// a + b
pub fn add(a: &Value, c: &Value) -> Value {
    if is_int(a) && is_int(c) {
        Value::Int(ival(a).wrapping_add(ival(c)))
    } else {
        Value::Float(a.f() + c.f())
    }
}

pub fn sub(a: &Value, c: &Value) -> Value {
    if is_int(a) && is_int(c) {
        Value::Int(ival(a).wrapping_sub(ival(c)))
    } else {
        Value::Float(a.f() - c.f())
    }
}

pub fn mul(a: &Value, c: &Value) -> Value {
    if is_int(a) && is_int(c) {
        Value::Int(ival(a).wrapping_mul(ival(c)))
    } else {
        Value::Float(a.f() * c.f())
    }
}

/// a < b for numbers (and texts)
pub fn lt(a: &Value, c: &Value) -> bool {
    match (a, c) {
        (Value::Str(x), Value::Str(y)) => x.as_str() < y.as_str(),
        _ if is_int(a) && is_int(c) => ival(a) < ival(c),
        _ => a.f() < c.f(),
    }
}

pub fn le(a: &Value, c: &Value) -> bool {
    match (a, c) {
        (Value::Str(x), Value::Str(y)) => x.as_str() <= y.as_str(),
        _ if is_int(a) && is_int(c) => ival(a) <= ival(c),
        _ => a.f() <= c.f(),
    }
}

/// The smaller of two: a unless c is smaller.
pub fn vmin(a: &Value, c: &Value) -> Value {
    if lt(c, a) {
        c.clone()
    } else {
        a.clone()
    }
}

pub fn vmax(a: &Value, c: &Value) -> Value {
    if lt(a, c) {
        c.clone()
    } else {
        a.clone()
    }
}

pub fn vabs(a: &Value) -> Value {
    match a {
        Value::Int(i) => Value::Int(i.abs()),
        Value::Bool(b) => Value::Int(*b as i64),
        _ => Value::Float(a.f().abs()),
    }
}

/// Whether both are one and the same: objects, structs, lists and maps by identity, the rest by their value.
pub fn is(a: &Value, c: &Value) -> bool {
    match (a, c) {
        (Value::None, Value::None) => true,
        (Value::Obj(x), Value::Obj(y)) => Rc::ptr_eq(x, y),
        (Value::Ext(x), Value::Ext(y)) => Rc::ptr_eq(x, y),
        (Value::Obj(_), _) | (_, Value::Obj(_)) | (Value::Ext(_), _) | (_, Value::Ext(_)) => false,
        (Value::Struct(x), Value::Struct(y)) => Rc::ptr_eq(x, y),
        (Value::List(x), Value::List(y)) => Rc::ptr_eq(x, y),
        (Value::Map(x), Value::Map(y)) => Rc::ptr_eq(x, y),
        _ => py_eq(a, c),
    }
}

/// Objects by identity, the rest by their value.
pub fn same(a: &Value, c: &Value) -> bool {
    if matches!(a, Value::Obj(_)) || matches!(c, Value::Obj(_)) {
        return matches!((a, c), (Value::Obj(x), Value::Obj(y)) if Rc::ptr_eq(x, y));
    }
    py_eq(a, c)
}

pub fn index_of(arr: &[Value], item: &Value) -> i64 {
    arr.iter().position(|x| same(x, item)).map(|i| i as i64).unwrap_or(-1)
}

/// The shortest digits that read back as x, halves rounded to the even neighbour: Rust's {:e} gives the shortest digit
/// count, and its exact mode ({:.Ne}, half to even) the digits nearest to x at that count (where {:e} alone can end a tie
/// the other way: 110.002593994140625 is 110.00259399414062 here, ...063 in {:e}).
pub fn sci(x: f64) -> String {
    let short = format!("{:e}", x);
    let n = short.split_once('e').map_or(0, |(m, _)| m.chars().filter(|c| c.is_ascii_digit()).count());
    if n == 0 {
        return short;
    }
    let exact = format!("{:.*e}", n - 1, x);
    if exact.parse::<f64>().ok() == Some(x) {
        exact
    } else {
        short
    }
}

/// A float as text: the shortest that reads back, with an exponent outside 1e-4 .. 1e16.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    // the sign, the digits and the exponent apart
    let e = sci(x); // the shortest round-trip digits
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let n = digits.len() as i32;
        if exp >= 0 {
            if n <= exp + 1 {
                format!("{sign}{}{}.0", digits, "0".repeat((exp + 1 - n) as usize))
            } else {
                format!("{sign}{}.{}", &digits[..(exp + 1) as usize], &digits[(exp + 1) as usize..])
            }
        } else {
            format!("{sign}0.{}{}", "0".repeat((-exp - 1) as usize), digits)
        }
    } else {
        let m = if digits.len() > 1 { format!("{}.{}", &digits[..1], &digits[1..]) } else { digits.clone() };
        format!("{sign}{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

/// A value as text.
pub fn pstr(v: &Value) -> String {
    match v {
        Value::None => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => float_repr(*f),
        Value::Str(n) => n.as_str().to_owned(),
        Value::Obj(o) => format!("{:?}", o),
        Value::Class(c) => format!("<class {c}>"),
        Value::Soft(p) => format!("<soft {p}>"),
        Value::Field(o, n) => format!("<field {o}.{n}>"),
        Value::Struct(st) => {
            let st = st.borrow();
            let parts: Vec<String> = st.iter().map(|(k, x)| format!("'{}': {}", k, prepr(x))).collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::List(l) => {
            let parts: Vec<String> = l.borrow().iter().map(prepr).collect();
            format!("[{}]", parts.join(", "))
        }
        other => format!("{:?}", other),
    }
}

/// A value as text, texts quoted.
pub fn prepr(v: &Value) -> String {
    match v {
        Value::Str(n) => format!("'{}'", n.as_str()),
        other => pstr(other),
    }
}

pub fn vec3(x: f64, y: f64, z: f64) -> Value {
    crate::vm::xyz(x, y, z)
}

/// A vector's three numbers (0 for what is missing).
pub fn v3(v: &Value) -> [f64; 3] {
    match v {
        Value::Struct(st) => {
            let st = st.borrow();
            let g = |k: &str| st.get(&Name::new(k)).map(|x| x.f()).unwrap_or(0.0);
            [g("X"), g("Y"), g("Z")]
        }
        Value::List(l) => {
            let l = l.borrow();
            [l.first().map_or(0.0, |x| x.f()), l.get(1).map_or(0.0, |x| x.f()), l.get(2).map_or(0.0, |x| x.f())]
        }
        _ => [0.0, 0.0, 0.0],
    }
}

/// A struct value from field names and values.
pub fn st(fields: &[(&str, Value)]) -> Value {
    let mut m = IndexMap::default();
    for (k, v) in fields {
        m.insert(Name::new(k), v.clone());
    }
    Value::new_struct(m)
}

/// A field of a struct or an object as a float, or the default.
pub fn getf(v: &Value, key: &str, default: f64) -> f64 {
    match v {
        Value::Struct(s) => s.borrow().get(&Name::new(key)).map(|x| x.f()).unwrap_or(default),
        Value::Obj(o) => o.get(Name::new(key)).map(|x| x.f()).unwrap_or(default),
        _ => default,
    }
}

/// Set a field of a struct value in place (a struct the caller holds by reference).
pub fn set_field(v: &Value, key: &str, x: Value) {
    if let Value::Struct(s) = v {
        s.borrow_mut().insert(Name::new(key), x);
    }
}

/// The text a name or string value holds ('None' for nothing).
pub fn text(v: &Value) -> String {
    match v {
        Value::Str(n) => n.as_str().to_owned(),
        Value::None => "None".into(),
        other => pstr(other),
    }
}
