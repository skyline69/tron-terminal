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
}

impl OrbitCamera {
    /// Frames a bounding sphere from a clean 3/4 studio angle.
    pub fn fit_sphere(center: Vec3, radius: f32) -> Self {
        let fov_y = 40.0f32.to_radians();
        let radius = radius.max(0.05);
        let distance = (radius / (fov_y * 0.5).sin()) * 1.15;
        Self { yaw: 0.65, pitch: 0.38, distance, target: center, fov_y }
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
        self.yaw -= dx_px * SENSITIVITY;
        self.pitch = (self.pitch + dy_px * SENSITIVITY).clamp(-1.54, 1.54);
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
