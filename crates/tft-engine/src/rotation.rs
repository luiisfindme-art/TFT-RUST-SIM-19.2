//! An actor's rotation as its movement component makes it and its root takes it, to the last bit.
//!
//! The target rule asks whether an enemy is in front (the dot product with the root's forward above or below 0), and
//! on a board of hexes one is often exactly a quarter turn off: then the last bits of the rotation decide. A turn
//! slerps from the rotation at its request to its way's and normalises twice; the component's layers are folded from
//! the first on, normalising after each; the root's write normalises, makes a rotator in degrees and that a
//! quaternion again, whose X axis is the forward.
//!
//! Each normalisation takes an estimate of 1 / sqrt(n) and two Newton steps. For a sum n of 1 or more the estimate is
//! 511/512 and the length ends 4.9e-11 short; just below 1 it is 1 and nothing is lost, so a second one mends the
//! first: how many there are and each sum's last bit say whether the yaw is drawn toward 0 by 9.8e-11 x its sine. The
//! last bits of the sines and arctangents (bionic.rs) count too.

use crate::bionic as m;
use crate::capsule::{Quat, FLAT};

/// Table of the estimate of 1 / sqrt(x): for a number of nine bits, 128 to 511, meaning 1/4 to 1
const ESTIMATE: [u16; 384] = {
    let mut t = [0u16; 384];
    let mut i = 0;
    while i < 384 {
        let a = i as u64 + 128;
        let a = if a < 256 { a * 2 + 1 } else { ((a >> 1 << 1) + 1) * 2 };
        let mut b = 512u64;
        while a * (b + 1) * (b + 1) < 1 << 28 {
            b += 1;
        }
        t[i] = ((b + 1) / 2) as u16;
        i += 1;
    }
    t
};

/// The estimate of 1 / sqrt(x) for a positive, normal number
fn estimate(x: f64) -> f64 {
    let b = x.to_bits();
    let (exp, fraction) = (b >> 52 & 0x7ff, b & ((1 << 52) - 1));
    let scaled = if exp & 1 == 0 { 256 | fraction >> 44 } else { 128 | fraction >> 45 };
    let e = ESTIMATE[scaled as usize - 128] as u64;
    f64::from_bits((3068 - exp) / 2 << 52 | (e & 0xff) << 44)
}

/// One Newton step: (3 - a x b) / 2, rounded once
fn newton(a: f64, b: f64) -> f64 {
    (-a).mul_add(b, 3.0) / 2.0
}

/// The rotation made a length of 1, as every step of the way does it.
pub fn normalised(q: Quat) -> Quat {
    let n = q[2].mul_add(q[2], q[0] * q[0]) + q[3].mul_add(q[3], q[1] * q[1]);
    if n < 1e-8f32 as f64 {
        return FLAT;
    }
    let y = estimate(n);
    let y = y * newton(n, y * y);
    let y = newton(n, y * y) * y;
    q.map(|x| x * y)
}

/// FQuat::Slerp without its normalisation; at the share 1 too `b` is taken sin(o) x (1 / sin(o)) times, which can be
/// a bit less than once.
pub fn slerp(share: f64, a: Quat, b: Quat) -> Quat {
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let side = if dot >= 0.0 { 1.0 } else { -1.0 };
    let dot = dot * side;
    let (mut of_a, mut of_b) = (1.0 - share, side * share);
    if dot < 0.9999 {
        let o = m::acos(dot);
        let inv = 1.0 / m::sin(o);
        (of_a, of_b) = (m::sin(of_a * o) * inv, m::sin(of_b * o) * inv);
    }
    [0, 1, 2, 3].map(|i| b[i] * of_b + a[i] * of_a)
}

/// The rotation of a yaw and a pitch in radians (FVector::ToOrientationQuat, once the way's angles are known).
pub fn of(yaw: f64, pitch: f64) -> Quat {
    let ((sp, cp), (sy, cy)) = (m::sincos(pitch * 0.5), m::sincos(yaw * 0.5));
    [sy * sp, -cy * sp, sy * cp, cy * cp]
}

/// A turn of its own: `share` of the way from `from` to `to`, normalised twice.
pub fn turned(share: f64, from: Quat, to: Quat) -> Quat {
    normalised(normalised(slerp(share as f32 as f64, from, to)))
}

const DEGREES: f64 = 57.29577951308232;
const HALF_RADIANS: f64 = 0.008726646259971648;

/// An angle in degrees between -180 and 180 (FRotator::NormalizeAxis).
fn axis(x: f64) -> f64 {
    let a = x + (x / 360.0).trunc() * -360.0;
    let a = if a >= 0.0 { a } else { a + 360.0 };
    if a > 180.0 { a - 360.0 } else { a }
}

/// Pitch, yaw and roll in degrees (FQuat::Rotator).
pub fn rotator(q: Quat) -> [f64; 3] {
    let [x, y, z, w] = q;
    let test = z * x - w * y;
    let s = z * w + x * y;
    let zy = z * z + y * y;
    let yaw = m::atan2(s + s, 1.0 - (zy + zy)) * DEGREES;
    if test < -0.4999995 {
        [-90.0, yaw, axis(-yaw - 2.0 * m::atan2(x, w) * DEGREES)]
    } else if test > 0.4999995 {
        [90.0, yaw, axis(yaw - 2.0 * m::atan2(x, w) * DEGREES)]
    } else {
        let xy = x * x + y * y;
        [m::asin((test + test).clamp(-1.0, 1.0)) * DEGREES, yaw, m::atan2((w * x + y * z) * -2.0, 1.0 - (xy + xy)) * DEGREES]
    }
}

/// FRotator::Quaternion of the rotator with its angles between -180 and 180.
pub fn quaternion(angles: [f64; 3]) -> Quat {
    let h = angles.map(|x| {
        let x = axis(x);
        (x + (x / 360.0).trunc() * -360.0) * HALF_RADIANS
    });
    let [(sp, cp), (sy, cy), (sr, cr)] = h.map(m::sincos);
    [sy * sp * cr - cy * cp * sr, -(cy * sp * cr) - sy * cp * sr, sy * cp * cr - cy * sp * sr, cy * cp * cr + sy * sp * sr]
}

/// The forward of a rotation: (1, 0, 0) turned as FQuat::RotateVector does it.
pub fn forward(q: Quat) -> (f64, f64, f64) {
    let [x, y, z, w] = q;
    let (ty, tz) = (z + z, -(y + y));
    (1.0 + (y * tz - z * ty), w * ty - x * tz, w * tz + x * ty)
}

/// A local place turned by the rotation it hangs on, as FTransform's product does it: every second product of a
/// difference or a sum is fused with it. The last bit counts: Yasuo's ult stands him 150 beside his victim, level
/// with it and halfway between two hexes, and he slides back to the nearer.
pub fn turned_place(q: Quat, v: [f64; 3]) -> [f64; 3] {
    let ([x, y, z, w], [vx, vy, vz]) = (q, v);
    let cross = |v: [f64; 3]| [(-v[1]).mul_add(z, y * v[2]), (-v[2]).mul_add(x, z * v[0]), (-v[0]).mul_add(y, x * v[1])];
    let t = cross([vx, vy, vz]).map(|c| c + c);
    let far = cross(t);
    [0, 1, 2].map(|i| t[i].mul_add(w, v[i]) + far[i])
}

/// A root's rotation: its rotator, as the last write that turned it left it, and the quaternion made of that.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub q: Quat,
    pub at: [f64; 3],
}

impl Turn {
    /// The root turned to these angles.
    pub fn at(angles: [f64; 3]) -> Turn {
        Turn { q: quaternion(angles), at: angles }
    }
    /// What the root's write makes of a rotation.
    pub fn written(q: Quat) -> Turn {
        Turn::at(rotator(normalised(q)))
    }
}

/// Rotators more than `step` degrees apart on an angle.
pub fn apart(a: [f64; 3], b: [f64; 3], step: f64) -> bool {
    (0..3).any(|i| axis(a[i] - b[i]).abs() > step)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facing(q: Quat, way: (f64, f64)) -> f64 {
        let f = forward(q);
        f.1 * way.1 + f.0 * way.0
    }

    #[test]
    fn a_second_normalisation_mends_the_first() {
        assert_eq!((estimate(1.0), estimate(1.0f64.next_down()), estimate(4.0)), (511.0 / 512.0, 1.0, 511.0 / 1024.0));
        let q = of(-std::f64::consts::FRAC_PI_2, 0.0);
        let one = normalised(q);
        assert!((1.0 - (one[2] * one[2] + one[3] * one[3]) - 9.81e-11).abs() < 1e-13);
        // a unit level with one that faces -90: 9.8e-11 of its distance after one, the last bit after two
        assert!((facing(quaternion(rotator(one)), (1.0, 0.0)) - 9.81e-11).abs() < 1e-13);
        assert!(facing(quaternion(rotator(normalised(one))), (1.0, 0.0)).abs() < 1e-15);
    }

    /// Three picks at a right angle that hang on the last bits of the sines and arctangents (bionic.rs) and on the
    /// turn before the fight (world.rs stand_arrived), each unit with its own layers and places.
    #[test]
    fn three_right_angles() {
        let way = |a: (f64, f64), b: (f64, f64)| (b.0 - a.0, b.1 - a.1);
        let along = |w: (f64, f64)| of(m::atan2(w.1, w.0), 0.0);
        let write = |layers: &[Quat]| Turn::written(layers.iter().fold(layers[0], |q, x| normalised(slerp(1.0, q, *x)))).q;
        let home = Turn::written(normalised(along((1.0, 1.0)))).q;
        // Aphelios, turned from the start to K'Sante; Taric to his left is behind him
        let (aphelios, ksante, taric) = ((199377.56447741739, 491.01525847119683), (199748.22335023712, -150.98474152880317), (199562.89391382725, 598.0152584711968));
        let root = write(&[turned(1.0, home, along(way(aphelios, ksante)))]);
        assert!(facing(root, way(aphelios, taric)) < 0.0);
        // Galio steps from (4,1) to (5,2) over his face turn; Wukong on (4,3) to his left is in front of him. Wukong
        // came there by a leap and stood a last bit beside the hex until he turned, after Galio's last write
        let (from, to, wukong) = ((40118.88222305687, -364.98474152880317), (40304.21165946674, -257.98474152880317), (40118.88222305687, 63.015258471196944));
        let first = write(&[turned(1.0, home, along(way(from, (40118.88222305687, -150.98474152880317))))]);
        let face = turned(1.0, home, along(way((40176.617252986965, -331.65140645699194), (40118.88222305686, 63.015258471196944))));
        let root = write(&[face, turned(1.0, first, along(way(from, to)))]);
        assert!(facing(root, way(to, wukong)) > 0.0);
        // Dr. Mundo steps from (4,4) to (5,4); K'Sante on (4,2) to his right is behind him
        let (from, to, ksante) = ((40118.88222305687, 277.01525847119683), (40304.21165946674, 170.01525847119672), (40118.88222305687, -150.98474152880317));
        let before = write(&[turned(1.0, quaternion([0.0, -60.0, 0.0]), along(way((39933.552786647, 170.01525847119672), from)))]);
        let face = turned(1.0, quaternion([0.0, -138.5, 0.0]), along(way((40176.617252986965, 243.6819233993856), ksante)));
        let root = write(&[face, turned(1.0, before, along(way(from, to)))]);
        assert!(facing(root, way(to, ksante)) < 0.0);
    }

    #[test]
    fn a_rotator_comes_back() {
        for (p, y) in [(0.0, 30.0), (0.0, -120.0), (35.0, 100.0), (-60.0, -170.0), (0.0, 180.0)] {
            let r = rotator(quaternion([p, y, 0.0]));
            assert!(!apart(r, [p, y, 0.0], 1e-9), "{p} {y}: {r:?}");
        }
    }
}
