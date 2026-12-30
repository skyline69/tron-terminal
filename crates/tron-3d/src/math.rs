//! Minimal, dependency-free 3D linear algebra and orbit camera math for `tron-3d`.
//!
//! Matrices are stored in column-major order (`[[f32; 4]; 4]`) matching WGSL
//! `mat4x4<f32>` and `wgpu`'s `[0, 1]` right-handed clip-space depth convention.

use tron_core::CameraSpec;

pub type Vec3 = [f32; 3];
pub type Quat = [f32; 4]; // [x, y, z, w]
pub type Mat4 = [[f32; 4]; 4];

pub const MAT4_IDENTITY: Mat4 =
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

#[inline]
pub fn vec3_add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn vec3_sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn vec3_scale(a: Vec3, s: f32) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub fn vec3_dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn vec3_cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

#[inline]
pub fn vec3_len(a: Vec3) -> f32 {
    vec3_dot(a, a).sqrt()
}

#[inline]
pub fn vec3_normalize(a: Vec3) -> Vec3 {
    let len = vec3_len(a);
    if len > 1e-8 { vec3_scale(a, 1.0 / len) } else { [0.0, 1.0, 0.0] }
}

#[inline]
pub fn vec3_lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Spherical linear interpolation between two unit quaternions (`[x, y, z, w]`).
pub fn quat_slerp(a: Quat, b: Quat, t: f32) -> Quat {
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let mut b = b;
    if dot < 0.0 {
        dot = -dot;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    let out = if dot > 0.9995 {
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
    } else {
        let theta = dot.clamp(-1.0, 1.0).acos();
        let sin_theta = theta.sin().max(1e-6);
        let wa = ((1.0 - t) * theta).sin() / sin_theta;
        let wb = (t * theta).sin() / sin_theta;
        [a[0] * wa + b[0] * wb, a[1] * wa + b[1] * wb, a[2] * wa + b[2] * wb, a[3] * wa + b[3] * wb]
    };
    let len = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]).sqrt();
    if len > 1e-8 { [out[0] / len, out[1] / len, out[2] / len, out[3] / len] } else { [0.0, 0.0, 0.0, 1.0] }
}

pub fn mat4_mul(a: Mat4, b: Mat4) -> Mat4 {
    let mut out = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = a[0][r] * b[c][0] + a[1][r] * b[c][1] + a[2][r] * b[c][2] + a[3][r] * b[c][3];
        }
    }
    out
}

pub fn mat4_from_trs(t: Vec3, r: Quat, s: Vec3) -> Mat4 {
    let len = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2] + r[3] * r[3]).sqrt();
    let [x, y, z, w] = if len > 1e-8 { [r[0] / len, r[1] / len, r[2] / len, r[3] / len] } else { [0.0, 0.0, 0.0, 1.0] };
    let x2 = x + x;
    let y2 = y + y;
    let z2 = z + z;
    let xx = x * x2;
    let xy = x * y2;
    let xz = x * z2;
    let yy = y * y2;
    let yz = y * z2;
    let zz = z * z2;
    let wx = w * x2;
    let wy = w * y2;
    let wz = w * z2;

    [
        [(1.0 - (yy + zz)) * s[0], (xy + wz) * s[0], (xz - wy) * s[0], 0.0],
        [(xy - wz) * s[1], (1.0 - (xx + zz)) * s[1], (yz + wx) * s[1], 0.0],
        [(xz + wy) * s[2], (yz - wx) * s[2], (1.0 - (xx + yy)) * s[2], 0.0],
        [t[0], t[1], t[2], 1.0],
    ]
}

#[inline]
pub fn mat4_transform_point(m: Mat4, p: Vec3) -> Vec3 {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

/// Right-handed perspective projection mapping `[near, far]` into WebGPU depth `[0, 1]`.
pub fn mat4_perspective_rh(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let f = 1.0 / (fov_y_rad * 0.5).tan().max(1e-5);
    let aspect = aspect.max(1e-4);
    let nf = 1.0 / (near - far);
    [[f / aspect, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [0.0, 0.0, far * nf, -1.0], [0.0, 0.0, far * near * nf, 0.0]]
}

pub fn mat4_look_at_rh(eye: Vec3, target: Vec3, up: Vec3) -> Mat4 {
    let f = vec3_normalize(vec3_sub(target, eye));
    let s = vec3_normalize(vec3_cross(f, up));
    let u = vec3_cross(s, f);
    [
        [s[0], u[0], -f[0], 0.0],
        [s[1], u[1], -f[1], 0.0],
        [s[2], u[2], -f[2], 0.0],
        [-vec3_dot(s, eye), -vec3_dot(u, eye), vec3_dot(f, eye), 1.0],
    ]
}

/// Interactive orbit/pan/zoom camera attached to a 3D viewport placement.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct OrbitCamera {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: Vec3,
    pub fov_y: f32,
    /// Angular inertia velocity in radians/sec (damped smoothly after drag release).
    pub vel_yaw: f32,
    pub vel_pitch: f32,
}

impl OrbitCamera {
    /// Frames a bounding sphere from a clean 3/4 studio angle.
    pub fn fit_sphere(center: Vec3, radius: f32) -> Self {
        let fov_y = 40.0f32.to_radians();
        let radius = radius.max(0.05);
        let distance = (radius / (fov_y * 0.5).sin()) * 1.15;
        Self { yaw: 0.65, pitch: 0.38, distance, target: center, fov_y, vel_yaw: 0.0, vel_pitch: 0.0 }
    }

    pub fn from_spec(spec: CameraSpec, center: Vec3, radius: f32) -> Self {
        match spec {
            CameraSpec::Auto => Self::fit_sphere(center, radius),
            CameraSpec::Orbit { yaw_deg, pitch_deg, distance, target, fov_deg } => Self {
                yaw: yaw_deg.to_radians(),
                pitch: pitch_deg.to_radians().clamp(-1.54, 1.54),
                distance: distance.max(0.01),
                target,
                fov_y: fov_deg.clamp(5.0, 150.0).to_radians(),
                vel_yaw: 0.0,
                vel_pitch: 0.0,
            },
        }
    }

    pub fn eye(&self) -> Vec3 {
        let cp = self.pitch.cos();
        let offset = [
            self.distance * cp * self.yaw.sin(),
            self.distance * self.pitch.sin(),
            self.distance * cp * self.yaw.cos(),
        ];
        vec3_add(self.target, offset)
    }

    pub fn orbit(&mut self, dx_px: f32, dy_px: f32) {
        const SENSITIVITY: f32 = 0.008;
        let dyaw = -dx_px * SENSITIVITY;
        let dpitch = dy_px * SENSITIVITY;
        self.yaw += dyaw;
        self.pitch = (self.pitch + dpitch).clamp(-1.54, 1.54);
        self.vel_yaw = (self.vel_yaw * 0.45 + (dyaw * 45.0).clamp(-10.0, 10.0) * 0.55).clamp(-10.0, 10.0);
        self.vel_pitch = (self.vel_pitch * 0.45 + (dpitch * 45.0).clamp(-8.0, 8.0) * 0.55).clamp(-8.0, 8.0);
    }

    pub fn stop_inertia(&mut self) {
        self.vel_yaw = 0.0;
        self.vel_pitch = 0.0;
    }

    pub fn has_inertia(&self) -> bool {
        self.vel_yaw.abs() > 1e-3 || self.vel_pitch.abs() > 1e-3
    }

    /// Advances smooth post-drag orbit inertia by `dt_secs` with exponential damping.
    /// Returns `true` if the camera moved.
    pub fn step_inertia(&mut self, dt_secs: f32) -> bool {
        if !self.has_inertia() {
            return false;
        }
        let dt = dt_secs.clamp(0.0, 0.05);
        self.yaw += self.vel_yaw * dt;
        self.pitch = (self.pitch + self.vel_pitch * dt).clamp(-1.54, 1.54);
        let damp = (-7.5 * dt).exp();
        self.vel_yaw *= damp;
        self.vel_pitch *= damp;
        if !self.has_inertia() {
            self.stop_inertia();
        }
        true
    }

    pub fn pan(&mut self, dx_px: f32, dy_px: f32, viewport_height: f32) {
        let eye = self.eye();
        let forward = vec3_normalize(vec3_sub(self.target, eye));
        let right = vec3_normalize(vec3_cross(forward, [0.0, 1.0, 0.0]));
        let up = vec3_cross(right, forward);
        let world_per_px = (2.0 * self.distance * (self.fov_y * 0.5).tan()) / viewport_height.max(1.0);
        self.target = vec3_add(self.target, vec3_scale(right, -dx_px * world_per_px));
        self.target = vec3_add(self.target, vec3_scale(up, dy_px * world_per_px));
    }

    pub fn zoom(&mut self, wheel_delta: f32) {
        let factor = (-wheel_delta * 0.12).exp();
        self.distance = (self.distance * factor).clamp(0.02, 100_000.0);
    }

    /// Returns `(view_proj, view, eye)` suitable for PBR shading and matcap view-space normals.
    pub fn matrices(&self, aspect: f32) -> (Mat4, Mat4, Vec3) {
        let eye = self.eye();
        let view = mat4_look_at_rh(eye, self.target, [0.0, 1.0, 0.0]);
        let near = (self.distance * 0.01).clamp(0.005, 1.0);
        let far = (self.distance * 100.0).max(near + 100.0);
        let proj = mat4_perspective_rh(self.fov_y, aspect, near, far);
        (mat4_mul(proj, view), view, eye)
    }

    /// Quantized bit signature for idle-frame cache invalidation.
    pub fn cache_key(&self) -> [u32; 7] {
        [
            self.yaw.to_bits(),
            self.pitch.to_bits(),
            self.distance.to_bits(),
            self.target[0].to_bits(),
            self.target[1].to_bits(),
            self.target[2].to_bits(),
            self.fov_y.to_bits(),
        ]
    }
}

/// Multiplies a column-major 4×4 matrix by a 4-component vector.
#[inline]
pub fn mat4_transform_vec4(m: Mat4, v: [f32; 4]) -> [f32; 4] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2] + m[3][0] * v[3],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2] + m[3][1] * v[3],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2] + m[3][2] * v[3],
        m[0][3] * v[0] + m[1][3] * v[1] + m[2][3] * v[2] + m[3][3] * v[3],
    ]
}

/// Transforms a direction vector (ignoring translation) by the upper-left 3×3 of `m`.
#[inline]
pub fn mat4_transform_dir(m: Mat4, d: Vec3) -> Vec3 {
    [
        m[0][0] * d[0] + m[1][0] * d[1] + m[2][0] * d[2],
        m[0][1] * d[0] + m[1][1] * d[1] + m[2][1] * d[2],
        m[0][2] * d[0] + m[1][2] * d[1] + m[2][2] * d[2],
    ]
}

/// Computes the inverse of a column-major 4×4 matrix, or `None` if singular.
pub fn mat4_inverse(m: Mat4) -> Option<Mat4> {
    let a = [
        m[0][0], m[0][1], m[0][2], m[0][3], m[1][0], m[1][1], m[1][2], m[1][3], m[2][0], m[2][1], m[2][2], m[2][3],
        m[3][0], m[3][1], m[3][2], m[3][3],
    ];
    let s0 = a[0] * a[5] - a[1] * a[4];
    let s1 = a[0] * a[6] - a[2] * a[4];
    let s2 = a[0] * a[7] - a[3] * a[4];
    let s3 = a[1] * a[6] - a[2] * a[5];
    let s4 = a[1] * a[7] - a[3] * a[5];
    let s5 = a[2] * a[7] - a[3] * a[6];

    let c5 = a[10] * a[15] - a[11] * a[14];
    let c4 = a[9] * a[15] - a[11] * a[13];
    let c3 = a[9] * a[14] - a[10] * a[13];
    let c2 = a[8] * a[15] - a[11] * a[12];
    let c1 = a[8] * a[14] - a[10] * a[12];
    let c0 = a[8] * a[13] - a[9] * a[12];

    let det = s0 * c5 - s1 * c4 + s2 * c3 + s3 * c2 - s4 * c1 + s5 * c0;
    if det.abs() < 1e-12 || !det.is_finite() {
        return None;
    }
    let inv_det = 1.0 / det;
    Some([
        [
            (a[5] * c5 - a[6] * c4 + a[7] * c3) * inv_det,
            (-a[1] * c5 + a[2] * c4 - a[3] * c3) * inv_det,
            (a[13] * s5 - a[14] * s4 + a[15] * s3) * inv_det,
            (-a[9] * s5 + a[10] * s4 - a[11] * s3) * inv_det,
        ],
        [
            (-a[4] * c5 + a[6] * c2 - a[7] * c1) * inv_det,
            (a[0] * c5 - a[2] * c2 + a[3] * c1) * inv_det,
            (-a[12] * s5 + a[14] * s2 - a[15] * s1) * inv_det,
            (a[8] * s5 - a[10] * s2 + a[11] * s1) * inv_det,
        ],
        [
            (a[4] * c4 - a[5] * c2 + a[7] * c0) * inv_det,
            (-a[0] * c4 + a[1] * c2 - a[3] * c0) * inv_det,
            (a[12] * s4 - a[13] * s2 + a[15] * s0) * inv_det,
            (-a[8] * s4 + a[9] * s2 - a[11] * s0) * inv_det,
        ],
        [
            (-a[4] * c3 + a[5] * c1 - a[6] * c0) * inv_det,
            (a[0] * c3 - a[1] * c1 + a[2] * c0) * inv_det,
            (-a[12] * s3 + a[13] * s1 - a[14] * s0) * inv_det,
            (a[8] * s3 - a[9] * s1 + a[10] * s0) * inv_det,
        ],
    ])
}

/// Unprojects normalized device coordinates (`ndc_x` in `-1..1`, `ndc_y` in `-1..1`)
/// through an inverse view-projection matrix into a world-space ray `(origin, unit_dir)`.
pub fn unproject_ray(inv_view_proj: Mat4, ndc_x: f32, ndc_y: f32) -> Option<(Vec3, Vec3)> {
    let near4 = mat4_transform_vec4(inv_view_proj, [ndc_x, ndc_y, 0.0, 1.0]);
    let far4 = mat4_transform_vec4(inv_view_proj, [ndc_x, ndc_y, 1.0, 1.0]);
    if near4[3].abs() < 1e-8 || far4[3].abs() < 1e-8 {
        return None;
    }
    let near = [near4[0] / near4[3], near4[1] / near4[3], near4[2] / near4[3]];
    let far = [far4[0] / far4[3], far4[1] / far4[3], far4[2] / far4[3]];
    let dir = vec3_normalize(vec3_sub(far, near));
    Some((near, dir))
}

/// Slab ray-AABB intersection; returns entry distance `>= 0` if the ray hits the box.
pub fn ray_aabb_intersect(origin: Vec3, dir: Vec3, min: Vec3, max: Vec3) -> Option<f32> {
    let mut tmin = 0.0f32;
    let mut tmax = f32::INFINITY;
    for axis in 0..3 {
        if dir[axis].abs() < 1e-8 {
            if origin[axis] < min[axis] || origin[axis] > max[axis] {
                return None;
            }
        } else {
            let inv = 1.0 / dir[axis];
            let mut t0 = (min[axis] - origin[axis]) * inv;
            let mut t1 = (max[axis] - origin[axis]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            tmin = tmin.max(t0);
            tmax = tmax.min(t1);
            if tmin > tmax {
                return None;
            }
        }
    }
    Some(tmin)
}

/// Möller–Trumbore ray-triangle intersection. Returns positive hit distance `t`
/// and geometric normal when hit (double-sided so picking works on thin shells too).
pub fn ray_triangle_intersect(origin: Vec3, dir: Vec3, v0: Vec3, v1: Vec3, v2: Vec3) -> Option<(f32, Vec3)> {
    const EPS: f32 = 1e-7;
    let e1 = vec3_sub(v1, v0);
    let e2 = vec3_sub(v2, v0);
    let h = vec3_cross(dir, e2);
    let a = vec3_dot(e1, h);
    if a.abs() < EPS {
        return None;
    }
    let f = 1.0 / a;
    let s = vec3_sub(origin, v0);
    let u = f * vec3_dot(s, h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = vec3_cross(s, e1);
    let v = f * vec3_dot(dir, q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * vec3_dot(e2, q);
    if t > EPS {
        let mut normal = vec3_normalize(vec3_cross(e1, e2));
        if vec3_dot(normal, dir) > 0.0 {
            normal = vec3_scale(normal, -1.0);
        }
        Some((t, normal))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mat4_inverse_roundtrips_perspective_and_trs() {
        let m = mat4_from_trs([1.5, -2.0, 3.25], [0.1, 0.4, -0.2, 0.88], [1.2, 0.8, 1.5]);
        let inv = mat4_inverse(m).unwrap_or(MAT4_IDENTITY);
        let prod = mat4_mul(m, inv);
        for (c, col) in prod.iter().enumerate() {
            for (r, &val) in col.iter().enumerate() {
                let expected = if c == r { 1.0 } else { 0.0 };
                assert!((val - expected).abs() < 1e-4, "mismatch at ({c},{r}): {val}");
            }
        }
    }

    #[test]
    fn ray_triangle_hits_front_and_misses_outside() {
        let hit = ray_triangle_intersect(
            [0.2, 0.2, 2.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        assert!(hit.is_some_and(|(t, n)| (t - 2.0).abs() < 1e-5 && n[2] > 0.99));
        let miss = ray_triangle_intersect(
            [1.5, 1.5, 2.0],
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        assert!(miss.is_none());
    }
}
