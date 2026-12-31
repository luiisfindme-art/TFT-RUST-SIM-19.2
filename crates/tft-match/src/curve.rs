//! A row of an Unreal curve table, evaluated as FSimpleCurve::Eval does.

use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Curve {
    pub keys: Vec<(f64, f64)>,
    pub linear: bool,
}

impl Curve {
    pub fn new(keys: Vec<(f64, f64)>, linear: bool) -> Curve {
        Curve { keys, linear }
    }

    /// `{"keys": [[x, y], ...], "interp": "constant" | "linear"}`
    pub fn from_json(v: &Value) -> Curve {
        let keys = v["keys"]
            .as_array()
            .expect("curve keys")
            .iter()
            .map(|k| (k[0].as_f64().unwrap(), k[1].as_f64().unwrap()))
            .collect();
        Curve { keys, linear: v.get("interp").and_then(Value::as_str) == Some("linear") }
    }

    /// Between keys the left key's value (constant) or a straight line (linear); before the first key its value,
    /// after the last key its value. The arithmetic is done in doubles and the answer is an f32.
    /// No keys: 0 (FSimpleCurve's default value unset). A NaN x falls past both range tests to the last key.
    pub fn eval(&self, x: f64) -> f32 {
        let k = &self.keys;
        if k.is_empty() {
            return 0.0;
        }
        if k.len() < 2 || x <= k[0].0 {
            return k[0].1 as f32;
        }
        let last = k[k.len() - 1];
        if !(x < last.0) {
            return last.1 as f32;
        }
        let first = k.iter().position(|&(t, _)| t > x).unwrap();
        let (t0, v0) = k[first - 1];
        let (t1, v1) = k[first];
        if self.linear && t1 > t0 {
            return (v0 + (v1 - v0) * ((x - t0) / (t1 - t0))) as f32;
        }
        v0 as f32
    }
}
