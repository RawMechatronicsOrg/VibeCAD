//! The 3D view: draws the scene into offscreen textures with wgpu and hands the colour texture
//! to egui as an image. The view is drawn with 4x MSAA (when the GPU has it) and resolved into
//! that texture. Face ids for picking are drawn in a separate single-sample pass, only on a
//! click, from the same camera and the same culled instances as the frame on screen.
//!
//! Each mesh is uploaded once, in chunks as the worker's batches arrive. Until its mesh is
//! there an instance is drawn as a translucent box. Every frame, the instances whose box is in
//! view are packed into an instance buffer (matrix, ids), grouped by mesh, and each group is one
//! instanced draw. Closed solids are drawn with back faces culled; everything else from both
//! sides.
//!
//! Scans are kept apart from the scene, which is replaced on every edit: each is uploaded once,
//! a buffer group per frame, and drawn chunk by chunk as discs, as many points of a chunk as its
//! size on screen needs (see `cloud::level_of_detail`), within a budget of points per frame.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use eframe::egui;
use eframe::egui_wgpu::{self, wgpu};
use glam::{DMat4, Mat3, Mat4, Vec3};
use wgpu::util::DeviceExt as _;

use crate::camera::{Frustum, look_at_rh, orthographic_rh};
use crate::cloud::{self, Cloud};
use crate::scene::{DEFAULT_COLOR, InstanceInfo, MeshBatch, SceneData, Vertex};

// egui shows a native texture's bytes as they are, so the view is drawn without sRGB encoding
// and a captured frame matches the screen.
const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const ID_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const MSAA: u32 = 4;
/// Muted pastels for objects that only have FreeCAD's default grey.
const PALETTE: [[u8; 3]; 8] = [
    [158, 188, 222],
    [228, 178, 156],
    [166, 206, 166],
    [230, 210, 156],
    [196, 178, 222],
    [150, 206, 204],
    [226, 172, 188],
    [214, 190, 214],
];

const SHADER: &str = r#"
struct U {
    view_proj: mat4x4<f32>,
    light: vec4<f32>,       // xyz: direction the camera looks in
    sel: vec4<u32>,         // x: selected face id, y: selected instance id
    view: vec4<f32>,        // x, y: viewport in pixels, z: edge width in pixels
    opts: vec4<u32>,        // y: palette colours on, z: studio light on, w: blueprint
    grid: vec4<f32>,        // ground grid: half size, major step, minor step (mm)
    bg: vec4<f32>,          // background colour at the bottom of the view
    eye: vec4<f32>,         // xyz: the camera's position, w: 1 in perspective, 0 orthographic
    shadow_proj: mat4x4<f32>, // document coordinates to the key light's shadow map
    key: vec4<f32>,         // xyz: toward the key light, w: a shadow map texel in mm (0: no map)
    floor: vec4<f32>,       // the floor under the scene: x, y its centre, z its height, w its radius
};
@group(0) @binding(0) var<uniform> u: U;
// One RGBA8 colour per global face id - 1.
@group(0) @binding(1) var<storage, read> face_colors: array<u32>;
// Edge line list of all meshes, xyz per point, in mesh coordinates.
@group(0) @binding(2) var<storage, read> edge_points: array<f32>;

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) face: u32,         // 0-based face of the mesh
};
struct Inst {
    @location(3) m0: vec4<f32>,     // model matrix, by columns
    @location(4) m1: vec4<f32>,
    @location(5) m2: vec4<f32>,
    @location(6) m3: vec4<f32>,
    @location(7) n0: vec3<f32>,     // normal matrix, by columns
    @location(8) n1: vec3<f32>,
    @location(9) n2: vec3<f32>,
    // x: 1-based instance id, y: faces before this instance, z: palette colour (RGBA8, 0: none),
    // w: the object's own colour (RGBA8), for its box while the mesh is not here
    @location(10) ids: vec4<u32>,
    // The appearance's specular colour and shininess (RGBA8), 0 for FreeCAD's default finish.
    @location(11) finish: u32,
};
struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) face: u32,
    @location(3) @interpolate(flat) lit: u32,
    @location(4) world: vec3<f32>,
    @location(5) @interpolate(flat) finish: u32,
};

// What the studio light reads besides the uniforms: the key light's shadow map and this frame's
// ambient occlusion, one value per pixel. Group 1 is the scans'.
@group(2) @binding(0) var shadow_map: texture_depth_2d;
@group(2) @binding(1) var shadow_cmp: sampler_comparison;
@group(2) @binding(2) var occlusion: texture_2d<f32>;

fn model(i: Inst) -> mat4x4<f32> {
    return mat4x4<f32>(i.m0, i.m1, i.m2, i.m3);
}

@vertex
fn vs_face(v: VIn, i: Inst) -> VOut {
    var o: VOut;
    let world = model(i) * vec4<f32>(v.pos, 1.0);
    o.clip = u.view_proj * world;
    o.normal = mat3x3<f32>(i.n0, i.n1, i.n2) * v.normal;
    let face = i.ids.y + v.face;
    o.color = unpack4x8unorm(face_colors[face]);
    if (u.opts.y != 0u && i.ids.z != 0u) {
        o.color = unpack4x8unorm(i.ids.z);
    }
    o.face = face + 1u;
    o.lit = i.ids.w;
    o.world = world.xyz / world.w;
    o.finish = i.finish;
    return o;
}

// Toward the eye from a point: the same everywhere in an orthographic view.
fn view_dir(world: vec3<f32>) -> vec3<f32> {
    return select(-u.light.xyz, normalize(u.eye.xyz - world), u.eye.w > 0.5);
}

// The face's normal turned toward the eye. Two-sided: open shells and flipped faces still read
// as surfaces.
fn facing_normal(v: VOut, to_eye: vec3<f32>) -> vec3<f32> {
    // A vertex used only by degenerate triangles has no normal; do not let it turn into NaN.
    let n = select(vec3<f32>(0.0, 0.0, 1.0), normalize(v.normal), dot(v.normal, v.normal) > 1e-20);
    return select(n, -n, dot(n, to_eye) < 0.0);
}

@fragment
fn fs_face(v: VOut) -> @location(0) vec4<f32> {
    if (u.opts.w != 0u) {
        let to_eye = view_dir(v.world);
        var c = blueprint_face(facing_normal(v, to_eye), to_eye, v.clip.xy);
        if (v.lit != 0u) {
            c = mix(c, vec3<f32>(0.45, 0.85, 1.00), 0.30);
        }
        if (v.face == u.sel.x && v.face != 0u) {
            c = mix(c, vec3<f32>(1.00, 0.85, 0.40), 0.45);
        }
        return vec4<f32>(c, 1.0);
    }
    var base = v.color.rgb;
    if (v.lit != 0u) {
        base = mix(base, vec3<f32>(0.35, 0.85, 0.45), 0.35);
    }
    if (v.face == u.sel.x && v.face != 0u) {
        base = mix(base, vec3<f32>(0.20, 0.75, 1.00), 0.65);
    }
    if (u.opts.z != 0u) {
        let to_eye = view_dir(v.world);
        let n = facing_normal(v, to_eye);
        return vec4<f32>(studio(base, n, to_eye, v.world, vec2<i32>(v.clip.xy), v.finish), 1.0);
    }
    let to_eye = -u.light.xyz;
    return vec4<f32>(shade(base, facing_normal(v, to_eye), to_eye), 1.0);
}

// The normal pass before a studio-lit frame: the faces' normals and depth, which the ambient
// occlusion pass reads.
@fragment
fn fs_normal(v: VOut) -> @location(0) vec4<f32> {
    return vec4<f32>(facing_normal(v, view_dir(v.world)), 1.0);
}

// The key light's depth, for its shadow map.
@vertex
fn vs_shadow(v: VIn, i: Inst) -> @builtin(position) vec4<f32> {
    return u.shadow_proj * (model(i) * vec4<f32>(v.pos, 1.0));
}

const PI: f32 = 3.14159265;
// Irradiance of the key light and of the headlight that fills in where it does not reach.
const KEY_LIGHT: f32 = 2.4;
const HEAD_LIGHT: f32 = 0.32;
const EXPOSURE: f32 = 1.15;

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

// Share of the key light that reaches a point: 1 lit, 0 in shadow, soft at the edges.
fn shadow_at(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if (u.key.w <= 0.0) {
        return 1.0;
    }
    // Pushed out along the normal by two texels, so a lit face does not shadow itself.
    let p = u.shadow_proj * vec4<f32>(world + n * u.key.w * 2.0, 1.0);
    let uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    if (any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || p.z > 1.0) {
        return 1.0;
    }
    var disc = array<vec2<f32>, 12>(
        vec2<f32>(-0.326, -0.406), vec2<f32>(-0.840, -0.074), vec2<f32>(-0.696, 0.457), vec2<f32>(-0.203, 0.621),
        vec2<f32>(0.962, -0.195), vec2<f32>(0.473, -0.480), vec2<f32>(0.519, 0.767), vec2<f32>(0.185, -0.893),
        vec2<f32>(0.507, 0.064), vec2<f32>(0.896, 0.412), vec2<f32>(-0.322, -0.933), vec2<f32>(-0.792, -0.598));
    let texel = 1.0 / vec2<f32>(textureDimensions(shadow_map));
    var lit = 0.0;
    for (var i = 0; i < 12; i++) {
        lit += textureSampleCompareLevel(shadow_map, shadow_cmp, uv + disc[i] * texel * 2.0, p.z);
    }
    return lit / 12.0;
}

fn ggx(nh: f32, a: f32) -> f32 {
    let a2 = a * a;
    let d = nh * nh * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

fn smith(nv: f32, nl: f32, rough: f32) -> f32 {
    let k = (rough + 1.0) * (rough + 1.0) / 8.0;
    return nv / (nv * (1.0 - k) + k) * nl / (nl * (1.0 - k) + k);
}

fn schlick(f0: vec3<f32>, c: f32) -> vec3<f32> {
    return f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - c, 5.0);
}

// The share of the environment a surface reflects, by its roughness and how steeply it is seen
// (Karis' fit of the split-sum lookup table).
fn env_brdf(f0: vec3<f32>, rough: f32, nv: f32) -> vec3<f32> {
    let r = rough * vec4<f32>(-1.0, -0.0275, -0.572, 0.022) + vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(r.x * r.x, exp2(-9.28 * nv)) * r.x + r.y;
    let ab = vec2<f32>(-1.04, 1.04) * a004 + r.zw;
    return f0 * ab.x + vec3<f32>(ab.y);
}

// The studio a shiny part reflects: the view's sky over a darker floor, a large soft box where
// the key light is and a fainter one across from it. Rougher surfaces see it blurred.
fn environment(r: vec3<f32>, rough: f32) -> vec3<f32> {
    let horizon = to_linear(u.bg.rgb);
    let top = to_linear(bg_top());
    let blur = mix(0.04, 0.9, rough);
    let sky = mix(horizon, top, clamp(r.z, 0.0, 1.0));
    var c = mix(horizon * 0.3, sky, smoothstep(-blur, blur, r.z));
    let sharp = mix(500.0, 5.0, rough);
    let fill = normalize(vec3<f32>(-u.key.x, -u.key.y, u.key.z * 0.5));
    c += vec3<f32>(pow(max(dot(r, u.key.xyz), 0.0), sharp) * mix(5.0, 1.0, rough));
    c += vec3<f32>(pow(max(dot(r, fill), 0.0), sharp) * mix(2.0, 0.4, rough));
    return c;
}

// Filmic curve (Narkowicz's fit of ACES): bright parts roll off instead of clipping.
fn tonemap(c: vec3<f32>) -> vec3<f32> {
    let x = c * EXPOSURE;
    let mapped = clamp(x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
    return pow(mapped, vec3<f32>(1.0 / 2.2));
}

// Physically based shading under the studio light: a key light that casts shadows, a headlight,
// the environment's light and reflections, darkened by ambient occlusion. `finish` is the
// appearance's specular colour and shininess from FreeCAD; without one the part is plastic.
fn studio(srgb: vec3<f32>, n: vec3<f32>, v: vec3<f32>, world: vec3<f32>, px: vec2<i32>, finish: u32) -> vec3<f32> {
    let albedo = to_linear(srgb);
    var f0 = vec3<f32>(0.04);
    var rough = 0.42;
    if (finish != 0u) {
        let f = unpack4x8unorm(finish);
        f0 = clamp(0.9 * f.rgb * f.rgb, vec3<f32>(0.02), vec3<f32>(0.95));
        // Coin's Phong exponent is 128 times the shininess; its GGX equivalent.
        rough = clamp(sqrt(sqrt(2.0 / (128.0 * f.a + 2.0))), 0.08, 1.0);
    }
    let nv = max(dot(n, v), 1e-3);
    let l = u.key.xyz;
    let nl = max(dot(n, l), 0.0);
    let h = normalize(l + v);
    let fk = schlick(f0, max(dot(v, h), 0.0));
    let spec = ggx(max(dot(n, h), 0.0), rough * rough) * smith(nv, nl, rough) * fk / (4.0 * nv * max(nl, 1e-3));
    let key = ((vec3<f32>(1.0) - fk) * albedo / PI + spec) * nl * KEY_LIGHT * shadow_at(world, n);
    let occ = textureLoad(occlusion, px, 0).r;
    let head = albedo * (vec3<f32>(1.0) - f0) * nv * HEAD_LIGHT * mix(1.0, occ, 0.5);
    let fr = f0 + (max(vec3<f32>(1.0 - rough), f0) - f0) * pow(1.0 - nv, 5.0);
    let sky = mix(to_linear(u.bg.rgb) * 0.3, to_linear(mix(u.bg.rgb, vec3<f32>(1.0), 0.85)), n.z * 0.5 + 0.5) * 0.6;
    let ambient = (albedo * (vec3<f32>(1.0) - fr) * sky + environment(reflect(-v, n), rough) * env_brdf(f0, rough, nv)) * occ;
    return tonemap(key + head + ambient);
}

// The floor under the scene in studio light, on the ground grid's plane unless the scene reaches
// below it: only the shadows and occlusion on it, over the background, fading out toward its rim.
struct FOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) p: vec2<f32>,
};

@vertex
fn vs_floor(@builtin(vertex_index) i: u32) -> FOut {
    var corners = array<vec2<f32>, 6>(vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
                                      vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0));
    let p = u.floor.xy + corners[i] * u.floor.w;
    var o: FOut;
    o.clip = u.view_proj * vec4<f32>(p, u.floor.z, 1.0);
    o.p = p;
    return o;
}

@fragment
fn fs_floor(v: FOut) -> @location(0) vec4<f32> {
    let fade = 1.0 - smoothstep(0.45, 1.0, length(v.p - u.floor.xy) / u.floor.w);
    let lit = shadow_at(vec3<f32>(v.p, u.floor.z), vec3<f32>(0.0, 0.0, 1.0));
    let occ = textureLoad(occlusion, vec2<i32>(v.clip.xy), 0).r;
    // A shadow of the background's own hue, darker, as a shadow on that paper would be.
    return vec4<f32>(u.bg.rgb * 0.12, (1.0 - lit * occ) * 0.55 * fade);
}

@fragment
fn fs_floor_normal(v: FOut) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 1.0, 1.0);
}

// Plastic, lit in linear light and written back as sRGB: a soft sky and ground, a headlight and
// a key light from above-front, and a soft highlight. Lighting the sRGB values directly (as
// before) darkens and greys every face turned away from the light; in linear light the colour
// keeps its strength and the highlight reads as a smooth, solid material.
fn shade(srgb: vec3<f32>, n: vec3<f32>, to_eye: vec3<f32>) -> vec3<f32> {
    let albedo = pow(srgb, vec3<f32>(2.2));
    let key = normalize(vec3<f32>(0.35, -0.45, 0.82));
    let head = max(dot(n, to_eye), 0.0);
    let diffuse = max(dot(n, key), 0.0);
    let ambient = mix(vec3<f32>(0.13, 0.125, 0.12), vec3<f32>(0.30, 0.31, 0.33), n.z * 0.5 + 0.5);
    let light = ambient + vec3<f32>(0.42 * head + 0.55 * diffuse);
    let spec = 0.22 * pow(max(dot(n, normalize(key + to_eye)), 0.0), 60.0) + 0.10 * pow(head, 80.0);
    let fresnel = 0.05 * pow(1.0 - head, 4.0);
    let c = albedo * light + vec3<f32>(spec + fresnel);
    // A soft shoulder instead of a hard clip, so highlights on light parts do not burn out.
    let mapped = c / (1.0 + 0.2 * c) * 1.12;
    return pow(clamp(mapped, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
}

// A face on a blueprint: the paper's own blue, a little lighter where it faces the light, and
// whitening toward its outline where it turns away, as a draughtsman's hatching would.
fn blueprint_face(n: vec3<f32>, to_eye: vec3<f32>, px: vec2<f32>) -> vec3<f32> {
    let head = max(dot(n, to_eye), 0.0);
    let key = normalize(vec3<f32>(0.35, -0.45, 0.82));
    let lit = 0.5 * max(dot(n, key), 0.0) + 0.5 * head;
    let body = u.bg.rgb * (1.05 + 0.45 * lit);
    let rim = pow(1.0 - head, 3.0);
    let c = mix(body, vec3<f32>(0.90, 0.95, 1.0), 0.45 * rim);
    return clamp(c * paper(px), vec3<f32>(0.0), vec3<f32>(1.0));
}

// The face id pass: no lighting, one integer per pixel.
@fragment
fn fs_id(v: VOut) -> @location(0) u32 {
    return v.face;
}

// Instances whose mesh has not arrived yet: their shape's box, translucent, in their colour.
struct BIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
};
struct BOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) lit: u32,
};

@vertex
fn vs_box(v: BIn, i: Inst) -> BOut {
    var o: BOut;
    o.clip = u.view_proj * (model(i) * vec4<f32>(v.pos, 1.0));
    o.normal = mat3x3<f32>(i.n0, i.n1, i.n2) * v.normal;
    o.color = unpack4x8unorm(i.ids.w);
    if (u.opts.y != 0u && i.ids.z != 0u) {
        o.color = unpack4x8unorm(i.ids.z);
    }
    o.lit = i.ids.w;
    return o;
}

@fragment
fn fs_box(v: BOut) -> @location(0) vec4<f32> {
    let n = select(vec3<f32>(0.0, 0.0, 1.0), normalize(v.normal), dot(v.normal, v.normal) > 1e-20);
    var base = v.color.rgb;
    if (v.lit != 0u) {
        base = mix(base, vec3<f32>(0.35, 0.85, 0.45), 0.5);
    }
    return vec4<f32>(base * (0.55 + 0.45 * abs(dot(n, u.light.xyz))), 0.35);
}

// The background: a vertical gradient from near white at the top to `bg` at the bottom.
// The top keeps a little of the bottom's hue, so a warm background stays warm all the way up.
fn bg_top() -> vec3<f32> {
    return mix(u.bg.rgb, vec3<f32>(1.0), 0.8);
}

struct BgOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) t: f32,
};

@vertex
fn vs_bg(@builtin(vertex_index) i: u32) -> BgOut {
    var corners = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    var o: BgOut;
    o.clip = vec4<f32>(corners[i], 1.0, 1.0);
    o.t = corners[i].y * 0.5 + 0.5;
    return o;
}

// Paper under the gradient, in screen pixels so it stays put while the camera moves: soft
// cloudy unevenness, fibres lying mostly one way, and a fine grain. A few percent each, so it
// reads as a surface without drawing the eye.
fn hash2(p: vec2<i32>) -> f32 {
    var h = bitcast<u32>(p.x) * 1597334677u ^ bitcast<u32>(p.y) * 3812015801u;
    h = (h ^ (h >> 16u)) * 2246822519u;
    h = (h ^ (h >> 13u)) * 3266489917u;
    return f32(h ^ (h >> 16u)) / 4294967295.0;
}

fn value_noise(p: vec2<f32>) -> f32 {
    let i = vec2<i32>(floor(p));
    let f = fract(p);
    let s = f * f * (3.0 - 2.0 * f);
    let a = mix(hash2(i), hash2(i + vec2<i32>(1, 0)), s.x);
    let b = mix(hash2(i + vec2<i32>(0, 1)), hash2(i + vec2<i32>(1, 1)), s.x);
    return mix(a, b, s.y);
}

fn fbm(p: vec2<f32>) -> f32 {
    var sum = 0.0;
    var amp = 0.5;
    var q = p;
    for (var k = 0; k < 4; k++) {
        sum += amp * value_noise(q);
        q = q * 2.03 + vec2<f32>(17.1, 9.3);
        amp *= 0.5;
    }
    return sum;
}

fn fibres(px: vec2<f32>, dir: vec2<f32>, seed: vec2<f32>) -> f32 {
    let along = vec2<f32>(dot(px, dir), dot(px, vec2<f32>(-dir.y, dir.x)));
    // Stretched noise, kept only where it peaks: short, thin, scattered strands.
    return max(fbm(along / vec2<f32>(16.0, 2.0) + seed) - 0.62, 0.0);
}

fn paper(px: vec2<f32>) -> f32 {
    let clouds = fbm(px / 260.0) - 0.5;
    let mottle = fbm(px / 45.0 + vec2<f32>(51.0, 7.0)) - 0.5;
    let strands = fibres(px, vec2<f32>(0.94, 0.34), vec2<f32>(0.0)) + fibres(px, vec2<f32>(0.42, -0.91), vec2<f32>(33.0, 71.0));
    let grain = hash2(vec2<i32>(px)) - 0.5;
    return 1.0 + clouds * 0.05 + mottle * 0.018 - strands * 0.09 + grain * 0.02;
}

@fragment
fn fs_bg(v: BgOut) -> @location(0) vec4<f32> {
    if (u.opts.w != 0u) {
        // Blueprint paper: one blue, a little lighter at the top and darker toward the corners,
        // with a stronger mottle than white paper shows (the dye soaks in unevenly).
        let uv = v.clip.xy / max(u.view.xy, vec2<f32>(1.0)) - 0.5;
        let vignette = 1.0 - 0.35 * dot(uv, uv);
        let blotch = fbm(v.clip.xy / 120.0 + vec2<f32>(5.0, 23.0)) - 0.5;
        let c = u.bg.rgb * (1.0 + 0.12 * clamp(v.t, 0.0, 1.0)) * vignette * (1.0 + 0.10 * blotch);
        return vec4<f32>(clamp(c * paper(v.clip.xy), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }
    // Plain, as Fusion's canvas is: no paper grain under the parts.
    return vec4<f32>(mix(u.bg.rgb, bg_top(), clamp(v.t, 0.0, 1.0)), 1.0);
}

// The ground grid: a square on z = 0 around the origin, drawn per pixel. Minor and major lines,
// the outline of the square, and the X (red) and Y (green) axes across it.
struct GOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) p: vec2<f32>,
};

@vertex
fn vs_grid(@builtin(vertex_index) i: u32) -> GOut {
    var corners = array<vec2<f32>, 6>(vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
                                      vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0));
    // A little past the outline, so the outline's soft edge is whole.
    let p = corners[i] * u.grid.x * 1.01;
    var o: GOut;
    o.clip = u.view_proj * vec4<f32>(p, 0.0, 1.0);
    o.p = p;
    return o;
}

// How much of a line of the `step` lattice covers this pixel, faded out where cells get smaller
// than a few pixels so the far grid does not turn into a grey blur.
fn lattice(p: vec2<f32>, step: f32) -> f32 {
    let c = p / step;
    let w = max(fwidth(c), vec2<f32>(1e-6));
    let line = vec2<f32>(1.0) - min(abs(fract(c - 0.5) - 0.5) / w, vec2<f32>(1.0));
    let fade = vec2<f32>(1.0) - smoothstep(vec2<f32>(0.12), vec2<f32>(0.3), w);
    return max(line.x * fade.x, line.y * fade.y);
}

@fragment
fn fs_grid(v: GOut) -> @location(0) vec4<f32> {
    let half = u.grid.x;
    let fw = max(fwidth(v.p), vec2<f32>(1e-6));
    // Pixels from the outline, positive inside.
    let inside = min((half - abs(v.p.x)) / fw.x, (half - abs(v.p.y)) / fw.y);
    if (inside < -1.0) {
        discard;
    }
    let outline = 1.0 - clamp(abs(inside), 0.0, 1.0);
    let minor = lattice(v.p, u.grid.z) * step(0.0, inside);
    let major = lattice(v.p, u.grid.y) * step(0.0, inside);
    let x_axis = (1.0 - clamp(abs(v.p.y) / fw.y - 0.5, 0.0, 1.0)) * step(0.0, inside);
    let y_axis = (1.0 - clamp(abs(v.p.x) / fw.x - 0.5, 0.0, 1.0)) * step(0.0, inside);
    var a = max(max(0.16 * minor, 0.34 * major), 0.62 * outline);
    var c = vec3<f32>(0.32, 0.33, 0.35);
    var x_colour = vec3<f32>(0.90, 0.25, 0.22);
    var y_colour = vec3<f32>(0.25, 0.68, 0.30);
    if (u.opts.w != 0u) {
        // White chalk on the blue; the axes only tinted.
        a = max(max(0.10 * minor, 0.22 * major), 0.5 * outline);
        c = vec3<f32>(0.88, 0.93, 1.0);
        x_colour = vec3<f32>(1.0, 0.62, 0.58);
        y_colour = vec3<f32>(0.66, 1.0, 0.70);
    }
    c = mix(c, x_colour, x_axis);
    a = max(a, 0.85 * x_axis);
    c = mix(c, y_colour, y_axis * (1.0 - x_axis));
    a = max(a, 0.85 * y_axis);
    return vec4<f32>(c, a);
}

// The grid's scale: text lying on the ground, its glyphs from egui's font atlas. Tested against
// the depth like the grid, so a part standing in front of a number hides it.
@group(3) @binding(0) var label_atlas: texture_2d<f32>;
@group(3) @binding(1) var label_sampler: sampler;

struct LOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_label(@location(0) p: vec3<f32>, @location(1) uv: vec2<f32>, @location(2) color: vec4<f32>) -> LOut {
    var o: LOut;
    o.clip = u.view_proj * vec4<f32>(p, 1.0);
    o.uv = uv;
    o.color = color;
    return o;
}

@fragment
fn fs_label(v: LOut) -> @location(0) vec4<f32> {
    // egui's colours are premultiplied and the glyph's coverage is the atlas's alpha.
    let a = v.color.a * textureSample(label_atlas, label_sampler, v.uv).a;
    return vec4<f32>(v.color.rgb / max(v.color.a, 1e-4), a);
}

struct EOut {
    @builtin(position) clip: vec4<f32>,
    // Signed distance from the centre line, in pixels.
    @location(0) @interpolate(linear) across: f32,
    @location(1) @interpolate(flat) lit: u32,
};

fn edge_point(i: u32) -> vec3<f32> {
    return vec3<f32>(edge_points[3u * i], edge_points[3u * i + 1u], edge_points[3u * i + 2u]);
}

// A clip-space point moved toward the eye by `px` pixels' worth of world at its depth, in depth
// only: it stays where it is on screen. Row 1 of view_proj is the projection's y scale times the
// view's unit up vector, so its length is that scale, for ortho and perspective alike.
fn toward_eye(c: vec4<f32>, px: f32) -> vec4<f32> {
    let y_scale = length(vec3<f32>(u.view_proj[0][1], u.view_proj[1][1], u.view_proj[2][1]));
    let t = px * c.w / (y_scale * u.view.y * 0.5);
    let d = u.view_proj * vec4<f32>(-u.light.xyz, 0.0);
    let z = (c.z + t * d.z) / (c.w + t * d.w);
    return vec4<f32>(c.xy, max(z, 0.0) * c.w, c.w);
}

// Each segment of the line list becomes a quad facing the screen: six vertices, two triangles.
// The draw's vertex range is the mesh's edge points times three, so vertex_index / 6 is the
// segment and vertex_index % 6 the corner.
@vertex
fn vs_edge(@builtin(vertex_index) vi: u32, i: Inst) -> EOut {
    var o: EOut;
    o.lit = i.ids.w;
    o.across = 0.0;
    let seg = vi / 6u;
    let k = vi % 6u;
    var a = u.view_proj * (model(i) * vec4<f32>(edge_point(2u * seg), 1.0));
    var b = u.view_proj * (model(i) * vec4<f32>(edge_point(2u * seg + 1u), 1.0));
    // Clip against the near plane (z = 0 in wgpu's clip space) before dividing by w.
    if (a.z < 0.0 && b.z < 0.0) {
        o.clip = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        return o;
    }
    if (a.z < 0.0) {
        a = mix(a, b, a.z / (a.z - b.z));
    } else if (b.z < 0.0) {
        b = mix(b, a, b.z / (b.z - a.z));
    }
    let half_view = u.view.xy * 0.5;
    let half_width = u.view.z * 0.5;
    // One pixel of fringe for the falloff; the ends reach half the width past the points so that
    // segments of a polyline overlap at corners instead of leaving notches.
    let reach = half_width + 1.0;
    // The quad lies at the depth of its centre line, so a face turned toward the eye beside the
    // line comes in front of its inner half and eats it, the more the steeper the face: a wide
    // line looked uneven. Pull it toward the eye by twice its reach, enough for faces up to
    // about 60 degrees from facing the eye; faces closer to edge-on hide less of it anyway.
    a = toward_eye(a, 2.0 * reach);
    b = toward_eye(b, 2.0 * reach);
    let d = b.xy / b.w * half_view - a.xy / a.w * half_view;
    let len = length(d);
    let dir = select(vec2<f32>(1.0, 0.0), d / max(len, 1e-6), len > 1e-6);
    let normal = vec2<f32>(-dir.y, dir.x);
    // Corners: (a, -) (b, -) (b, +) and (a, -) (b, +) (a, +).
    let at_b = k == 1u || k == 2u || k == 4u;
    let side = select(-1.0, 1.0, k == 2u || k == 4u || k == 5u);
    var p = select(a, b, at_b);
    let off = normal * side * reach + dir * select(-half_width, half_width, at_b);
    p = vec4<f32>(p.xy + off / half_view * p.w, p.zw);
    o.clip = p;
    o.across = side * reach;
    return o;
}

@fragment
fn fs_edge(v: EOut) -> @location(0) vec4<f32> {
    let alpha = clamp(u.view.z * 0.5 + 0.5 - abs(v.across), 0.0, 1.0);
    if (u.opts.w != 0u) {
        if (v.lit != 0u) {
            return vec4<f32>(1.00, 0.85, 0.40, alpha);
        }
        return vec4<f32>(0.93, 0.96, 1.00, alpha * 0.92);
    }
    if (v.lit != 0u) {
        return vec4<f32>(0.10, 0.55, 0.20, alpha);
    }
    return vec4<f32>(0.06, 0.06, 0.08, alpha);
}

// Scans: every point a disc facing the screen, six vertices per point. A draw is one chunk: its
// vertex range is its points times six within its group's buffer, its instance the chunk's
// index, which gives the width its level of detail chose.
struct CloudU {
    // Scan coordinates to clip space, composed in f64: a scan far from the origin (a site
    // grid, a georeferenced survey) keeps the steps between its points.
    mvp: mat4x4<f32>,
    // The inverse transpose of the model matrix's 3x3, in the first three columns.
    normal: mat4x4<f32>,
    // For points without colours of their own.
    color: vec4<f32>,
    // x: the points have colours, y: the scan is selected, z: how points are coloured (0 their
    // own colours, 1 one colour, 2 by height, 3 by normal), w: lit
    flags: vec4<u32>,
    // x, y: the heights the colour ramp runs between, z: the points' width, times
    ramp: vec4<f32>,
    // Row 2 of the scan's model matrix: a point's height in the document.
    zrow: vec4<f32>,
};
struct CPoint {
    x: f32,
    y: f32,
    z: f32,
    color: u32,
    normal: u32,    // octahedral, two snorm16
};
@group(1) @binding(0) var<storage, read> cloud_points: array<CPoint>;
@group(1) @binding(1) var<uniform> cu: CloudU;
// Width in pixels per chunk, this frame.
@group(1) @binding(2) var<storage, read> chunk_sizes: array<f32>;
// Two bits a point, sixteen a word: 1 selected, 2 deleted (see cloud::marks).
@group(1) @binding(3) var<storage, read> point_marks: array<u32>;

struct POut {
    @builtin(position) clip: vec4<f32>,
    @location(0) corner: vec2<f32>,
    @location(1) color: vec3<f32>,
    @location(2) normal: vec3<f32>,
    @location(3) @interpolate(flat) lit: u32,
};

fn oct_decode(e: u32) -> vec3<f32> {
    let f = unpack2x16snorm(e);
    var n = vec3<f32>(f, 1.0 - abs(f.x) - abs(f.y));
    let t = max(-n.z, 0.0);
    n.x += select(t, -t, n.x >= 0.0);
    n.y += select(t, -t, n.y >= 0.0);
    return normalize(n);
}

// Blue, cyan, green, yellow, red from 0 to 1.
fn height_ramp(t: f32) -> vec3<f32> {
    let stops = array<vec3<f32>, 5>(vec3<f32>(0.16, 0.32, 0.86), vec3<f32>(0.12, 0.74, 0.84), vec3<f32>(0.32, 0.78, 0.32),
                                    vec3<f32>(0.95, 0.84, 0.22), vec3<f32>(0.90, 0.26, 0.16));
    let x = clamp(t, 0.0, 1.0) * 4.0;
    let i = min(u32(x), 3u);
    return mix(stops[i], stops[i + 1u], x - f32(i));
}

// A scan point's colour: by the display's mode, tinted when its scan or the point is selected.
fn scan_color(p: CPoint, pos: vec4<f32>, n: vec3<f32>, mark: u32) -> vec3<f32> {
    var color = cu.color.rgb;
    switch cu.flags.z {
        case 0u: { color = select(cu.color.rgb, unpack4x8unorm(p.color).rgb, cu.flags.x != 0u); }
        case 2u: { color = height_ramp((dot(cu.zrow, pos) - cu.ramp.x) / max(cu.ramp.y - cu.ramp.x, 1e-6)); }
        // Fitted normals face either way: their direction, not their sense.
        case 3u: { color = abs(normalize(n)) * 0.8 + 0.15; }
        default: {}
    }
    if (cu.flags.y != 0u) {
        color = mix(color, vec3<f32>(0.35, 0.85, 0.45), 0.35);
    }
    if ((mark & 1u) != 0u) {
        color = vec3<f32>(1.0, 0.55, 0.08);
    }
    return color;
}

@vertex
fn vs_point(@builtin(vertex_index) vi: u32, @builtin(instance_index) chunk: u32) -> POut {
    var corners = array<vec2<f32>, 6>(vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
                                      vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0));
    let i = vi / 6u;
    let p = cloud_points[i];
    let c = corners[vi % 6u];
    var o: POut;
    let mark = (point_marks[i / 16u] >> ((i % 16u) * 2u)) & 3u;
    if ((mark & 2u) != 0u) {
        o.clip = vec4<f32>(0.0, 0.0, -1.0, 1.0); // deleted: outside the view
        return o;
    }
    let pos = vec4<f32>(p.x, p.y, p.z, 1.0);
    let clip = cu.mvp * pos;
    // `size` pixels across: half of it in NDC units is size / viewport.
    o.clip = vec4<f32>(clip.xy + c * chunk_sizes[chunk] * cu.ramp.z / u.view.xy * clip.w, clip.zw);
    o.corner = c;
    let n = mat3x3<f32>(cu.normal[0].xyz, cu.normal[1].xyz, cu.normal[2].xyz) * oct_decode(p.normal);
    o.color = scan_color(p, pos, n, mark);
    o.normal = n;
    o.lit = cu.flags.w;
    return o;
}

@fragment
fn fs_point(v: POut) -> @location(0) vec4<f32> {
    if (dot(v.corner, v.corner) > 1.0) {
        discard;
    }
    if (v.lit == 0u) {
        return vec4<f32>(v.color, 1.0);
    }
    var n = select(vec3<f32>(0.0, 0.0, 1.0), normalize(v.normal), dot(v.normal, v.normal) > 1e-20);
    let to_eye = -u.light.xyz;
    // A fitted normal may face either way.
    n = select(n, -n, dot(n, to_eye) < 0.0);
    return vec4<f32>(shade(v.color, n, to_eye), 1.0);
}

// A scanned mesh: its triangles, indexed into its scan's points (one buffer group holds them all).
struct MOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec3<f32>,
    @location(1) normal: vec3<f32>,
    // 1 at a deleted corner: a triangle touching one is dropped.
    @location(2) gone: f32,
    @location(3) @interpolate(flat) lit: u32,
};

@vertex
fn vs_mesh(@builtin(vertex_index) i: u32) -> MOut {
    let p = cloud_points[i];
    let mark = (point_marks[i / 16u] >> ((i % 16u) * 2u)) & 3u;
    let pos = vec4<f32>(p.x, p.y, p.z, 1.0);
    var o: MOut;
    o.clip = cu.mvp * pos;
    let n = mat3x3<f32>(cu.normal[0].xyz, cu.normal[1].xyz, cu.normal[2].xyz) * oct_decode(p.normal);
    o.color = scan_color(p, pos, n, mark);
    o.normal = n;
    o.gone = select(0.0, 1.0, (mark & 2u) != 0u);
    o.lit = cu.flags.w;
    return o;
}

// A mesh with deleted corners: their triangles go. A fragment shader that may discard keeps the
// GPU from rejecting hidden fragments early, so a mesh with none deleted uses fs_mesh_whole.
@fragment
fn fs_mesh(v: MOut) -> @location(0) vec4<f32> {
    if (v.gone > 0.0) {
        discard;
    }
    return mesh_color(v);
}

@fragment
fn fs_mesh_whole(v: MOut) -> @location(0) vec4<f32> {
    return mesh_color(v);
}

fn mesh_color(v: MOut) -> vec4<f32> {
    if (v.lit == 0u) {
        return vec4<f32>(v.color, 1.0);
    }
    var n = select(vec3<f32>(0.0, 0.0, 1.0), normalize(v.normal), dot(v.normal, v.normal) > 1e-20);
    let to_eye = -u.light.xyz;
    n = select(n, -n, dot(n, to_eye) < 0.0);
    return vec4<f32>(shade(v.color, n, to_eye), 1.0);
}
"#;

/// Ambient occlusion for the studio light, from the normal pass: how much of the hemisphere
/// over each pixel's surface nearby geometry hides, then blurred along x and y where the depth
/// is alike, so it does not bleed across silhouettes.
const POST_SHADER: &str = r#"
struct P {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    forward: vec4<f32>,     // xyz: direction the camera looks in
    eye: vec4<f32>,         // xyz: the camera's position, w: 1 in perspective, 0 orthographic
    size: vec4<f32>,        // x, y: the view in pixels, z: the occlusion radius in pixels, w: its strength
};
@group(0) @binding(0) var<uniform> p: P;
@group(1) @binding(0) var depth: texture_depth_2d;
// The normals for the occlusion pass, the occlusion to blur for the blur passes.
@group(1) @binding(1) var src: texture_2d<f32>;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var corners = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(corners[i], 0.0, 1.0);
}

// The document point seen at a pixel (its centre) at a depth.
fn world_at(px: vec2<f32>, d: f32) -> vec3<f32> {
    let ndc = vec4<f32>(px.x / p.size.x * 2.0 - 1.0, 1.0 - px.y / p.size.y * 2.0, d, 1.0);
    let w = p.inv_view_proj * ndc;
    return w.xyz / w.w;
}

fn to_eye(world: vec3<f32>) -> vec3<f32> {
    return select(-p.forward.xyz, normalize(p.eye.xyz - world), p.eye.w > 0.5);
}

const SAMPLES: u32 = 16u;

@fragment
fn fs_occlusion(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let px = vec2<i32>(frag.xy);
    let d = textureLoad(depth, px, 0);
    if (d >= 1.0) {
        return vec4<f32>(1.0);
    }
    let pos = world_at(frag.xy, d);
    let n = normalize(textureLoad(src, px, 0).xyz);
    // The radius is a number of pixels: the same look at every zoom.
    let radius = length(world_at(frag.xy + vec2<f32>(1.0, 0.0), d) - pos) * p.size.z;
    let a = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.x) > 0.9);
    let t = normalize(cross(n, a));
    let b = cross(n, t);
    // Turned per pixel by interleaved gradient noise: the banding of few samples becomes a
    // fine pattern, which the blur takes out.
    let noise = fract(52.9829189 * fract(dot(frag.xy, vec2<f32>(0.06711056, 0.00583715))));
    let eye = to_eye(pos);
    var occ = 0.0;
    for (var i = 0u; i < SAMPLES; i++) {
        let k = (f32(i) + 0.5) / f32(SAMPLES);
        let phi = f32(i) * 2.39996323 + noise * 6.2831853;
        let dir = (t * cos(phi) + b * sin(phi)) * sqrt(k) + n * sqrt(1.0 - k);
        let s = pos + dir * radius * mix(0.15, 1.0, fract(k * 7.0 + noise));
        let c = p.view_proj * vec4<f32>(s, 1.0);
        let ndc = c.xy / c.w;
        let spx = vec2<f32>((ndc.x * 0.5 + 0.5) * p.size.x, (0.5 - ndc.y * 0.5) * p.size.y);
        if (c.w <= 0.0 || any(spx < vec2<f32>(0.0)) || any(spx >= p.size.xy)) {
            continue;
        }
        let sd = textureLoad(depth, vec2<i32>(spx), 0);
        if (sd >= 1.0) {
            continue;
        }
        let q = world_at(floor(spx) + 0.5, sd);
        // The surface there is nearer the eye than the sample: the sample is inside something.
        // Occluders farther than the radius from the point count less.
        let range = clamp(radius / max(length(q - pos), 1e-6), 0.0, 1.0);
        occ += select(0.0, range, dot(q - s, eye) > radius * 0.03);
    }
    return vec4<f32>(clamp(1.0 - occ / f32(SAMPLES) * p.size.w, 0.0, 1.0));
}

fn blur(frag: vec2<f32>, axis: vec2<i32>) -> vec4<f32> {
    let px = vec2<i32>(frag);
    let d0 = textureLoad(depth, px, 0);
    if (d0 >= 1.0) {
        return vec4<f32>(1.0);
    }
    let p0 = world_at(frag, d0);
    let eye = to_eye(p0);
    let pixel = length(world_at(frag + vec2<f32>(1.0, 0.0), d0) - p0);
    let last = vec2<i32>(p.size.xy) - vec2<i32>(1);
    var sum = 0.0;
    var weights = 0.0;
    for (var i = -4; i <= 4; i++) {
        let q = clamp(px + axis * i, vec2<i32>(0), last);
        let d = textureLoad(depth, q, 0);
        if (d >= 1.0) {
            continue;
        }
        // Depth unlike the centre's: another surface, left out.
        let step = abs(dot(world_at(vec2<f32>(q) + 0.5, d) - p0, eye)) / (pixel * 4.0 + 1e-6);
        let w = exp(-f32(i * i) / 8.0) * max(0.0, 1.0 - step);
        sum += textureLoad(src, q, 0).r * w;
        weights += w;
    }
    return vec4<f32>(select(textureLoad(src, px, 0).r, sum / weights, weights > 1e-4));
}

@fragment
fn fs_blur_x(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    return blur(frag.xy, vec2<i32>(1, 0));
}

@fragment
fn fs_blur_y(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    return blur(frag.xy, vec2<i32>(0, 1));
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    light: [f32; 4],
    sel: [u32; 4],
    view: [f32; 4],
    opts: [u32; 4],
    grid: [f32; 4],
    bg: [f32; 4],
    eye: [f32; 4],
    shadow_proj: [[f32; 4]; 4],
    key: [f32; 4],
    floor: [f32; 4],
}

/// `P` in the ambient occlusion shader.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PostUniforms {
    view_proj: [[f32; 4]; 4],
    inv_view_proj: [[f32; 4]; 4],
    forward: [f32; 4],
    eye: [f32; 4],
    size: [f32; 4],
}

/// Toward the studio's key light, in document coordinates: from above, in front and to the right,
/// where the shaded view has always had its key light.
const KEY_DIR: Vec3 = Vec3::new(0.35, -0.45, 0.82);
/// Side of the key light's shadow map in texels, at most; the GPU's limit if lower.
const SHADOW_SIZE: u32 = 4096;
const SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const NORMAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const OCCLUSION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
/// Ambient occlusion reaches this many pixels from a point, at this strength.
const OCCLUSION_RADIUS_PX: f32 = 22.0;
const OCCLUSION_STRENGTH: f32 = 1.25;

/// The square ground grid on z = 0 around the origin, sized to the scene: steps of 1, 2, 2.5 or
/// 5 times a power of ten (25, 50, 75 … mm for a part a few hundred millimetres across), ten
/// to twenty major cells, five minor ones in each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroundGrid {
    /// Half the side of the square, a whole number of major steps.
    pub half: f32,
    pub major: f32,
    pub minor: f32,
}

impl GroundGrid {
    /// For a scene with these bounds (document coordinates).
    pub fn around(lo: Vec3, hi: Vec3) -> GroundGrid {
        let reach = [lo.x, hi.x, lo.y, hi.y].iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1.0) * 1.15;
        let major = nice_step(2.0 * reach / 14.0);
        GroundGrid { half: (reach / major).ceil().max(2.0) * major, major, minor: major / 5.0 }
    }

    /// The same square with finer lines as the view zooms in: a major cell of about 90 pixels,
    /// never coarser than the scene's own step. `px_per_mm` is the view's scale at its centre.
    pub fn for_scale(self, px_per_mm: f32) -> GroundGrid {
        if !(px_per_mm > 0.0) {
            return self;
        }
        let major = nice_step(90.0 / px_per_mm).min(self.major).max(self.major * 1e-4);
        GroundGrid { major, minor: major / 5.0, ..self }
    }
}

/// The step of 1, 2, 2.5 or 5 times a power of ten nearest to `raw`.
fn nice_step(raw: f32) -> f32 {
    let raw = raw.max(1e-6);
    let base = 10f32.powf(raw.log10().floor());
    [1.0f32, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|m| m * base)
        .min_by(|a, b| (a.ln() - raw.ln()).abs().total_cmp(&(b.ln() - raw.ln()).abs()))
        .unwrap_or(base)
}

/// Per-instance vertex data, `Inst` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuInstance {
    model: [[f32; 4]; 4],
    normal: [[f32; 3]; 3],
    /// 1-based instance id, the faces of the instances before it, the palette colour (RGBA8,
    /// 0 when the object has colours of its own), 1 when the selection lights it (set each frame).
    ids: [u32; 4],
    /// The appearance's specular colour and shininess (RGBA8), 0 for FreeCAD's default finish.
    finish: u32,
}

/// A corner of a glyph of the grid's scale: a point on the ground, where it is in egui's font
/// atlas (0 to 1) and egui's colour; three per triangle.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq)]
pub struct LabelVertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub color: [u8; 4],
}

/// How an instance's triangles are drawn; also the order of the draws.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Sides {
    /// Open shells, faces that may face either way: no culling.
    Both,
    /// Closed solids, outward and counter-clockwise: back faces culled.
    Front,
    /// The same, placed by a mirroring matrix, which makes them clockwise.
    FrontMirrored,
}

struct Targets {
    size: (u32, u32),
    /// Single-sample: what egui shows and `read_color` copies.
    color_tex: wgpu::Texture,
    color_view: wgpu::TextureView,
    /// Multisampled colour, resolved into `color_view`; `None` without MSAA.
    msaa_view: Option<wgpu::TextureView>,
    depth_view: wgpu::TextureView,
    id_tex: wgpu::Texture,
    id_view: wgpu::TextureView,
    id_depth_view: wgpu::TextureView,
    /// The studio light's normal pass, single-sample: normals and depth.
    normal_view: wgpu::TextureView,
    normal_depth_view: wgpu::TextureView,
    /// Ambient occlusion as computed, blurred along x, then along y (what the faces read).
    occlusion_views: [wgpu::TextureView; 3],
    /// Group 1 of the occlusion pass and of the two blur passes.
    post_binds: [wgpu::BindGroup; 3],
    /// Group 2 of the lit draws: the shadow map, its sampler, the blurred occlusion.
    light_bind: wgpu::BindGroup,
}

/// What the studio light draws with besides the view's own pipelines.
struct Studio {
    /// Indexed by `Sides`, like the faces.
    normal_pipelines: [wgpu::RenderPipeline; 3],
    floor_pipeline: wgpu::RenderPipeline,
    floor_normal_pipeline: wgpu::RenderPipeline,
    shadow_pipeline: wgpu::RenderPipeline,
    shadow_view: wgpu::TextureView,
    shadow_sampler: wgpu::Sampler,
    shadow_size: u32,
    light_layout: wgpu::BindGroupLayout,
    /// Occlusion, blur along x, blur along y.
    post_pipelines: [wgpu::RenderPipeline; 3],
    post_texture_layout: wgpu::BindGroupLayout,
    post_ubuf: wgpu::Buffer,
    post_bind: wgpu::BindGroup,
}

/// Where the key light's shadow map and the floor lie for the meshes that are here.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StudioLight {
    /// Document coordinates to the shadow map's clip space.
    shadow_proj: Mat4,
    /// One texel of the map, in mm.
    texel: f32,
    /// Centre x, y, height and radius of the floor: under the scene, as far out as its shadows.
    /// Its height is the grid's, z = 0, or the scene's bottom when that is lower.
    floor: [f32; 4],
}

impl StudioLight {
    /// For a scene within `lo`..`hi`, lit from `key` (toward the light), on a map `size` texels
    /// across. The map covers the scene and where its shadows fall on the floor.
    ///
    /// The floor is the ground grid's plane, z = 0, so a part above it casts its shadow on the
    /// grid; a part reaching below it stands on a floor at its own bottom instead.
    fn around(lo: Vec3, hi: Vec3, key: Vec3, size: u32) -> StudioLight {
        let key = key.normalize();
        let floor_z = lo.z.min(0.0);
        let corners: Vec<Vec3> = (0..8)
            .map(|i| Vec3::new(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z }))
            .collect();
        // Each corner's shadow on the floor, along the light.
        let on_floor: Vec<Vec3> = corners.iter().map(|&c| c - key * ((c.z - floor_z) / key.z.max(0.05))).collect();
        let centre = (lo + hi) * 0.5;
        let mut radius = corners.iter().chain(&on_floor).map(|p| (p.truncate() - centre.truncate()).length()).fold(0.0f32, f32::max);
        radius = (radius * 1.3).max((hi - lo).length() * 0.5).max(1e-3);
        let up = if key.z.abs() > 0.99 { Vec3::Y } else { Vec3::Z };
        let reach = (hi - lo).length() + radius;
        let view = look_at_rh(centre + key * reach, centre, up);
        // The floor's disc as well as the scene, so a shadow is never cut at the map's edge.
        let disc = (0..16).map(|k| {
            let a = k as f32 / 16.0 * std::f32::consts::TAU;
            Vec3::new(centre.x + radius * a.cos(), centre.y + radius * a.sin(), floor_z)
        });
        let (mut a, mut b) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for p in corners.iter().copied().chain(disc) {
            let q = view.transform_point3(p);
            a = a.min(q);
            b = b.max(q);
        }
        let pad = (b - a).max_element() * 0.01 + 1e-3;
        // Looking down -z: the nearest point has the largest z.
        let proj = orthographic_rh(a.x - pad, b.x + pad, a.y - pad, b.y + pad, -b.z - pad, -a.z + pad);
        let texel = ((b.x - a.x).max(b.y - a.y) + 2.0 * pad) / size.max(1) as f32;
        StudioLight { shadow_proj: proj * view, texel, floor: [centre.x, centre.y, floor_z, radius] }
    }
}

/// One batch of meshes on the GPU: their vertices, indices and edge points, and the bindings
/// that point the shader at those edge points.
struct Chunk {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    ebuf: wgpu::Buffer,
    bind: wgpu::BindGroup,
}

/// Where a mesh sits in its chunk.
struct GpuMesh {
    base_vertex: i32,
    indices: Range<u32>,
    edges: Range<u32>,
}

/// An instance whose mesh is here, as culling sees it.
struct Item {
    lo: Vec3,
    hi: Vec3,
    mesh: u32,
    chunk: u32,
    sides: Sides,
    gpu: GpuInstance,
}

/// An instance still waiting for its mesh: its box.
struct BoxItem {
    lo: Vec3,
    hi: Vec3,
    gpu: GpuInstance,
}

/// Visible instances of one mesh, next to each other in the instance buffer.
struct Run {
    chunk: u32,
    mesh: u32,
    sides: Sides,
    instances: Range<u32>,
}

struct GpuScene {
    chunks: Vec<Chunk>,
    /// By the worker's mesh index; `None` until the mesh arrives.
    meshes: Vec<Option<GpuMesh>>,
    /// One RGBA8 per global face, written as faces get numbered.
    colors: wgpu::Buffer,
    color_capacity: usize,
    colors_written: usize,
    /// For the boxes, which read no edges.
    no_edges: wgpu::Buffer,
    box_bind: wgpu::BindGroup,
    inst_buf: wgpu::Buffer,
    /// Sorted by how they are drawn, then by chunk and mesh, so runs are long.
    items: Vec<Item>,
    /// By instance; `None` once its mesh is here (or will never come).
    boxes: Vec<Option<BoxItem>>,
    visible: Vec<GpuInstance>,
    runs: Vec<Run>,
    /// The visible boxes, in the instance buffer after the runs.
    box_range: Range<u32>,
    /// Every instance whose mesh is here, in view or not, for the shadow map; runs by mesh.
    shadow_inst_buf: Option<wgpu::Buffer>,
    shadow_runs: Vec<Run>,
    /// Meshes arrived since the shadow map was drawn.
    shadow_dirty: bool,
    /// `None` until a mesh is here.
    light: Option<StudioLight>,
}

/// What the last `set_scene` and `render` cost.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub gpu_bytes: u64,
    pub upload_ms: f64,
    pub drawn_instances: u32,
    pub drawn_triangles: u64,
    pub drawn_points: u64,
    /// Triangles of scanned meshes drawn.
    pub drawn_scan_triangles: u64,
}

/// Points drawn per frame at most, over all scans; `VIBECAD_POINT_BUDGET` sets another.
const POINT_BUDGET: u64 = 12_000_000;
/// About one point per this many pixels across, where a chunk has enough points.
const POINT_SPACING: f32 = 1.2;
/// The smallest disc, in pixels.
const POINT_MIN_SIZE: f32 = 2.0;
/// Bytes of one buffer of scan points at most: one is uploaded per frame.
const POINT_GROUP_BYTES: u64 = 128 << 20;
/// Points without colours of their own: a light grey with a little blue, as scans are shown.
const SCAN_COLOR: [f32; 4] = [0.74, 0.76, 0.80, 1.0];

/// `CloudU` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CloudUniforms {
    mvp: [[f32; 4]; 4],
    normal: [[f32; 4]; 4],
    color: [f32; 4],
    flags: [u32; 4],
    ramp: [f32; 4],
    zrow: [f32; 4],
}

/// How points take their colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum ScanColor {
    /// The file's colours, else one colour.
    #[default]
    File,
    Single,
    /// A ramp from the lowest point of the scan to its highest.
    Height,
    /// The normal's direction: faces turned alike look alike.
    Normal,
}

impl ScanColor {
    pub const ALL: [ScanColor; 4] = [ScanColor::File, ScanColor::Single, ScanColor::Height, ScanColor::Normal];

    pub fn name(self) -> &'static str {
        match self {
            ScanColor::File => "File colours",
            ScanColor::Single => "One colour",
            ScanColor::Height => "Height",
            ScanColor::Normal => "Normal",
        }
    }
}

/// How scans are drawn: for all of them, kept with the settings.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ScanDisplay {
    pub color: ScanColor,
    /// Lit as a surface by their normals, or flat.
    pub lit: bool,
    /// The points' width, times.
    pub size: f32,
    /// Scanned meshes as their triangles; off, as their points.
    pub surface: bool,
}

impl Default for ScanDisplay {
    fn default() -> Self {
        ScanDisplay { color: ScanColor::File, lit: true, size: 1.0, surface: true }
    }
}

/// A scan to draw this frame.
pub struct CloudDraw {
    /// As given to `add_cloud`.
    pub key: u64,
    /// Scan coordinates (around the scan's origin) to document coordinates.
    pub model: DMat4,
    pub selected: bool,
    /// The scan's lowest and highest point, in document z: the height ramp's ends.
    pub heights: (f32, f32),
}

/// Points of consecutive chunks in one storage buffer.
struct CloudGroup {
    bind: wgpu::BindGroup,
    _points: wgpu::Buffer,
    /// Its points' marks, `marks[first..]` of the scan's.
    marks: wgpu::Buffer,
    first: usize,
}

struct GpuChunk {
    group: u32,
    /// The chunk's first point in its group's buffer.
    start: u32,
    count: u32,
    lo: Vec3,
    hi: Vec3,
}

struct GpuCloud {
    /// Until every group is uploaded.
    source: Option<Arc<Cloud>>,
    has_color: bool,
    groups: Vec<CloudGroup>,
    chunks: Vec<GpuChunk>,
    /// Points per group (a whole number of chunks).
    group_points: usize,
    uniform: wgpu::Buffer,
    sizes: wgpu::Buffer,
    sizes_cpu: Vec<f32>,
    /// This frame: (group, chunk, points to draw).
    draws: Vec<(u32, u32, u32)>,
    /// The marks of all its points, two bits each (see cloud::marks).
    marks: Vec<u32>,
    /// Some point is deleted.
    deleted: bool,
    /// A scanned mesh, when all its points fit one buffer group.
    mesh: Option<ScanMesh>,
}

/// A scanned mesh on the GPU: its triangles' corners, indices into the scan's points.
struct ScanMesh {
    /// Uploaded with the points.
    index: Option<wgpu::Buffer>,
    /// (first triangle, triangles, box) per chunk of `cloud::TRI_CHUNK`.
    chunks: Vec<(u32, u32, Vec3, Vec3)>,
    /// This frame: ranges of indices to draw, neighbouring chunks in view joined.
    draws: Vec<Range<u32>>,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    egui_renderer: Arc<egui::epaint::mutex::RwLock<egui_wgpu::Renderer>>,
    /// Indexed by `Sides`.
    face_pipelines: [wgpu::RenderPipeline; 3],
    /// The same culling, writing face ids.
    id_pipelines: [wgpu::RenderPipeline; 3],
    edge_pipeline: wgpu::RenderPipeline,
    box_pipeline: wgpu::RenderPipeline,
    point_pipeline: wgpu::RenderPipeline,
    /// Scanned meshes: with deleted corners, and whole.
    mesh_pipelines: [wgpu::RenderPipeline; 2],
    cloud_layout: wgpu::BindGroupLayout,
    /// Group 0 for draws that use the uniforms only (background, grid, scans).
    base_bind: wgpu::BindGroup,
    clouds: HashMap<u64, GpuCloud>,
    background_pipeline: wgpu::RenderPipeline,
    grid_pipeline: wgpu::RenderPipeline,
    label_pipeline: wgpu::RenderPipeline,
    /// Group 3 of `label_pipeline`: egui's font atlas and a sampler.
    label_layout: wgpu::BindGroupLayout,
    label_sampler: wgpu::Sampler,
    /// The scale's triangles, grown when a frame has more.
    label_buf: Option<wgpu::Buffer>,
    studio: Studio,
    /// A unit cube, `[0, 1]³`, for the boxes.
    cube: wgpu::Buffer,
    /// Samples per pixel of the colour pass: `MSAA`, or 1 where the GPU lacks it.
    pub samples: u32,
    bind_layout: wgpu::BindGroupLayout,
    ubuf: wgpu::Buffer,
    targets: Option<Targets>,
    pub texture_id: Option<egui::TextureId>,
    scene: Option<GpuScene>,
    pick_buf: wgpu::Buffer,
    /// Bumped by `set_scene`; picking only trusts a frame drawn from the current scene.
    scene_gen: u64,
    drawn_gen: Option<u64>,
    pub stats: Stats,
    /// Why this GPU cannot draw the view (OpenGL ES-level backends lack what instancing needs).
    unsupported: Option<String>,
}

pub struct Frame {
    pub view_proj: Mat4,
    pub forward: glam::Vec3,
    pub selected_face: u32,
    /// The instances the selection lights, sorted (1-based ids).
    pub selected_instances: Vec<u32>,
    pub show_edges: bool,
    /// In pixels.
    pub edge_width: f32,
    /// Colour objects that have only FreeCAD's default grey from `PALETTE`.
    pub palette: bool,
    /// The colour at the bottom of the view; the top is near white.
    pub background: [f64; 3],
    pub grid: Option<GroundGrid>,
    /// The grid's scale, drawn with it.
    pub labels: Vec<LabelVertex>,
    pub clouds: Vec<CloudDraw>,
    pub scan_display: ScanDisplay,
    /// Shadows, ambient occlusion and materials; off, the plain shading.
    pub studio: bool,
    /// White lines on blue paper: no studio light, every edge drawn.
    pub blueprint: bool,
    /// The camera's position, and whether the view is orthographic.
    pub eye: Vec3,
    pub ortho: bool,
}

impl Renderer {
    pub fn new(rs: &egui_wgpu::RenderState) -> Self {
        let device = rs.device.clone();
        let need = wgpu::DownlevelFlags::VERTEX_STORAGE | wgpu::DownlevelFlags::BASE_VERTEX;
        let have = rs.adapter.get_downlevel_capabilities().flags;
        let unsupported = (!have.contains(need) || device.limits().max_storage_buffers_per_shader_stage < 2).then(|| {
            format!("this GPU backend ({:?}) cannot read storage buffers in vertex shaders; the 3D view needs Vulkan, DX12 or Metal", rs.adapter.get_info().backend)
        });
        // wgpu's default handler panics; a failed draw should not take the window down.
        device.on_uncaptured_error(Arc::new(|e| eprintln!("wgpu error: {e}")));
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vibecad shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let storage = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vibecad bindings"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                storage(1),
                storage(2),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vibecad layout"),
            bind_group_layouts: &[Some(&bind_layout)],
            immediate_size: 0,
        });
        // The studio light's group 2: the shadow map, its comparison sampler, the occlusion.
        let fragment_texture = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let unfiltered = wgpu::TextureSampleType::Float { filterable: false };
        let light_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vibecad studio light"),
            entries: &[
                fragment_texture(0, wgpu::TextureSampleType::Depth),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                fragment_texture(2, unfiltered),
            ],
        });
        // Group 1 is the scans'; the lit draws leave it empty.
        let lit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vibecad lit layout"),
            bind_group_layouts: &[Some(&bind_layout), None, Some(&light_layout)],
            immediate_size: 0,
        });
        let samples = msaa_samples(rs);
        let vertex_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Uint32];
        let inst_attrs = wgpu::vertex_attr_array![
            3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4,
            7 => Float32x3, 8 => Float32x3, 9 => Float32x3, 10 => Uint32x4, 11 => Uint32
        ];
        let instance_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<GpuInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &inst_attrs,
        };
        let face_buffers = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &vertex_attrs,
            }),
            Some(instance_layout.clone()),
        ];
        // Edge points come from a storage buffer; slot 0 stays empty so instances keep slot 1.
        let edge_buffers = [None, Some(instance_layout.clone())];
        let box_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];
        let box_buffers = [
            Some(wgpu::VertexBufferLayout { array_stride: 24, step_mode: wgpu::VertexStepMode::Vertex, attributes: &box_attrs }),
            Some(instance_layout),
        ];
        let color_target = [Some(wgpu::ColorTargetState { format: COLOR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })];
        let edge_target = [Some(wgpu::ColorTargetState {
            format: COLOR_FORMAT,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let id_target = [Some(wgpu::ColorTargetState { format: ID_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })];
        let pipeline = |d: PipelineDesc| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(d.label),
                layout: Some(d.layout),
                vertex: wgpu::VertexState { module: &module, entry_point: Some(d.vs), compilation_options: Default::default(), buffers: d.buffers },
                primitive: d.primitive,
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(d.depth_write),
                    depth_compare: Some(d.compare),
                    stencil: Default::default(),
                    bias: d.bias,
                }),
                multisample: wgpu::MultisampleState { count: d.samples, ..Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(d.fs),
                    compilation_options: Default::default(),
                    targets: d.targets,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let sides = [(None, wgpu::FrontFace::Ccw), (Some(wgpu::Face::Back), wgpu::FrontFace::Ccw), (Some(wgpu::Face::Back), wgpu::FrontFace::Cw)];
        let triangles = |(cull_mode, front_face)| wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode,
            front_face,
            ..Default::default()
        };
        // Faces are pushed back a little so the edges on them win the depth test. Edges come from
        // the triangles themselves, so a small push does: a bigger slope term grows with the size
        // of a pixel and, zoomed out, lets edges behind thin walls show through. The id pass uses
        // the same bias, so nearly coincident faces sort there as they do on screen.
        let face_bias = wgpu::DepthBiasState { constant: 1, slope_scale: 1.0, clamp: 0.0 };
        let face_pipelines = std::array::from_fn(|k| {
            let (label, s) = (["faces, both sides", "faces, front", "faces, front, mirrored"][k], sides[k]);
            pipeline(PipelineDesc {
                label,
                layout: &lit_layout,
                vs: "vs_face",
                fs: "fs_face",
                buffers: &face_buffers,
                targets: &color_target,
                primitive: triangles(s),
                bias: face_bias,
                compare: wgpu::CompareFunction::Less,
                depth_write: true,
                samples,
            })
        });
        let id_pipelines = std::array::from_fn(|k| {
            let (label, s) = (["ids, both sides", "ids, front", "ids, front, mirrored"][k], sides[k]);
            pipeline(PipelineDesc {
                label,
                layout: &layout,
                vs: "vs_face",
                fs: "fs_id",
                buffers: &face_buffers,
                targets: &id_target,
                primitive: triangles(s),
                bias: face_bias,
                compare: wgpu::CompareFunction::Less,
                depth_write: true,
                samples: 1,
            })
        });
        // Edges blend and do not write depth, so the soft rim of one never cuts another.
        let edge_pipeline = pipeline(PipelineDesc {
            layout: &layout,
            label: "edges",
            vs: "vs_edge",
            fs: "fs_edge",
            buffers: &edge_buffers,
            targets: &edge_target,
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            bias: Default::default(),
            compare: wgpu::CompareFunction::LessEqual,
            depth_write: false,
            samples,
        });
        // Boxes blend over what is already drawn and write no depth, so the meshes that arrived
        // stay solid and a box never hides another.
        let box_pipeline = pipeline(PipelineDesc {
            layout: &layout,
            label: "boxes",
            vs: "vs_box",
            fs: "fs_box",
            buffers: &box_buffers,
            targets: &edge_target,
            // One layer per box: the far sides would double the tint and blur the shapes.
            primitive: triangles((Some(wgpu::Face::Back), wgpu::FrontFace::Ccw)),
            bias: Default::default(),
            compare: wgpu::CompareFunction::Less,
            depth_write: false,
            samples,
        });
        // Background and grid read no vertex buffers: their corners come from the vertex index.
        let background_pipeline = pipeline(PipelineDesc {
            layout: &layout,
            label: "background",
            vs: "vs_bg",
            fs: "fs_bg",
            buffers: &[],
            targets: &color_target,
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            bias: Default::default(),
            compare: wgpu::CompareFunction::Always,
            depth_write: false,
            samples,
        });
        // The grid blends over the faces and writes no depth; pushed back further than the faces,
        // a face lying on z = 0 (the bottom of a part) covers it instead of flickering with it.
        let grid_pipeline = pipeline(PipelineDesc {
            layout: &layout,
            label: "ground grid",
            vs: "vs_grid",
            fs: "fs_grid",
            buffers: &[],
            targets: &edge_target,
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            bias: wgpu::DepthBiasState { constant: 8, slope_scale: 3.0, clamp: 0.0 },
            compare: wgpu::CompareFunction::Less,
            depth_write: false,
            samples,
        });
        // The scale lies on the grid's plane and is pushed back the same way.
        let label_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vibecad scale atlas"),
            entries: &[
                fragment_texture(0, wgpu::TextureSampleType::Float { filterable: true }),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let label_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Unorm8x4];
        let label_pipeline = pipeline(PipelineDesc {
            layout: &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("vibecad scale layout"),
                bind_group_layouts: &[Some(&bind_layout), None, None, Some(&label_layout)],
                immediate_size: 0,
            }),
            label: "ground grid scale",
            vs: "vs_label",
            fs: "fs_label",
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<LabelVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &label_attrs,
            })],
            targets: &edge_target,
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            bias: wgpu::DepthBiasState { constant: 8, slope_scale: 3.0, clamp: 0.0 },
            compare: wgpu::CompareFunction::Less,
            depth_write: false,
            samples,
        });
        let label_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vibecad scale sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        // The studio light. Its floor blends its shadows over the background like the grid, and
        // lies under the faces the same way.
        let floor_pipeline = pipeline(PipelineDesc {
            layout: &lit_layout,
            label: "studio floor",
            vs: "vs_floor",
            fs: "fs_floor",
            buffers: &[],
            targets: &edge_target,
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            bias: wgpu::DepthBiasState { constant: 8, slope_scale: 3.0, clamp: 0.0 },
            compare: wgpu::CompareFunction::Less,
            depth_write: false,
            samples,
        });
        // The normal pass: single-sample, the faces' normals and their depth, which the
        // occlusion reads; the floor in it too, so the parts darken the floor they stand on.
        let normal_target = [Some(wgpu::ColorTargetState { format: NORMAL_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })];
        let normal_pipelines = std::array::from_fn(|k| {
            let (label, s) = (["normals, both sides", "normals, front", "normals, front, mirrored"][k], sides[k]);
            pipeline(PipelineDesc {
                label,
                layout: &layout,
                vs: "vs_face",
                fs: "fs_normal",
                buffers: &face_buffers,
                targets: &normal_target,
                primitive: triangles(s),
                bias: face_bias,
                compare: wgpu::CompareFunction::Less,
                depth_write: true,
                samples: 1,
            })
        });
        let floor_normal_pipeline = pipeline(PipelineDesc {
            layout: &layout,
            label: "studio floor normals",
            vs: "vs_floor",
            fs: "fs_floor_normal",
            buffers: &[],
            targets: &normal_target,
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            bias: wgpu::DepthBiasState { constant: 8, slope_scale: 3.0, clamp: 0.0 },
            compare: wgpu::CompareFunction::Less,
            depth_write: true,
            samples: 1,
        });
        // The key light's shadow map: depth only, both sides of every face, pushed back by the
        // slope so lit faces do not shadow themselves.
        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow map"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_shadow"), compilation_options: Default::default(), buffers: &face_buffers },
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: SHADOW_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.5, clamp: 0.0 },
            }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });
        let shadow_size = SHADOW_SIZE.min(device.limits().max_texture_dimension_2d);
        let shadow_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("vibecad shadow map"),
                size: wgpu::Extent3d { width: shadow_size, height: shadow_size, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SHADOW_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        // Linear filtering compares four texels at once: softer edges for the same taps.
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vibecad shadow sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        // Ambient occlusion: its own shader, uniforms and textures.
        let post_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vibecad occlusion shader"),
            source: wgpu::ShaderSource::Wgsl(POST_SHADER.into()),
        });
        let post_uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vibecad occlusion uniforms"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        let post_texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vibecad occlusion textures"),
            entries: &[fragment_texture(0, wgpu::TextureSampleType::Depth), fragment_texture(1, unfiltered)],
        });
        let post_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vibecad occlusion layout"),
            bind_group_layouts: &[Some(&post_uniform_layout), Some(&post_texture_layout)],
            immediate_size: 0,
        });
        let post_pipeline = |label, fs| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&post_layout),
                vertex: wgpu::VertexState { module: &post_module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
                primitive: triangles((None, wgpu::FrontFace::Ccw)),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &post_module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: OCCLUSION_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let post_pipelines = [post_pipeline("occlusion", "fs_occlusion"), post_pipeline("occlusion blur x", "fs_blur_x"), post_pipeline("occlusion blur y", "fs_blur_y")];
        let post_ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad occlusion uniforms"),
            size: std::mem::size_of::<PostUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let post_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibecad occlusion uniforms"),
            layout: &post_uniform_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: post_ubuf.as_entire_binding() }],
        });
        // Scans: group 0 as for everything else, group 1 the points of one buffer group, their
        // scan's placement and this frame's widths.
        let read_only = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let cloud_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vibecad scan bindings"),
            entries: &[
                read_only(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                read_only(2),
                read_only(3),
            ],
        });
        let point_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vibecad scan layout"),
            bind_group_layouts: &[Some(&bind_layout), Some(&cloud_layout)],
            immediate_size: 0,
        });
        let point_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scan points"),
            layout: Some(&point_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_point"), compilation_options: Default::default(), buffers: &[] },
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs_point"), compilation_options: Default::default(), targets: &color_target }),
            multiview_mask: None,
            cache: None,
        });
        // Scanned meshes: the same bindings, the points pulled by the triangles' indices.
        let mesh_pipelines = ["fs_mesh", "fs_mesh_whole"].map(|fs| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scan meshes"),
            layout: Some(&point_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_mesh"), compilation_options: Default::default(), buffers: &[] },
            primitive: triangles((None, wgpu::FrontFace::Ccw)),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some(fs), compilation_options: Default::default(), targets: &color_target }),
            multiview_mask: None,
            cache: None,
        }));
        let dummy = |label, size| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        let cube = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vibecad box"),
            contents: bytemuck::cast_slice(&unit_cube()),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let base_bind = bind_group(&device, &bind_layout, &ubuf, &dummy("vibecad no colours", 4), &dummy("vibecad no edges", 12));
        let pick_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad pick"),
            size: 256,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Renderer {
            device,
            queue: rs.queue.clone(),
            egui_renderer: rs.renderer.clone(),
            face_pipelines,
            id_pipelines,
            edge_pipeline,
            box_pipeline,
            point_pipeline,
            mesh_pipelines,
            cloud_layout,
            base_bind,
            clouds: HashMap::new(),
            background_pipeline,
            grid_pipeline,
            label_pipeline,
            label_layout,
            label_sampler,
            label_buf: None,
            studio: Studio {
                normal_pipelines,
                floor_pipeline,
                floor_normal_pipeline,
                shadow_pipeline,
                shadow_view,
                shadow_sampler,
                shadow_size,
                light_layout,
                post_pipelines,
                post_texture_layout,
                post_ubuf,
                post_bind,
            },
            cube,
            samples,
            bind_layout,
            ubuf,
            targets: None,
            texture_id: None,
            scene: None,
            pick_buf,
            scene_gen: 0,
            drawn_gen: None,
            stats: Stats::default(),
            unsupported,
        }
    }

    /// A new scene, from its first frame: every instance as a box, no meshes yet.
    pub fn set_layout(&mut self, scene: &SceneData) -> Result<(), String> {
        let started = std::time::Instant::now();
        self.stats = Stats::default();
        self.scene_gen += 1;
        self.scene = None;
        if let Some(why) = &self.unsupported {
            return Err(why.clone());
        }
        let limits = self.device.limits();
        let storage_limit = limits.max_buffer_size.min(limits.max_storage_buffer_binding_size as u64);
        let color_capacity = scene.total_instance_faces.max(1);
        check_size("face colour", (color_capacity * 4) as u64, storage_limit)?;
        let inst_bytes = (scene.instances.len().max(1) * size_of::<GpuInstance>()) as u64;
        check_size("instance", inst_bytes, limits.max_buffer_size)?;

        let d = &self.device;
        let colors = color_buffer(d, color_capacity);
        let no_edges = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad no edges"),
            size: 12,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let box_bind = self.bind(&colors, &no_edges);
        let inst_buf = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad instances"),
            size: inst_bytes,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let boxes = scene
            .instances
            .iter()
            .enumerate()
            .map(|(i, inst)| {
                let (lo, hi) = inst.bbox?;
                let (a, b) = scene.meshes[inst.mesh as usize].local_box?;
                let m = inst.matrix * Mat4::from_translation(a) * Mat4::from_scale(b - a);
                let own = inst.colors.first().copied().unwrap_or(DEFAULT_COLOR);
                let gpu = gpu_instance(m, [i as u32 + 1, 0, palette_color(inst), u32::from_le_bytes(own)], 0);
                Some(BoxItem { lo, hi, gpu })
            })
            .collect();
        self.stats.gpu_bytes = (color_capacity * 4) as u64 + inst_bytes + 12;
        self.scene = Some(GpuScene {
            chunks: Vec::new(),
            meshes: (0..scene.meshes.len()).map(|_| None).collect(),
            colors,
            color_capacity,
            colors_written: 0,
            no_edges,
            box_bind,
            inst_buf,
            items: Vec::new(),
            boxes,
            visible: Vec::with_capacity(scene.instances.len()),
            runs: Vec::new(),
            box_range: 0..0,
            shadow_inst_buf: None,
            shadow_runs: Vec::new(),
            shadow_dirty: false,
            light: None,
        });
        self.stats.upload_ms = started.elapsed().as_secs_f64() * 1e3;
        Ok(())
    }

    /// Upload a batch of meshes as one chunk; `placed` are the instances that now have their
    /// mesh (`SceneData::add_meshes` numbered their faces), whose boxes give way to them.
    pub fn add_meshes(&mut self, scene: &SceneData, batch: &MeshBatch, placed: &[u32]) -> Result<(), String> {
        let started = std::time::Instant::now();
        let limits = self.device.limits();
        let storage_limit = limits.max_buffer_size.min(limits.max_storage_buffer_binding_size as u64);
        let Some(s) = self.scene.as_mut() else { return Ok(()) };

        let mut vertices: Vec<Vertex> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut edges: Vec<[f32; 3]> = Vec::new();
        let chunk = s.chunks.len() as u32;
        let mut placed_meshes = Vec::with_capacity(batch.meshes.len());
        for (k, m) in &batch.meshes {
            let (i0, e0) = (indices.len() as u32, edges.len() as u32);
            placed_meshes.push((
                *k,
                GpuMesh { base_vertex: vertices.len() as i32, indices: i0..i0 + m.indices.len() as u32, edges: e0..e0 + m.edges.len() as u32 },
            ));
            vertices.extend_from_slice(&m.vertices);
            indices.extend_from_slice(&m.indices);
            edges.extend_from_slice(&m.edges);
        }
        // Every buffer must fit the GPU on its own.
        check_size("vertex", (vertices.len() * size_of::<Vertex>()) as u64, limits.max_buffer_size)?;
        check_size("index", (indices.len() * 4) as u64, limits.max_buffer_size)?;
        check_size("edge", (edges.len() * 12) as u64, storage_limit)?;
        check_size("face colour", (scene.face_colors.len() * 4) as u64, storage_limit)?;

        let d = &self.device;
        // Empty buffers are not allowed; keep one dummy element.
        let init = |label, contents: &[u8], usage| {
            let dummy = [0u8; 12];
            let contents = if contents.is_empty() { &dummy[..] } else { contents };
            let buf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents, usage });
            (buf, contents.len() as u64)
        };
        let (vbuf, vb) = init("vibecad vertices", bytemuck::cast_slice(&vertices), wgpu::BufferUsages::VERTEX);
        let (ibuf, ib) = init("vibecad indices", bytemuck::cast_slice(&indices), wgpu::BufferUsages::INDEX);
        let (ebuf, eb) = init("vibecad edges", bytemuck::cast_slice(&edges), wgpu::BufferUsages::STORAGE);
        self.stats.gpu_bytes += vb + ib + eb;

        // The colours of the faces numbered since the last batch; a scene that outgrows its
        // estimate gets a bigger buffer, and every chunk its bindings anew.
        if scene.face_colors.len() > s.color_capacity {
            s.color_capacity = scene.face_colors.len().max(s.color_capacity * 2);
            s.colors = color_buffer(d, s.color_capacity);
            s.colors_written = 0;
            self.stats.gpu_bytes += (s.color_capacity * 4) as u64;
            s.box_bind = bind_group(d, &self.bind_layout, &self.ubuf, &s.colors, &s.no_edges);
            for c in &mut s.chunks {
                c.bind = bind_group(d, &self.bind_layout, &self.ubuf, &s.colors, &c.ebuf);
            }
        }
        if s.colors_written < scene.face_colors.len() {
            let new = &scene.face_colors[s.colors_written..];
            self.queue.write_buffer(&s.colors, (s.colors_written * 4) as u64, bytemuck::cast_slice(new));
            s.colors_written = scene.face_colors.len();
        }
        let bind = bind_group(d, &self.bind_layout, &self.ubuf, &s.colors, &ebuf);
        s.chunks.push(Chunk { vbuf, ibuf, ebuf, bind });
        for (k, gm) in placed_meshes {
            if let Some(slot) = s.meshes.get_mut(k as usize) {
                *slot = Some(gm);
            }
        }

        for &i in placed {
            let inst = &scene.instances[i as usize];
            if let Some(b) = s.boxes.get_mut(i as usize) {
                *b = None;
            }
            let (Some((lo, hi)), Some(face_base)) = (inst.bbox, inst.face_base) else { continue };
            let sides = match (scene.meshes[inst.mesh as usize].closed, inst.mirrored()) {
                (false, _) => Sides::Both,
                (true, false) => Sides::Front,
                (true, true) => Sides::FrontMirrored,
            };
            let gpu = gpu_instance(inst.matrix, [i + 1, face_base, palette_color(inst), 0], finish_word(inst));
            s.items.push(Item { lo, hi, mesh: inst.mesh, chunk, sides, gpu });
        }
        s.items.sort_by_key(|it| (it.sides, it.chunk, it.mesh));
        s.shadow_dirty = true;
        s.light = scene.bbox.map(|(lo, hi)| StudioLight::around(lo, hi, KEY_DIR, self.studio.shadow_size));
        // Wait for the copies, so the time below is the whole upload.
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        self.stats.upload_ms += started.elapsed().as_secs_f64() * 1e3;
        Ok(())
    }

    /// Stop drawing the boxes of these instances (their mesh will not come).
    pub fn drop_boxes(&mut self, instances: &[u32]) {
        if let Some(s) = self.scene.as_mut() {
            for &i in instances {
                if let Some(b) = s.boxes.get_mut(i as usize) {
                    *b = None;
                }
            }
        }
    }

    /// Keep a scan on the GPU under `key`; its points go up a buffer group per frame. A scanned
    /// mesh keeps its points in one group, which its triangles index; one too big for that is
    /// drawn as points, and the returned note says so.
    pub fn add_cloud(&mut self, key: u64, cloud: Arc<Cloud>) -> Result<Option<String>, String> {
        if let Some(why) = &self.unsupported {
            return Err(why.clone());
        }
        let limits = self.device.limits();
        let point = size_of::<cloud::Point>() as u64;
        let max = POINT_GROUP_BYTES.min(limits.max_buffer_size).min(limits.max_storage_buffer_binding_size);
        let mut group_points = ((max / point) as usize / cloud::CHUNK * cloud::CHUNK).max(cloud::CHUNK);
        let mut note = None;
        let mesh = if cloud.triangles.is_empty() {
            None
        } else {
            // At most 1 GB in one go: a buffer is made in one frame.
            let whole = limits.max_buffer_size.min(limits.max_storage_buffer_binding_size).min(1 << 30);
            let points = cloud.points.len() as u64 * point;
            let indices = cloud.triangles.len() as u64 * 12;
            if points <= whole && indices <= limits.max_buffer_size.min(1 << 30) && cloud.triangles.len() as u64 * 3 <= u32::MAX as u64 {
                group_points = cloud.points.len().div_ceil(cloud::CHUNK).max(1) * cloud::CHUNK;
                let chunks = cloud.header.tri_chunks.iter().map(|c| (c.start, c.count, Vec3::from(c.lo), Vec3::from(c.hi))).collect();
                Some(ScanMesh { index: None, chunks, draws: Vec::new() })
            } else {
                note = Some(format!("its mesh needs {} MB of points in one buffer and this GPU allows {} MB: shown as points", points >> 20, whole >> 20));
                None
            }
        };
        let chunks: Vec<GpuChunk> = cloud
            .header
            .chunks
            .iter()
            .map(|c| GpuChunk {
                group: (c.start as usize / group_points) as u32,
                start: (c.start as usize % group_points) as u32,
                count: c.count,
                lo: Vec3::from(c.lo),
                hi: Vec3::from(c.hi),
            })
            .collect();
        let d = &self.device;
        let uniform = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad scan placement"),
            size: size_of::<CloudUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sizes = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad scan point sizes"),
            size: (chunks.len().max(1) * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let gpu = GpuCloud {
            deleted: false,
            mesh,
            marks: vec![0; cloud.points.len().div_ceil(16).max(1)],
            has_color: cloud.header.has_color,
            source: Some(cloud),
            groups: Vec::new(),
            sizes_cpu: vec![POINT_MIN_SIZE; chunks.len()],
            chunks,
            group_points,
            uniform,
            sizes,
            draws: Vec::new(),
        };
        self.clouds.insert(key, gpu);
        Ok(note)
    }

    pub fn remove_cloud(&mut self, key: u64) {
        self.clouds.remove(&key);
    }

    /// New marks (selected, deleted) for a scan's points, as `cloud::marks::Marks::words`.
    pub fn set_cloud_marks(&mut self, key: u64, words: &[u32]) {
        let Some(c) = self.clouds.get_mut(&key) else { return };
        let n = words.len().min(c.marks.len());
        c.marks[..n].copy_from_slice(&words[..n]);
        c.deleted = c.marks.iter().any(|w| w & 0xAAAA_AAAA != 0);
        for g in &c.groups {
            let end = (g.first + c.group_points / 16).min(c.marks.len());
            if g.first < end {
                self.queue.write_buffer(&g.marks, 0, bytemuck::cast_slice(&c.marks[g.first..end]));
            }
        }
    }

    /// Whether every point of this scan is on the GPU.
    pub fn cloud_uploaded(&self, key: u64) -> bool {
        self.clouds.get(&key).is_some_and(|c| c.source.is_none())
    }

    /// Bytes of scan points on the GPU.
    pub fn cloud_bytes(&self) -> u64 {
        let point = size_of::<cloud::Point>() as u64;
        let points: u64 = self.clouds.values().map(|c| c.chunks.iter().filter(|ch| (ch.group as usize) < c.groups.len()).map(|ch| ch.count as u64 * point).sum::<u64>()).sum();
        let indices: u64 = self.clouds.values().filter_map(|c| c.mesh.as_ref()?.index.as_ref()).map(|b| b.size()).sum();
        points + indices
    }

    /// One buffer group of one scan, so a big scan comes in over frames instead of freezing one.
    fn upload_clouds(&mut self) {
        let Some(c) = self.clouds.values_mut().find(|c| c.source.is_some()) else { return };
        let Some(src) = c.source.as_ref() else { return };
        let g = c.groups.len();
        let range = g * c.group_points..((g + 1) * c.group_points).min(src.points.len());
        // A scan without points still needs a buffer to bind.
        let zero = [cloud::Point::zeroed()];
        let contents = if range.is_empty() { &zero[..] } else { &src.points[range.clone()] };
        let points = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vibecad scan points"),
            contents: bytemuck::cast_slice(contents),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let first = range.start / 16;
        let words = &c.marks[first.min(c.marks.len())..range.end.div_ceil(16).clamp(first + 1, c.marks.len())];
        let marks = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vibecad scan marks"),
            contents: bytemuck::cast_slice(words),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibecad scan bindings"),
            layout: &self.cloud_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: points.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: c.uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: c.sizes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: marks.as_entire_binding() },
            ],
        });
        c.groups.push(CloudGroup { bind, _points: points, marks, first });
        if let Some(m) = c.mesh.as_mut()
            && m.index.is_none()
        {
            m.index = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("vibecad scan triangles"),
                contents: bytemuck::cast_slice(&src.triangles),
                usage: wgpu::BufferUsages::INDEX,
            }));
        }
        if range.end >= src.points.len() {
            c.source = None;
        }
    }

    /// Which chunks of each scan show, how many of their points and how wide; their placement.
    fn prepare_clouds(&mut self, f: &Frame, size: (u32, u32)) {
        let vp = f.view_proj;
        // Pixels per unit of length at clip w = 1: row 1 of view_proj holds the projection's y
        // scale. An orthographic view has w = 1 everywhere.
        let y_scale = Vec3::new(vp.x_axis.y, vp.y_axis.y, vp.z_axis.y).length() * size.1 as f32 * 0.5;
        let perspective = vp.row(3).truncate().length_squared() > 1e-18;
        let budget = std::env::var("VIBECAD_POINT_BUDGET").ok().and_then(|v| v.parse().ok()).unwrap_or(POINT_BUDGET);
        let mut wanted = 0u64;
        // (scan, its draw, pixels across) for the budget pass.
        let mut spans: Vec<(u64, usize, f32)> = Vec::new();
        for c in self.clouds.values_mut() {
            c.draws.clear();
            if let Some(m) = c.mesh.as_mut() {
                m.draws.clear();
            }
        }
        self.stats.drawn_scan_triangles = 0;
        for d in &f.clouds {
            let Some(c) = self.clouds.get_mut(&d.key) else { continue };
            let mvp = (vp.as_dmat4() * d.model).as_mat4();
            let frustum = Frustum::new(mvp);
            if f.scan_display.surface
                && let Some(m) = c.mesh.as_mut()
            {
                // A mesh draws its triangles in view, whole; no level of detail.
                if c.groups.is_empty() || m.index.is_none() {
                    continue;
                }
                for &(start, count, lo, hi) in &m.chunks {
                    if !frustum.intersects(lo, hi) {
                        continue;
                    }
                    let r = start * 3..(start + count) * 3;
                    match m.draws.last_mut() {
                        Some(last) if last.end == r.start => last.end = r.end,
                        _ => m.draws.push(r),
                    }
                    self.stats.drawn_scan_triangles += count as u64;
                }
                continue;
            }
            for (k, ch) in c.chunks.iter().enumerate() {
                if ch.group as usize >= c.groups.len() || ch.count == 0 || !frustum.intersects(ch.lo, ch.hi) {
                    continue;
                }
                let w = (mvp * ((ch.lo + ch.hi) * 0.5).extend(1.0)).w;
                let diag = (ch.hi - ch.lo).length().max(1e-6);
                // The eye inside or next to the chunk: taken as half its size away, so the
                // chunk is drawn whole but its points do not swell to cover the screen.
                let px = diag * y_scale / if perspective { w.max(diag * 0.5) } else { w };
                let (count, width) = cloud::level_of_detail(ch.count, px, POINT_SPACING, POINT_MIN_SIZE);
                c.sizes_cpu[k] = width;
                spans.push((d.key, c.draws.len(), px));
                c.draws.push((ch.group, k as u32, count));
                wanted += count as u64;
            }
        }
        if wanted > budget {
            // Over budget: fewer points of every chunk, each grown to cover the same.
            let scale = budget as f32 / wanted as f32;
            for (key, i, px) in spans {
                let Some(c) = self.clouds.get_mut(&key) else { continue };
                let (_, k, count) = &mut c.draws[i];
                let k = *k as usize;
                *count = ((*count as f32 * scale) as u32).clamp(1, c.chunks[k].count);
                c.sizes_cpu[k] = cloud::point_size(*count, px, POINT_MIN_SIZE);
            }
        }
        self.stats.drawn_points = 0;
        for d in &f.clouds {
            let Some(c) = self.clouds.get(&d.key) else { continue };
            let n = Mat3::from_mat4(d.model.as_mat4());
            let n = if n.determinant().abs() > 1e-20 { n.inverse().transpose() } else { n };
            let show = f.scan_display;
            let color = match show.color {
                ScanColor::File => 0,
                ScanColor::Single => 1,
                ScanColor::Height => 2,
                ScanColor::Normal => 3,
            };
            let u = CloudUniforms {
                mvp: (vp.as_dmat4() * d.model).as_mat4().to_cols_array_2d(),
                normal: Mat4::from_mat3(n).to_cols_array_2d(),
                color: SCAN_COLOR,
                flags: [c.has_color as u32, d.selected as u32, color, show.lit as u32],
                ramp: [d.heights.0, d.heights.1, show.size.clamp(0.25, 8.0), 0.0],
                zrow: d.model.row(2).as_vec4().to_array(),
            };
            self.queue.write_buffer(&c.uniform, 0, bytemuck::bytes_of(&u));
            if !c.sizes_cpu.is_empty() {
                self.queue.write_buffer(&c.sizes, 0, bytemuck::cast_slice(&c.sizes_cpu));
            }
            self.stats.drawn_points += c.draws.iter().map(|d| d.2 as u64).sum::<u64>();
        }
    }

    fn draw_clouds(&self, pass: &mut wgpu::RenderPass<'_>, f: &Frame) {
        for d in &f.clouds {
            let Some(c) = self.clouds.get(&d.key) else { continue };
            let Some((m, index)) = c.mesh.as_ref().and_then(|m| Some((m, m.index.as_ref()?))) else { continue };
            if m.draws.is_empty() {
                continue;
            }
            pass.set_pipeline(&self.mesh_pipelines[!c.deleted as usize]);
            pass.set_bind_group(0, &self.base_bind, &[]);
            pass.set_bind_group(1, &c.groups[0].bind, &[]);
            pass.set_index_buffer(index.slice(..), wgpu::IndexFormat::Uint32);
            for r in &m.draws {
                pass.draw_indexed(r.clone(), 0, 0..1);
            }
        }
        let mut set = false;
        for d in &f.clouds {
            let Some(c) = self.clouds.get(&d.key) else { continue };
            let mut group = None;
            for &(g, k, count) in &c.draws {
                if !set {
                    pass.set_pipeline(&self.point_pipeline);
                    pass.set_bind_group(0, &self.base_bind, &[]);
                    set = true;
                }
                if group != Some(g) {
                    pass.set_bind_group(1, &c.groups[g as usize].bind, &[]);
                    group = Some(g);
                }
                let start = c.chunks[k as usize].start;
                pass.draw(start * 6..(start + count) * 6, k..k + 1);
            }
        }
    }

    /// Upload the scale's triangles; the bind group of egui's font atlas to draw them with, or
    /// None when there is nothing to draw or egui has no atlas yet.
    fn prepare_labels(&mut self, labels: &[LabelVertex]) -> Option<wgpu::BindGroup> {
        if labels.is_empty() {
            return None;
        }
        // egui replaces its atlas when it grows, so ask for it every frame.
        let atlas = self.egui_renderer.read().texture(&egui::TextureId::default())?.texture.clone()?;
        let bytes: &[u8] = bytemuck::cast_slice(labels);
        if self.label_buf.as_ref().is_none_or(|b| b.size() < bytes.len() as u64) {
            self.label_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vibecad scale"),
                size: (bytes.len() as u64).next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        self.queue.write_buffer(self.label_buf.as_ref()?, 0, bytes);
        Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibecad scale atlas"),
            layout: &self.label_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&atlas.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.label_sampler) },
            ],
        }))
    }

    fn bind(&self, colors: &wgpu::Buffer, edges: &wgpu::Buffer) -> wgpu::BindGroup {
        bind_group(&self.device, &self.bind_layout, &self.ubuf, colors, edges)
    }

    fn ensure_targets(&mut self, size: (u32, u32)) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let tex = |label, format, usage, sample_count| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        use wgpu::TextureUsages as TU;
        let view = |t: wgpu::Texture| t.create_view(&Default::default());
        let n = self.samples;
        let color = tex("vibecad color", COLOR_FORMAT, TU::RENDER_ATTACHMENT | TU::TEXTURE_BINDING | TU::COPY_SRC, 1);
        let msaa_view = (n > 1).then(|| view(tex("vibecad color msaa", COLOR_FORMAT, TU::RENDER_ATTACHMENT, n)));
        let depth_view = view(tex("vibecad depth", DEPTH_FORMAT, TU::RENDER_ATTACHMENT, n));
        let id_tex = tex("vibecad ids", ID_FORMAT, TU::RENDER_ATTACHMENT | TU::COPY_SRC, 1);
        let id_depth_view = view(tex("vibecad id depth", DEPTH_FORMAT, TU::RENDER_ATTACHMENT, 1));
        let sampled = TU::RENDER_ATTACHMENT | TU::TEXTURE_BINDING;
        let normal_view = view(tex("vibecad normals", NORMAL_FORMAT, sampled, 1));
        let normal_depth_view = view(tex("vibecad normal depth", DEPTH_FORMAT, sampled, 1));
        let occlusion_views = ["vibecad occlusion", "vibecad occlusion blur x", "vibecad occlusion blur y"].map(|l| view(tex(l, OCCLUSION_FORMAT, sampled, 1)));
        let st = &self.studio;
        let post_bind = |src: &wgpu::TextureView| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("vibecad occlusion textures"),
                layout: &st.post_texture_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&normal_depth_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(src) },
                ],
            })
        };
        // The occlusion pass reads the normals; each blur the pass before it.
        let post_binds = [post_bind(&normal_view), post_bind(&occlusion_views[0]), post_bind(&occlusion_views[1])];
        let light_bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibecad studio light"),
            layout: &st.light_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&st.shadow_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&st.shadow_sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&occlusion_views[2]) },
            ],
        });
        let color_view = color.create_view(&Default::default());
        let mut r = self.egui_renderer.write();
        match self.texture_id {
            Some(id) => r.update_egui_texture_from_wgpu_texture(&self.device, &color_view, wgpu::FilterMode::Linear, id),
            None => self.texture_id = Some(r.register_native_texture(&self.device, &color_view, wgpu::FilterMode::Linear)),
        }
        drop(r);
        self.targets = Some(Targets {
            size,
            color_tex: color,
            color_view,
            msaa_view,
            depth_view,
            id_view: id_tex.create_view(&Default::default()),
            id_tex,
            id_depth_view,
            normal_view,
            normal_depth_view,
            occlusion_views,
            post_binds,
            light_bind,
        });
    }

    /// Draw the key light's shadow map anew when meshes arrived since: every instance whose
    /// mesh is here, wherever the camera looks.
    fn draw_shadow_map(&mut self, enc: &mut wgpu::CommandEncoder) {
        let Some(s) = self.scene.as_mut() else { return };
        if !s.shadow_dirty {
            return;
        }
        s.shadow_dirty = false;
        let mut all: Vec<GpuInstance> = Vec::with_capacity(s.items.len());
        s.shadow_runs.clear();
        for it in &s.items {
            let n = all.len() as u32;
            match s.shadow_runs.last_mut() {
                Some(r) if r.mesh == it.mesh && r.chunk == it.chunk => r.instances.end = n + 1,
                _ => s.shadow_runs.push(Run { chunk: it.chunk, mesh: it.mesh, sides: Sides::Both, instances: n..n + 1 }),
            }
            all.push(it.gpu);
        }
        let bytes = std::mem::size_of_val(all.as_slice()) as u64;
        if bytes == 0 {
            return;
        }
        if s.shadow_inst_buf.as_ref().is_none_or(|b| b.size() < bytes) {
            s.shadow_inst_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vibecad shadow instances"),
                size: bytes.next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let Some(buf) = s.shadow_inst_buf.as_ref() else { return };
        self.queue.write_buffer(buf, 0, bytemuck::cast_slice(&all));
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("vibecad shadow map"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.studio.shadow_view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.studio.shadow_pipeline);
        pass.set_vertex_buffer(1, buf.slice(..));
        let mut chunk = None;
        for r in &s.shadow_runs {
            let Some(m) = &s.meshes[r.mesh as usize] else { continue };
            if m.indices.is_empty() {
                continue;
            }
            if chunk != Some(r.chunk) {
                let c = &s.chunks[r.chunk as usize];
                pass.set_bind_group(0, &c.bind, &[]);
                pass.set_vertex_buffer(0, c.vbuf.slice(..));
                pass.set_index_buffer(c.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                chunk = Some(r.chunk);
            }
            pass.draw_indexed(m.indices.clone(), m.base_vertex, r.instances.clone());
        }
    }

    /// The studio light's passes before the frame: the normal pass, then ambient occlusion and
    /// its blur. `floor`: draw the floor into the normal pass too.
    fn draw_occlusion(&self, enc: &mut wgpu::CommandEncoder, floor: bool) {
        let (Some(t), Some(s)) = (self.targets.as_ref(), self.scene.as_ref()) else { return };
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vibecad normals"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.normal_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 1.0, a: 0.0 }), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.normal_depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            draw_faces(&mut pass, s, &self.studio.normal_pipelines);
            if floor {
                pass.set_pipeline(&self.studio.floor_normal_pipeline);
                pass.set_bind_group(0, &self.base_bind, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        for (k, out) in t.occlusion_views.iter().enumerate() {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vibecad occlusion"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::WHITE), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.studio.post_pipelines[k]);
            pass.set_bind_group(0, &self.studio.post_bind, &[]);
            pass.set_bind_group(1, &t.post_binds[k], &[]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Keep the instances whose box is in view, packed into the instance buffer in runs.
    fn cull(&mut self, view_proj: Mat4, selected: &[u32]) {
        let Some(s) = self.scene.as_mut() else { return };
        let frustum = Frustum::new(view_proj);
        s.visible.clear();
        s.runs.clear();
        for it in &s.items {
            if !frustum.intersects(it.lo, it.hi) {
                continue;
            }
            let n = s.visible.len() as u32;
            match s.runs.last_mut() {
                Some(r) if r.mesh == it.mesh && r.sides == it.sides => r.instances.end = n + 1,
                _ => s.runs.push(Run { chunk: it.chunk, mesh: it.mesh, sides: it.sides, instances: n..n + 1 }),
            }
            s.visible.push(lit(it.gpu, selected));
        }
        let first_box = s.visible.len() as u32;
        for b in s.boxes.iter().flatten() {
            if frustum.intersects(b.lo, b.hi) {
                s.visible.push(lit(b.gpu, selected));
            }
        }
        s.box_range = first_box..s.visible.len() as u32;
        if !s.visible.is_empty() {
            self.queue.write_buffer(&s.inst_buf, 0, bytemuck::cast_slice(&s.visible));
        }
        self.stats.drawn_instances = s.visible.len() as u32;
        self.stats.drawn_triangles = s
            .runs
            .iter()
            .filter_map(|r| Some((r.instances.len() * s.meshes[r.mesh as usize].as_ref()?.indices.len() / 3) as u64))
            .sum();
    }

    /// Draw into the offscreen texture; `texture_id` then shows it.
    pub fn render(&mut self, size: (u32, u32), f: &Frame) {
        let max = self.device.limits().max_texture_dimension_2d;
        let size = (size.0.clamp(1, max), size.1.clamp(1, max));
        self.ensure_targets(size);
        self.stats.drawn_instances = 0;
        self.stats.drawn_triangles = 0;
        self.cull(f.view_proj, &f.selected_instances);
        self.upload_clouds();
        self.prepare_clouds(f, size);
        // The studio light needs meshes to light; until one is here the plain shading draws.
        let light = self.scene.as_ref().and_then(|s| s.light).filter(|_| f.studio && !f.blueprint);
        // The floor is seen from above only: from below its shadows would hang in the air.
        let floor = light.filter(|l| if f.ortho { f.forward.z < -1e-3 } else { f.eye.z > l.floor[2] });
        let u = Uniforms {
            view_proj: f.view_proj.to_cols_array_2d(),
            light: [f.forward.x, f.forward.y, f.forward.z, 0.0],
            sel: [f.selected_face, 0, 0, 0],
            view: [size.0 as f32, size.1 as f32, f.edge_width.clamp(0.5, 8.0), 0.0],
            opts: [0, f.palette as u32, light.is_some() as u32, f.blueprint as u32],
            grid: f.grid.map_or([0.0; 4], |g| [g.half, g.major, g.minor, 1.0]),
            bg: [f.background[0] as f32, f.background[1] as f32, f.background[2] as f32, 1.0],
            eye: [f.eye.x, f.eye.y, f.eye.z, if f.ortho { 0.0 } else { 1.0 }],
            shadow_proj: light.map_or(Mat4::IDENTITY, |l| l.shadow_proj).to_cols_array_2d(),
            key: { let k = KEY_DIR.normalize(); [k.x, k.y, k.z, light.map_or(0.0, |l| l.texel)] },
            floor: light.map_or([0.0; 4], |l| l.floor),
        };
        self.queue.write_buffer(&self.ubuf, 0, bytemuck::bytes_of(&u));
        let mut enc = self.device.create_command_encoder(&Default::default());
        if light.is_some() {
            let post = PostUniforms {
                view_proj: f.view_proj.to_cols_array_2d(),
                inv_view_proj: f.view_proj.inverse().to_cols_array_2d(),
                forward: [f.forward.x, f.forward.y, f.forward.z, 0.0],
                eye: u.eye,
                size: [size.0 as f32, size.1 as f32, OCCLUSION_RADIUS_PX, OCCLUSION_STRENGTH],
            };
            self.queue.write_buffer(&self.studio.post_ubuf, 0, bytemuck::bytes_of(&post));
            self.draw_shadow_map(&mut enc);
            self.draw_occlusion(&mut enc, floor.is_some());
        }
        let show_grid = f.grid.is_some() && (self.scene.is_some() || !f.clouds.is_empty());
        let labels = if show_grid { self.prepare_labels(&f.labels) } else { None };
        let t = self.targets.as_ref().unwrap();
        {
            let [r, g, b] = f.background;
            let clear = wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 });
            // With MSAA the samples are resolved into the texture egui shows and then dropped.
            let color = match &t.msaa_view {
                Some(msaa) => wgpu::RenderPassColorAttachment {
                    view: msaa,
                    depth_slice: None,
                    resolve_target: Some(&t.color_view),
                    ops: wgpu::Operations { load: clear, store: wgpu::StoreOp::Discard },
                },
                None => wgpu::RenderPassColorAttachment {
                    view: &t.color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: clear, store: wgpu::StoreOp::Store },
                },
            };
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vibecad view"),
                color_attachments: &[Some(color)],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // The background and the grid use the uniforms only.
            pass.set_pipeline(&self.background_pipeline);
            pass.set_bind_group(0, &self.base_bind, &[]);
            pass.draw(0..3, 0..1);
            if let Some(s) = self.scene.as_ref() {
                pass.set_bind_group(2, &t.light_bind, &[]);
                draw_faces(&mut pass, s, &self.face_pipelines);
            }
            self.draw_clouds(&mut pass, f);
            if floor.is_some() {
                pass.set_pipeline(&self.studio.floor_pipeline);
                pass.set_bind_group(0, &self.base_bind, &[]);
                pass.set_bind_group(2, &t.light_bind, &[]);
                pass.draw(0..6, 0..1);
            }
            if show_grid {
                pass.set_pipeline(&self.grid_pipeline);
                pass.set_bind_group(0, &self.base_bind, &[]);
                pass.draw(0..6, 0..1);
            }
            if let (Some(atlas), Some(buf)) = (&labels, &self.label_buf) {
                pass.set_pipeline(&self.label_pipeline);
                pass.set_bind_group(0, &self.base_bind, &[]);
                pass.set_bind_group(3, atlas, &[]);
                pass.set_vertex_buffer(0, buf.slice(..));
                pass.draw(0..f.labels.len() as u32, 0..1);
            }
            if let Some(s) = self.scene.as_ref() {
                if (f.show_edges || f.blueprint) && !s.runs.is_empty() {
                    // Six vertices per segment, two points per segment: three per point.
                    pass.set_pipeline(&self.edge_pipeline);
                    pass.set_vertex_buffer(1, s.inst_buf.slice(..));
                    let mut chunk = None;
                    for r in &s.runs {
                        let Some(m) = &s.meshes[r.mesh as usize] else { continue };
                        if m.edges.is_empty() {
                            continue;
                        }
                        if chunk != Some(r.chunk) {
                            pass.set_bind_group(0, &s.chunks[r.chunk as usize].bind, &[]);
                            chunk = Some(r.chunk);
                        }
                        pass.draw(m.edges.start * 3..m.edges.end * 3, r.instances.clone());
                    }
                }
                if !s.box_range.is_empty() {
                    pass.set_pipeline(&self.box_pipeline);
                    pass.set_bind_group(0, &s.box_bind, &[]);
                    pass.set_vertex_buffer(0, self.cube.slice(..));
                    pass.set_vertex_buffer(1, s.inst_buf.slice(..));
                    pass.draw(0..36, s.box_range.clone());
                }
            }
        }
        self.queue.submit([enc.finish()]);
        self.drawn_gen = Some(self.scene_gen);
    }

    /// Milliseconds per frame, CPU and GPU, over `n` frames drawn back to back and waited for.
    pub fn bench(&mut self, size: (u32, u32), f: &Frame, n: u32) -> f64 {
        self.render(size, f);
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let started = std::time::Instant::now();
        for _ in 0..n {
            self.render(size, f);
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        }
        started.elapsed().as_secs_f64() * 1e3 / n.max(1) as f64
    }

    /// The square of floor the studio light draws its shadows on, when it draws one: the
    /// camera's depth range must hold it, or the far plane cuts the shadows off.
    pub fn floor_box(&self) -> Option<(Vec3, Vec3)> {
        let [x, y, z, r] = self.scene.as_ref()?.light?.floor;
        Some((Vec3::new(x - r, y - r, z), Vec3::new(x + r, y + r, z)))
    }

    /// Size in pixels of the last frame.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.targets.as_ref().map(|t| t.size)
    }

    /// The last frame as RGBA rows, top row first.
    pub fn read_color(&self) -> Option<(u32, u32, Vec<u8>)> {
        let t = self.targets.as_ref()?;
        let (w, h) = t.size;
        let row = (w * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vibecad capture"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &t.color_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().ok()?.ok()?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        if let Ok(data) = slice.get_mapped_range() {
            for y in 0..h {
                let start = (y * row) as usize;
                out.extend_from_slice(&data[start..start + (w * 4) as usize]);
            }
        }
        buf.unmap();
        (!out.is_empty()).then_some((w, h, out))
    }

    /// Face id under a pixel of the last frame (0 = background). Draws the id pass for that one
    /// pixel, with the camera, the uniforms and the culled instances of the last frame (still in
    /// their buffers), then reads it back. Edges are not drawn there: a click on an edge picks
    /// the face under it.
    pub fn pick(&self, x: u32, y: u32) -> u32 {
        let Some(t) = &self.targets else { return 0 };
        if x >= t.size.0 || y >= t.size.1 || self.drawn_gen != Some(self.scene_gen) {
            return 0;
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vibecad ids"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.id_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.id_depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(s) = self.scene.as_ref() {
                pass.set_scissor_rect(x, y, 1, 1);
                draw_faces(&mut pass, s, &self.id_pipelines);
            }
        }
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &t.id_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.pick_buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) },
            },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = self.pick_buf.slice(0..4);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        if !matches!(rx.recv(), Ok(Ok(()))) {
            return 0; // not mapped: nothing to unmap
        }
        let id = match slice.get_mapped_range() {
            Ok(data) => u32::from_le_bytes([data[0], data[1], data[2], data[3]]),
            Err(_) => 0,
        };
        self.pick_buf.unmap();
        id
    }
}

/// Everything the colour and id passes share and that wgpu wants in one struct.
struct PipelineDesc<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    vs: &'a str,
    fs: &'a str,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    targets: &'a [Option<wgpu::ColorTargetState>],
    primitive: wgpu::PrimitiveState,
    bias: wgpu::DepthBiasState,
    compare: wgpu::CompareFunction,
    depth_write: bool,
    samples: u32,
}

/// The visible instances' triangles, one instanced draw per run, with `pipelines[sides]`.
fn draw_faces(pass: &mut wgpu::RenderPass<'_>, s: &GpuScene, pipelines: &[wgpu::RenderPipeline; 3]) {
    if s.runs.is_empty() {
        return;
    }
    pass.set_vertex_buffer(1, s.inst_buf.slice(..));
    let (mut sides, mut chunk) = (None, None);
    for r in &s.runs {
        let Some(m) = &s.meshes[r.mesh as usize] else { continue };
        if m.indices.is_empty() {
            continue;
        }
        if sides != Some(r.sides) {
            pass.set_pipeline(&pipelines[r.sides as usize]);
            sides = Some(r.sides);
        }
        if chunk != Some(r.chunk) {
            let c = &s.chunks[r.chunk as usize];
            pass.set_bind_group(0, &c.bind, &[]);
            pass.set_vertex_buffer(0, c.vbuf.slice(..));
            pass.set_index_buffer(c.ibuf.slice(..), wgpu::IndexFormat::Uint32);
            chunk = Some(r.chunk);
        }
        pass.draw_indexed(m.indices.clone(), m.base_vertex, r.instances.clone());
    }
}

fn check_size(what: &str, bytes: u64, limit: u64) -> Result<(), String> {
    if bytes > limit {
        return Err(format!("the scene needs a {} MB {what} buffer and this GPU allows {} MB; hide some objects", bytes >> 20, limit >> 20));
    }
    Ok(())
}

fn color_buffer(d: &wgpu::Device, faces: usize) -> wgpu::Buffer {
    d.create_buffer(&wgpu::BufferDescriptor {
        label: Some("vibecad face colours"),
        size: (faces.max(1) * 4) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn bind_group(d: &wgpu::Device, layout: &wgpu::BindGroupLayout, ubuf: &wgpu::Buffer, colors: &wgpu::Buffer, edges: &wgpu::Buffer) -> wgpu::BindGroup {
    d.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vibecad bindings"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: colors.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: edges.as_entire_binding() },
        ],
    })
}

/// The instance record for a placement: model matrix, normal matrix, ids, finish.
/// The instance marked as lit when the selection holds it.
fn lit(mut g: GpuInstance, selected: &[u32]) -> GpuInstance {
    g.ids[3] = selected.binary_search(&g.ids[0]).is_ok() as u32;
    g
}

fn gpu_instance(model: Mat4, ids: [u32; 4], finish: u32) -> GpuInstance {
    let n = Mat3::from_mat4(model);
    let normal = if n.determinant().abs() > 1e-20 { n.inverse().transpose() } else { n };
    GpuInstance { model: model.to_cols_array_2d(), normal: normal.to_cols_array_2d(), ids, finish }
}

/// The finish an instance is drawn with (RGBA8: specular colour, shininess), 0 for plastic: an
/// object with FreeCAD's default look, which may get a palette colour, has no finish of its own.
fn finish_word(inst: &InstanceInfo) -> u32 {
    match inst.finish {
        // A zero word means plastic; a black finish with no shininess is near enough to it.
        Some(f) if palette_color(inst) == 0 => u32::from_le_bytes(f),
        _ => 0,
    }
}

/// `[0, 1]³` as 12 triangles, counter-clockwise from outside: position, normal.
fn unit_cube() -> Vec<[f32; 6]> {
    let mut out = Vec::with_capacity(36);
    for axis in 0..3 {
        for side in [0.0f32, 1.0] {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let corner = |a: f32, b: f32| {
                let mut p = [0.0f32; 3];
                p[axis] = side;
                p[u] = a;
                p[v] = b;
                p
            };
            let mut n = [0.0f32; 3];
            n[axis] = if side > 0.5 { 1.0 } else { -1.0 };
            // (u, v, axis) is right-handed: going round u then v faces +axis.
            let mut quad = [corner(0.0, 0.0), corner(1.0, 0.0), corner(1.0, 1.0), corner(0.0, 1.0)];
            if side < 0.5 {
                quad.reverse();
            }
            for k in [0, 1, 2, 0, 2, 3] {
                let p = quad[k];
                out.push([p[0], p[1], p[2], n[0], n[1], n[2]]);
            }
        }
    }
    out
}

/// `MSAA` samples if this GPU can draw and resolve them in the view's formats, else 1.
/// `VIBECAD_NO_MSAA` forces 1, to see the fallback.
fn msaa_samples(rs: &egui_wgpu::RenderState) -> u32 {
    if std::env::var_os("VIBECAD_NO_MSAA").is_some() {
        return 1;
    }
    // Without this feature the device allows only the guaranteed capabilities, whatever the
    // adapter reports.
    let features = rs.device.features();
    let flags = |f: wgpu::TextureFormat| {
        if features.contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES) {
            rs.adapter.get_texture_format_features(f).flags
        } else {
            f.guaranteed_format_features(features).flags
        }
    };
    let (color, depth) = (flags(COLOR_FORMAT), flags(DEPTH_FORMAT));
    let ok = color.sample_count_supported(MSAA)
        && color.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE)
        && depth.sample_count_supported(MSAA);
    if ok { MSAA } else { 1 }
}

/// A palette colour (RGBA8) for an instance whose faces all have FreeCAD's default grey, chosen
/// by a stable hash of its object name; 0, keep the document's colours, otherwise.
fn palette_color(inst: &InstanceInfo) -> u32 {
    if inst.colors.iter().any(|c| *c != DEFAULT_COLOR) {
        return 0;
    }
    // FNV-1a: the same name gets the same colour in every session.
    let h = inst.obj.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
    let [r, g, b] = PALETTE[h as usize % PALETTE.len()];
    u32::from_le_bytes([r, g, b, 255])
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec2;

    #[test]
    fn unit_cube_faces_outward_counter_clockwise() {
        let cube = unit_cube();
        assert_eq!(cube.len(), 36);
        for t in cube.chunks_exact(3) {
            let p = |k: usize| Vec3::new(t[k][0], t[k][1], t[k][2]);
            let n = Vec3::new(t[0][3], t[0][4], t[0][5]);
            assert!((p(1) - p(0)).cross(p(2) - p(0)).dot(n) > 0.0, "{t:?}");
            // the normal points away from the centre
            assert!((p(0) - Vec3::splat(0.5)).dot(n) > 0.0);
        }
    }

    #[test]
    fn ground_grid_steps_like_fusion() {
        // the sample plate, 80 x 50 mm from the origin
        let g = GroundGrid::around(Vec3::ZERO, Vec3::new(80.0, 50.0, 6.0));
        assert_eq!((g.major, g.minor), (10.0, 2.0));
        assert!(g.half >= 92.0 && (g.half / g.major).fract() == 0.0, "{g:?}");
        // a few hundred millimetres across: 25 mm steps, as Fusion shows
        let g = GroundGrid::around(Vec3::new(-180.0, -170.0, 0.0), Vec3::new(160.0, 175.0, 300.0));
        assert_eq!(g.major, 25.0);
        assert!(g.half >= 207.0);
        // zoomed in, the lines get finer in the same steps, never coarser than the scene's
        let near = g.for_scale(40.0);
        assert_eq!((near.major, near.minor, near.half), (2.5, 0.5, g.half));
        assert_eq!(g.for_scale(0.01).major, 25.0);
        // a tiny part far from nothing still gets a grid
        let g = GroundGrid::around(Vec3::splat(0.1), Vec3::splat(0.2));
        assert!(g.half > 0.0 && g.minor > 0.0);
    }

    #[test]
    fn shader_compiles() {
        for src in [SHADER, POST_SHADER] {
            let module = naga::front::wgsl::parse_str(src).expect("WGSL parses");
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
                .validate(&module)
                .expect("WGSL validates");
        }
    }

    #[test]
    fn shadow_map_holds_the_scene_and_its_shadows() {
        let (lo, hi) = (Vec3::new(-20.0, 10.0, 5.0), Vec3::new(180.0, 60.0, 245.0));
        let l = StudioLight::around(lo, hi, KEY_DIR, 4096);
        let key = KEY_DIR.normalize();
        let inside = |p: Vec3| {
            let c = l.shadow_proj * p.extend(1.0);
            let q = c.truncate() / c.w;
            q.x.abs() <= 1.0 && q.y.abs() <= 1.0 && (0.0..=1.0).contains(&q.z)
        };
        for i in 0..8 {
            let c = Vec3::new(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z });
            assert!(inside(c), "corner {c}");
            // where the corner's shadow falls on the floor, and the floor itself
            let shadow = c - key * ((c.z - l.floor[2]) / key.z);
            assert!(inside(shadow), "shadow {shadow}");
            assert!((shadow.truncate() - Vec2::new(l.floor[0], l.floor[1])).length() < l.floor[3]);
        }
        // the floor is the grid's plane under a scene above it, the scene's bottom under one
        // reaching below it; the nearer of two points along the light is lit
        assert_eq!(l.floor[2], 0.0);
        assert_eq!(StudioLight::around(lo - Vec3::Z * 30.0, hi, KEY_DIR, 4096).floor[2], lo.z - 30.0);
        let top = Vec3::new(80.0, 35.0, 200.0);
        let depth = |p: Vec3| (l.shadow_proj * p.extend(1.0)).z;
        assert!(depth(top + key * 10.0) < depth(top));
        // a texel is the map's width over its side: a quarter millimetre or so here
        assert!(l.texel > 0.05 && l.texel < 0.5, "{}", l.texel);
    }
}
