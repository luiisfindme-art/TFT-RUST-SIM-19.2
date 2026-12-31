//! A unit's root turned in three dimensions, and its collision capsule beside it.
//!
//! A character's capsule hangs on its root, and the character listens to its own movement component, which tells its
//! listeners the new root transform BEFORE it writes it. The listener gives the capsule the rotation beside its root that
//! will keep it upright there, inverse(the new root rotation) x (the new yaw alone), when that differs from the one it has
//! by more than 1e-4 on a part of the quaternion, taken either way round. So a root that starts or changes a pitch (a jump
//! along its velocity, a turn out of one) has its capsule tilted for that one moment, at its old place with its old root
//! rotation, and the overlap update runs there; then the root moves and a second update finds the capsule upright at the
//! new place. A capsule is 750 half high: laid flat it reaches four hexes, so a ghoul asked to jump can touch what lies
//! well beside it.

/// A rotation (x, y, z, w).
pub type Quat = [f64; 4];

/// No rotation.
pub const FLAT: Quat = [0.0, 0.0, 0.0, 1.0];

/// The yaw and pitch (radians) of a rotator without roll: FVector::ToOrientationQuat, FRotator::Quaternion.
pub fn of(yaw: f64, pitch: f64) -> Quat {
    let ((sp, cp), (sy, cy)) = ((pitch * 0.5).sin_cos(), (yaw * 0.5).sin_cos());
    [sp * sy, -sp * cy, cp * sy, cp * cy]
}

/// A rotator (radians): FRotator::Quaternion.
pub fn rotator(pitch: f64, yaw: f64, roll: f64) -> Quat {
    let half = |a: f64| (a / 2.0).sin_cos();
    let ((sp, cp), (sy, cy), (sr, cr)) = (half(pitch), half(yaw), half(roll));
    [cr * sp * sy - sr * cp * cy, -cr * sp * cy - sr * cp * sy, cr * cp * sy - sr * sp * cy, cr * cp * cy + sr * sp * sy]
}

/// `a` x `b`: b first, then a.
pub fn mul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub fn inverse(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Its forward axis (X).
pub fn forward(q: Quat) -> [f64; 3] {
    let [x, y, z, w] = q;
    [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y)]
}

/// Its up axis (Z): the way a capsule lies.
pub fn up(q: Quat) -> [f64; 3] {
    let [x, y, z, w] = q;
    [2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y)]
}

/// Its yaw as a rotator has it (FQuat::Rotator).
pub fn yaw(q: Quat) -> f64 {
    let [x, y, z, w] = q;
    (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z))
}

/// Its pitch as a rotator has it.
pub fn pitch(q: Quat) -> f64 {
    let [x, y, z, w] = q;
    let s = z * x - w * y;
    if s.abs() > 0.4999995 { s.signum() * std::f64::consts::FRAC_PI_2 } else { (2.0 * s).asin() }
}

/// Its roll as a rotator has it.
pub fn roll(q: Quat) -> f64 {
    let [x, y, z, w] = q;
    (-2.0 * (w * x + y * z)).atan2(1.0 - 2.0 * (x * x + y * y))
}

/// Is it a yaw alone?
pub fn is_flat(q: Quat) -> bool {
    q[0].abs() < 1e-12 && q[1].abs() < 1e-12
}

/// FQuat::Slerp, the shorter way round.
pub fn slerp(a: Quat, b: Quat, w: f64) -> Quat {
    if w >= 1.0 {
        return b;
    }
    if w <= 0.0 {
        return a;
    }
    let raw = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let cos = raw.abs();
    let (s0, s1) = if cos < 0.9999 {
        let om = cos.acos();
        let inv = 1.0 / om.sin();
        (((1.0 - w) * om).sin() * inv, (w * om).sin() * inv)
    } else {
        (1.0 - w, w)
    };
    let s1 = if raw >= 0.0 { s1 } else { -s1 };
    let q: Quat = std::array::from_fn(|i| s0 * a[i] + s1 * b[i]);
    let n = q.iter().map(|x| x * x).sum::<f64>().sqrt();
    q.map(|x| x / n)
}

/// The capsule's rotation beside a root turned `root` that stands it upright: what the listener wants.
pub fn beside(root: Quat) -> Quat {
    if is_flat(root) { FLAT } else { mul(inverse(root), of(yaw(root), 0.0)) }
}

/// The listener's test: the same rotation, either way round, within 1e-4 (as a single float) on each part.
pub fn same(a: Quat, b: Quat) -> bool {
    const NEAR: f64 = 9.999999747378752e-5;
    (0..4).all(|i| (a[i] - b[i]).abs() <= NEAR) || (0..4).all(|i| (a[i] + b[i]).abs() <= NEAR)
}

/// How far a point at `p` from a capsule's middle is from its core, a line of half length `half` along `axis`.
pub fn from_core(p: [f64; 3], axis: [f64; 3], half: f64) -> f64 {
    let k = (p[0] * axis[0] + p[1] * axis[1] + p[2] * axis[2]).clamp(-half, half);
    ((p[0] - k * axis[0]).powi(2) + (p[1] - k * axis[1]).powi(2) + (p[2] - k * axis[2]).powi(2)).sqrt()
}

/// How far a box is from that core: `p` its middle from the capsule's, `axes` its axes, `size` its half sizes. The
/// distance of a point of the core from the box has one lowest stretch along the core, which halving finds.
pub fn box_from_core(p: [f64; 3], axes: [[f64; 3]; 3], size: [f64; 3], axis: [f64; 3], half: f64) -> f64 {
    let gap = |k: f64| {
        let d: [f64; 3] = std::array::from_fn(|i| k * axis[i] - p[i]);
        (0..3).map(|j| ((d[0] * axes[j][0] + d[1] * axes[j][1] + d[2] * axes[j][2]).abs() - size[j]).max(0.0).powi(2)).sum::<f64>().sqrt()
    };
    let (mut a, mut b) = (-half, half);
    for _ in 0..100 {
        let (m, n) = (a + (b - a) / 3.0, b - (b - a) / 3.0);
        if gap(m) <= gap(n) { b = n } else { a = m }
    }
    gap((a + b) * 0.5)
}

/// How deep that box holds the core, negative: the shortest way that parts them, along a face of the box or across an edge of it
/// and the core; box_from_core where they are apart.
pub fn box_and_core(p: [f64; 3], axes: [[f64; 3]; 3], size: [f64; 3], axis: [f64; 3], half: f64) -> f64 {
    let apart = box_from_core(p, axes, size, axis, half);
    if apart > 0.0 {
        return apart;
    }
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let across = |a: [f64; 3]| {
        let n = [a[1] * axis[2] - a[2] * axis[1], a[2] * axis[0] - a[0] * axis[2], a[0] * axis[1] - a[1] * axis[0]];
        let l = dot(n, n).sqrt();
        (l > 1e-9).then(|| n.map(|x| x / l))
    };
    let ways = axes.into_iter().chain(axes.into_iter().filter_map(across));
    ways.map(|n| dot(p, n).abs() - (0..3).map(|j| size[j] * dot(axes[j], n).abs()).sum::<f64>() - half * dot(axis, n).abs()).fold(f64::MIN, f64::max)
}

/// Where a box (box_from_core's, its middle from the core's at `p`) that goes the way `d` comes within `reach` of the core:
/// the share of the way, 0 to 1 (0: it is that near from the start), None: never. The distance of two such bodies on a
/// straight way has one lowest stretch.
pub fn box_on_way_to_core(p: [f64; 3], d: [f64; 3], axes: [[f64; 3]; 3], size: [f64; 3], axis: [f64; 3], half: f64, reach: f64) -> Option<f64> {
    let gap = |t: f64| box_from_core(std::array::from_fn(|i| p[i] + t * d[i]), axes, size, axis, half) - reach;
    if gap(0.0) <= 0.0 {
        return Some(0.0);
    }
    let (mut a, mut b) = (0.0, 1.0);
    for _ in 0..60 {
        let (m, n) = (a + (b - a) / 3.0, b - (b - a) / 3.0);
        if gap(m) <= gap(n) { b = n } else { a = m }
    }
    let low = if gap(1.0) <= gap((a + b) * 0.5) { 1.0 } else { (a + b) * 0.5 };
    if gap(low) > 0.0 {
        return None;
    }
    let (mut a, mut b) = (0.0, low);
    for _ in 0..60 {
        let m = (a + b) * 0.5;
        if gap(m) <= 0.0 { b = m } else { a = m }
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f64; 3], b: [f64; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-9)
    }

    #[test]
    fn the_axes_and_the_rotator_of_a_rotation() {
        let (y, p) = (-0.5f64, 1.3f64);
        let q = of(y, p);
        assert!(close(forward(q), [p.cos() * y.cos(), p.cos() * y.sin(), p.sin()]));
        assert!(close(up(q), [-p.sin() * y.cos(), -p.sin() * y.sin(), p.cos()]));
        assert!((yaw(q) - y).abs() < 1e-12 && (pitch(q) - p).abs() < 1e-12);
        assert!(close(up(mul(q, beside(q))), [0.0, 0.0, 1.0]), "upright on its own root");
    }

    /// A unit that faces +x and is asked to jump, its velocity 80 degrees up toward any side: the capsule lies along x.
    #[test]
    fn a_capsule_is_tilted_along_its_old_facing() {
        for yaw in [-0.52, 1.57, 2.6] {
            let p = 80f64.to_radians();
            let a = up(mul(of(0.0, 0.0), beside(of(yaw, p))));
            assert!((a[0].abs() - p.sin()).abs() < 1e-9 && a[1].abs() < 1e-9, "{a:?}");
        }
    }

    #[test]
    fn distances_from_the_core() {
        assert!((from_core([223.18, 52.44, 32.55], [1.0, 0.0, 0.0], 695.0) - 61.722).abs() < 1e-2);
        // (300 to go along y; its edge 20 ahead, within 30 of the core: after 250 of them)
        let way = |x: f64| box_on_way_to_core([x, -300.0, 0.0], [0.0, 300.0, 0.0], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], [10.0, 20.0, 30.0], [1.0, 0.0, 0.0], 695.0, 30.0);
        assert!((way(0.0).unwrap() - 250.0 / 300.0).abs() < 1e-9);
        assert_eq!(way(800.0), None);
        assert!((from_core([741.0, 0.0, 0.0], [1.0, 0.0, 0.0], 695.0) - 46.0).abs() < 1e-9);
        let world = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!((box_from_core([0.0, 100.0, 0.0], world, [10.0, 20.0, 30.0], [1.0, 0.0, 0.0], 695.0) - 80.0).abs() < 1e-6);
        // (the core lies along x: out over its side is the shortest way, 20 + 0 less the 5 it is off)
        assert!((box_and_core([0.0, 5.0, 0.0], world, [10.0, 20.0, 30.0], [1.0, 0.0, 0.0], 695.0) + 15.0).abs() < 1e-9);
        assert!((box_and_core([0.0, 100.0, 0.0], world, [10.0, 20.0, 30.0], [1.0, 0.0, 0.0], 695.0) - 80.0).abs() < 1e-6);
        assert!((box_from_core([800.0, 0.0, 0.0], world, [10.0, 20.0, 30.0], [1.0, 0.0, 0.0], 695.0) - 95.0).abs() < 1e-6);
    }
}
