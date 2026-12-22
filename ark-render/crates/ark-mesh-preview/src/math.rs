//! UE4's left-handed Z-up vectors, quaternions and bone transforms.

pub type V3 = [f32; 3];
/// `(x, y, z, w)`.
pub type Quat = [f32; 4];

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn mul(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
pub fn hadamard(a: V3, b: V3) -> V3 {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}
pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn len(a: V3) -> f32 {
    dot(a, a).sqrt()
}
pub fn norm(a: V3) -> V3 {
    let l = len(a);
    if l > 1e-8 { mul(a, 1.0 / l) } else { [0.0, 0.0, 1.0] }
}

pub fn qmul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub fn qrot(q: Quat, v: V3) -> V3 {
    let u = [q[0], q[1], q[2]];
    let t = mul(cross(u, v), 2.0);
    add(add(v, mul(t, q[3])), cross(u, t))
}

pub fn qnlerp(a: Quat, mut b: Quat, t: f32) -> Quat {
    if a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() < 0.0 {
        b = b.map(|v| -v);
    }
    let mut q: Quat = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
    let l = q.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-8);
    q.iter_mut().for_each(|v| *v /= l);
    q
}

/// Rotate by `rot`, scale, then translate (`FTransform`).
#[derive(Clone, Copy, Debug)]
pub struct Transform {
    pub rot: Quat,
    pub pos: V3,
    pub scale: V3,
}

impl Transform {
    pub const IDENTITY: Self = Self { rot: [0.0, 0.0, 0.0, 1.0], pos: [0.0; 3], scale: [1.0; 3] };

    pub fn point(&self, p: V3) -> V3 {
        add(qrot(self.rot, hadamard(p, self.scale)), self.pos)
    }

    pub fn direction(&self, d: V3) -> V3 {
        qrot(self.rot, d)
    }

    /// The point in this transform's local space.
    pub fn unpoint(&self, p: V3) -> V3 {
        let inv = [-self.rot[0], -self.rot[1], -self.rot[2], self.rot[3]];
        let v = qrot(inv, sub(p, self.pos));
        std::array::from_fn(|i| v[i] / if self.scale[i].abs() > 1e-6 { self.scale[i] } else { 1.0 })
    }

    pub fn undirection(&self, d: V3) -> V3 {
        qrot([-self.rot[0], -self.rot[1], -self.rot[2], self.rot[3]], d)
    }

    /// `child` expressed in `parent`'s space.
    pub fn compose(parent: &Self, child: &Self) -> Self {
        Self { rot: qmul(parent.rot, child.rot), pos: parent.point(child.pos), scale: hadamard(parent.scale, child.scale) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composing_then_undoing_returns_the_point() {
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let parent = Transform { rot: [0.0, 0.0, s, s], pos: [10.0, 0.0, 0.0], scale: [2.0; 3] };
        let child = Transform { rot: [s, 0.0, 0.0, s], pos: [1.0, 2.0, 3.0], scale: [1.0; 3] };
        let both = Transform::compose(&parent, &child);
        let p = [0.3, -0.7, 5.0];
        let a = both.point(p);
        let b = parent.point(child.point(p));
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 1e-4, "{a:?} {b:?}");
            assert!((both.unpoint(a)[i] - p[i]).abs() < 1e-4);
        }
        // Yaw +90 turns +X into +Y in UE's left-handed frame.
        let x = qrot([0.0, 0.0, s, s], [1.0, 0.0, 0.0]);
        assert!((x[1] - 1.0).abs() < 1e-5, "{x:?}");
    }
}
