//! sin, cos, sincos, atan2, acos and asin by the x86-64 routines of bionic's libm (Android's open C library). Rotations
//! go through them, and a unit exactly a quarter turn off is in front or behind by the last bit (rotation.rs).
//!
//! - sincos, atan2, acos and asin follow the Intel routines of that library.
//! - sin up to 3.14155 and cos up to 1.57078 are worked out as the processor's FSIN and FCOS give them; greater angles
//! go through sincos.
//!
//! They are right to the last bit but for one result in a thousand, and those are not the same ones: sin(x) and
//! sincos(x).0 can differ.

use crate::bionic_tables as t;
use std::f64::consts::{FRAC_PI_2, PI};

/// A number as a sum of two doubles, the second below the first's last bit
#[derive(Clone, Copy)]
struct Two(f64, f64);

/// a + b and what the sum lost
fn sum(a: f64, b: f64) -> Two {
    let s = a + b;
    let t = s - a;
    Two(s, (a - (s - t)) + (b - t))
}

/// a x b and what the product lost (each number cut in halves of 26 bits)
fn product(a: f64, b: f64) -> Two {
    let halves = |x: f64| {
        let c = 134217729.0 * x;
        let h = c - (c - x);
        (h, x - h)
    };
    let (p, (ah, al), (bh, bl)) = (a * b, halves(a), halves(b));
    Two(p, ((ah * bh - p) + ah * bl + al * bh) + al * bl)
}

impl Two {
    fn add(self, o: Two) -> Two {
        let (s, t) = (sum(self.0, o.0), sum(self.1, o.1));
        let s = sum(s.0, s.1 + t.0);
        sum(s.0, s.1 + t.1)
    }
    fn mul(self, o: Two) -> Two {
        let p = product(self.0, o.0);
        sum(p.0, p.1 + (self.0 * o.1 + self.1 * o.0))
    }
    /// ... divided by a whole number
    fn over(self, n: f64) -> Two {
        let q = self.0 / n;
        let p = product(q, n);
        sum(q, ((self.0 - p.0) - p.1 + self.1) / n)
    }
    fn minus(self) -> Two {
        Two(-self.0, -self.1)
    }
}

/// The processor's quarter turn: pi / 2 cut to 66 bits (2.0222e-21 short)
const QUARTER: [f64; 2] = [FRAC_PI_2, 2259.0 / (1u128 << 65) as f64];

/// The sine and the cosine of an angle of a few turns at most: whole quarter turns taken off, then their series
fn sine_cosine(x: f64) -> (Two, Two) {
    let k = (x / QUARTER[0]).round();
    let off = product(k, QUARTER[0]);
    let r = sum(x, -off.0).add(Two(-off.1, 0.0)).add(product(-k, QUARTER[1]));
    let square = r.mul(r).minus();
    let (mut s, mut c) = (r, Two(1.0, 0.0));
    let (mut of_s, mut of_c) = (r, Two(1.0, 0.0));
    let mut n = 2.0;
    // (down to a ten-millionth of the last bit)
    while of_c.0.abs() > 1e-24 {
        of_c = of_c.mul(square).over((n - 1.0) * n);
        of_s = of_s.mul(square).over(n * (n + 1.0));
        c = c.add(of_c);
        s = s.add(of_s);
        n += 2.0;
    }
    match (k as i64).rem_euclid(4) {
        0 => (s, c),
        1 => (c, s.minus()),
        2 => (s.minus(), c.minus()),
        _ => (c.minus(), s),
    }
}

/// As the processor rounds: to its register's 64 bits, then to a double's 53. That differs from rounding once where the 64
/// bits end in a tie: it goes to the even double.
fn twice_rounded(v: Two) -> f64 {
    let (a, rest) = (v.0.abs(), if v.0 < 0.0 { -v.1 } else { v.1 });
    if !a.is_normal() {
        return v.0;
    }
    let bits = a.to_bits();
    // (below a power of two the numbers lie twice as dense)
    let next = f64::from_bits(if rest < 0.0 { bits - 1 } else { bits + 1 });
    let step = (next - a).abs();
    if (rest.abs() / step * 2048.0).round_ties_even() == 1024.0 && bits & 1 == 1 {
        return next.copysign(v.0);
    }
    v.0
}

/// The last results, by their argument's bits: a unit that holds its way asks for the same ones every frame.
struct Known([std::cell::Cell<(u64, f64)>; 256]);

impl Known {
    /// (what an unused place holds stands under an argument that is no number)
    fn new() -> Self {
        Known([const { u64::MAX }; 256].map(|k| std::cell::Cell::new((k, 0.0))))
    }
    fn get(&self, a: f64, work: impl FnOnce() -> f64) -> f64 {
        let a = a.to_bits();
        let at = &self.0[(a.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize];
        let (k, v) = at.get();
        if k == a {
            return v;
        }
        let v = work();
        at.set((a, v));
        v
    }
}

thread_local! {
    static OF_SIN: Known = Known::new();
    static OF_COS: Known = Known::new();
}

/// The bounds for FSIN and FCOS, a hair below a half and a quarter turn
const HALF: u64 = 0x4009_21eb_5444_5606;
const RIGHT: u64 = 0x3ff9_21eb_5444_d0d4;

pub fn sin(x: f64) -> f64 {
    if x == 0.0 || x.abs().to_bits() > HALF {
        return sincos(x).0;
    }
    OF_SIN.with(|k| k.get(x, || twice_rounded(sine_cosine(x).0)))
}

pub fn cos(x: f64) -> f64 {
    if x == 0.0 || x.abs().to_bits() > RIGHT {
        return sincos(x).1;
    }
    OF_COS.with(|k| k.get(x, || twice_rounded(sine_cosine(x).1)))
}

const fn f(bits: u64) -> f64 {
    f64::from_bits(bits)
}

/// s_sin.S and s_cos.S: the angle to the nearest 1/64 turn from a table, the rest by a polynomial
pub fn sincos(x: f64) -> (f64, f64) {
    let size = x.to_bits() >> 48 & 0x7fff;
    if size < 0x3030 {
        return (x, 1.0);
    }
    if size >= 0x40f5 {
        // (beyond 86,016, which no rotation asks for, more digits of pi would be needed: the standard library's answer)
        return x.sin_cos();
    }
    let steps = (x * f(0x4024_5f30_6dc9_c883) + 0.5f64.copysign(x)).trunc();
    const P1: f64 = f(0x3fb9_21fb_5440_0000);
    const P2: f64 = f(0x3d90_b461_1a60_0000);
    const P3: f64 = f(0x3b63_198a_2e03_7073);
    let (a, p) = (x - P1 * steps, P2 * steps);
    let r = a - p;
    let tail = steps * P3 - ((a - r) - p);
    let (r2, r4) = (r * r, (r * r) * (r * r));
    let odd = (f(0x3ec7_1de3_a556_c734) * a * r + f(0xbf2a_01a0_1a01_a01a)) * r4 + (f(0x3f81_1111_1111_1111) * r2 + f(0xbfc5_5555_5555_5555));
    let even = (f(0x3efa_01a0_1a01_a01a) * a * r + f(0xbf56_c16c_16c1_6c17)) * r4 + (f(0x3fa5_5555_5555_5555) * r2 - 0.5);
    let of = |at: i64| {
        let [c, s, s_tail, whole] = t::TURNS[(at & 63) as usize].map(f64::from_bits);
        let slope = c + whole;
        let (big, small) = (whole * r, r * c);
        let one = big + s;
        let two = small + one;
        let low = (tail * (s * r - slope) + s_tail) + ((s - one) + big);
        two + (((low + ((one - two) + small)) + odd * (slope * r * r2)) + even * (s * r2))
    };
    (of(steps as i64), of(steps as i64 + 16))
}

/// RCPSS, the processor's estimate of 1 / x, for a positive x
fn reciprocal(x: f64) -> f64 {
    let bits = x.to_bits();
    let m = (bits >> 40 & 0xfff) as usize;
    let near = (8192.0 / (1.0 + (m as f64 + 0.5) / 4096.0)).round() + t::RECIPROCAL[m] as f64 - b'b' as f64;
    near * f((1023 - 13 + 1023 - (bits >> 52)) << 52)
}

/// The polynomial of e_atan2.S
fn atan_rest(z: f64, cube: f64) -> f64 {
    let a = cube * (f(0x3fbc_638f_7795_24c9) * z + f(0xbfc4_beb3_8c93_153f));
    let b = (f(0x3fc6_2d29_e534_fa10) + z) * z + f(0x4000_742d_a8a9_7a2d);
    a * b
}

/// e_atan2.S: the ratio to four bits, that step's angle from a table, the rest by a polynomial
pub fn atan2(y: f64, x: f64) -> f64 {
    let size = |v: f64| (v.to_bits() >> 48 & 0x7ff0) as i64;
    let usual = |v: f64| (0x3870..=0x4770).contains(&size(v));
    if !usual(y) || !usual(x) {
        return y.atan2(x);
    }
    let (a, b, left) = (y.abs(), x.abs(), x < 0.0);
    // (the way round: against the clock for y above 0 and x above 0, or both below)
    let turn = if (y < 0.0) != left { -1.0 } else { 1.0 };
    let half = |v: f64| if left { v.copysign(y) } else { 0.0 };
    const PI_TAIL: f64 = f(0x3ca1_a626_3314_5c07);
    let ratio = f(((reciprocal(b) * a).to_bits() + 0x8000_0000_0000) & 0x7fff_0000_0000_0000);
    let (step, flat) = (ratio.min(32.0), ratio <= 32.0);
    let high = f(b.to_bits() & !0xffff);
    let rest = ((if flat { a } else { 0.0 }) - high * step) - (b - high) * step;
    // (the table begins at a ratio of 0x3f9e, in its first 16 bits)
    let exponent = (size_16(ratio) & 0x7ff0) - 0x3f9e;
    if (0..=0x461).contains(&exponent) {
        let over = rest / (a * step + if flat { b } else { 0.0 });
        let [angle, tail] = t::TANGENTS[(size_16(step) - 0x3f9e + !flat as i64) as usize].map(f64::from_bits);
        let (angle, tail) = (angle * turn + half(PI), tail * turn + half(PI_TAIL));
        let v = over * turn;
        let z = over * over;
        let near = v + angle;
        return (atan_rest(z, z * v) + (((angle - near) + v) + tail)) + near;
    }
    if (-0x3ae..0).contains(&exponent) {
        let per = 1.0 / b;
        let (rest, whole, step) = (rest * turn * per, a * turn * per, step * turn);
        let z = whole * whole;
        let (low, high) = if left { ((half(PI_TAIL) + rest) + step, half(PI)) } else { (rest, step) };
        return high + (atan_rest(z, whole * z) + low);
    }
    y.atan2(x)
}

/// A double's first 16 bits
fn size_16(v: f64) -> i64 {
    (v.to_bits() >> 48) as i64
}

const PI_2_TAIL: f64 = f(0x3c91_a626_3314_5c07);
/// The arc sine's series: 1/6, 3/40, 15/336 and on, as e_asin.S has them
const ARC: [f64; 8] = [
    f(0x3fc5_5555_5555_5555),
    f(0x3fb3_3333_3333_3333),
    f(0x3fa6_db6d_b6db_6db7),
    f(0x3f9f_1c71_c71c_71c7),
    f(0x3f96_e8ba_2e8b_a2e9),
    f(0x3f91_c4ec_4ec4_ec4f),
    f(0x3f8c_9999_9999_999a),
    f(0x3f87_a878_7878_7224),
];

/// v^9 x its polynomial and v^3 x its own, of a v with the square z
fn arc_series(z: f64) -> (f64, f64) {
    (ARC[4] * z + ARC[3] + ARC[5] * (z * z), ARC[1] * z + ARC[0] + ARC[2] * (z * z))
}

/// Which part of e_acos.S and e_asin.S a number belongs to: its first 20 bits without the sign, from 0x3fb00 on (0.0625)
fn arc_part(x: f64) -> i64 {
    (x.to_bits() >> 44 & 0x7ffff) as i64 - 0x3fb00
}

/// The step of the table for a sine (or for a cosine, twice as fine a place): 5 bits kept, the middle of the rest
fn arc_step(v: f64) -> f64 {
    f(v.to_bits() & 0xffff_c000_0000_0000 | 0x2000_0000_0000)
}

/// The middle part of both: the table's angle at `x`'s step (tail, itself), what is left (p), and its correction
fn arc_middle(x: f64) -> ([f64; 2], f64, f64) {
    let root = (1.0 - x * x).sqrt();
    let i = ((x.to_bits() >> 44 & 0xfffc) as usize - 0xfb00) / 4;
    let c = arc_step(x);
    let (one, two) = (x * f(t::COSINES[i][0]), root * c);
    (t::SINES[i].map(|b| f(b) * x.signum()), one - two, (x + c) * (x - c) / (one + two))
}

/// The upper part of both, by the angle's other side: the table's angle there, p and its correction. `root`: that side;
/// `h`: x cut short; `u`: x^2 - h^2; `c`: the step.
fn arc_upper(root: f64, h: f64, x: f64, u: f64, c: f64) -> ([f64; 2], f64, f64) {
    let i = (root.to_bits() << 2 >> 48) as usize - 0xfec0;
    let one = root * f(t::COSINES[i][0]);
    let p = (h * c - one) + (x - h) * c;
    (t::SINES[i].map(f64::from_bits), p, (((1.0 - h * h) - c * c) - u) / ((one + one) + p))
}

/// e_acos.S
pub fn acos(x: f64) -> f64 {
    let part = arc_part(x);
    match part {
        0..=0x3ba => {
            let (at, p, over) = arc_middle(x);
            let (p2, p3) = (p * p, p * (p * p));
            let (tail, angle) = (at[0] - PI_2_TAIL, at[1] - FRAC_PI_2);
            (((-ARC[2] * p2 - ARC[1]) * (p3 * p2) + (-ARC[0] * p3 - tail)) - over) - angle
        }
        0x3bb..=0x3fb => {
            let h = f(x.to_bits() >> 38 << 38);
            let u = (x + h) * (x - h);
            let root = ((1.0 - h * h) - u).sqrt();
            let (at, p, over) = arc_upper(root, h, x, u, arc_step(root).copysign(x));
            let (p2, p3) = (p * p, p * (p * p));
            let back = if x < 0.0 { [-PI_2_TAIL * 2.0, -PI] } else { [0.0, 0.0] };
            let (tail, angle) = (back[0] + at[0], back[1] + at[1]);
            let near = over + angle;
            let v = (((-ARC[2] * p2 - ARC[1]) * (p3 * p2) + (-ARC[0] * p3 + tail)) + (over + (angle - near))) + near;
            if x < 0.0 { -v } else { v }
        }
        -0x3800..=-1 => {
            let z = x * x;
            let (cube, far) = (x * z, arc_series(z));
            let near = FRAC_PI_2 - x;
            let ninth = cube * cube * cube * far.0;
            near + (((PI_2_TAIL - ninth) - cube * far.1) - (x - (FRAC_PI_2 - near)))
        }
        0x3fc..=0x3ff => {
            let w = 0.5 - x.abs() * 0.5;
            let s = w.sqrt();
            let far = arc_series(w);
            let (w2, twice) = (w * w, s + s);
            let (low, high) = (far.0 * (w2 * w) * w * twice, far.1 * w * twice);
            let sh = f(s.to_bits() & 0xffff_ffff_f800_0000);
            let sl = s - sh;
            let over = ((w - sh * sh) - sl * (twice - sl)) / s;
            let back = if x < 0.0 { [-PI_2_TAIL * 2.0, -PI] } else { [0.0, 0.0] };
            let v = back[1] + ((((low + back[0]) + high) + over) + twice);
            if x < 0.0 { -v } else { v }
        }
        i64::MIN..=-0x3801 => FRAC_PI_2,
        _ => x.acos(),
    }
}

/// e_asin.S
pub fn asin(x: f64) -> f64 {
    let a = x.abs();
    match arc_part(x) {
        0..=0x3ba => {
            let (at, p, over) = arc_middle(x);
            let (p2, p3) = (p * p, p * (p * p));
            (over + ((ARC[1] + ARC[2] * p2) * (p3 * p2) + (ARC[0] * p3 + at[0]))) + at[1]
        }
        0x3bb..=0x3fd => {
            let root = (1.0 - x * x).sqrt();
            let h = f(a.to_bits() & 0x7fff_ffc0_0000_0000);
            let (at, p, over) = arc_upper(root, h, a, (a + h) * (a - h), arc_step(root));
            let (p2, p3) = (p * p, p * (p * p));
            let (tail, angle) = (PI_2_TAIL - at[0], FRAC_PI_2 - at[1]);
            let near = over - angle;
            let v = (((ARC[2] * p2 + ARC[1]) * (p3 * p2) + (ARC[0] * p3 + tail)) - (over - (angle + near))) - near;
            if x < 0.0 { -v } else { v }
        }
        -0x3800..=-1 => {
            let z = x * x;
            let (cube, far) = (x * z, arc_series(z));
            x + (cube * cube * cube * far.0 + cube * far.1)
        }
        0x3fe..=0x3ff => {
            let s = (1.0 - x * x).sqrt();
            let cut = |v: f64| f(v.to_bits() & 0xffff_ffff_f800_0000);
            let (xh, sh) = (cut(x), cut(s));
            let xl = x - xh;
            let short = sh - s;
            let off = (((1.0 - xh * xh) - (xh + xh) * xl) - sh * sh) - xl * xl;
            let twice = s + s;
            let over = (off + (twice + short) * short) / twice;
            let z = s * s;
            let (cube, far) = (s * z, arc_series(z));
            let (sixth, ninth) = (cube * cube, cube * (cube * cube));
            let last = (ARC[7] * z + ARC[6]) * (sixth * ninth);
            let near = s - FRAC_PI_2;
            let low = (far.0 * ninth + far.1 * cube) + over;
            let v = (((PI_2_TAIL + last) - low) - (s - (FRAC_PI_2 + near))) - near;
            if x < 0.0 { -v } else { v }
        }
        i64::MIN..=-0x3801 => x,
        _ => x.asin(),
    }
}
