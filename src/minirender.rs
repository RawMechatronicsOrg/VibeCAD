//! Small pictures of a model drawn on the CPU, away from the 3D view: a project's commits and
//! the parts a commit changed, on the home screen (see app/project_home.rs).
//!
//! The view is the isometric one of the view cube's house (from the front-right, above), fitted
//! to the meshes. Faces are shaded flat by a light from the upper left, and dark lines are drawn
//! where the depth jumps (outlines), where two faces meet at a fold, and between meshes, as a
//! CAD program's thumbnail has them. Drawn at twice the size and scaled down, for smooth edges.

use glam::Vec3;

/// One mesh to draw: points as x, y, z, ..., triangles as indices into them, three a triangle.
pub struct Mesh<'a> {
    pub points: &'a [f32],
    pub triangles: &'a [u32],
    pub color: [u8; 3],
    /// Drawn over the faces of the meshes without it where the two lie on each other: what a
    /// change added lies on the surface of the part it was added to.
    pub over: bool,
}

pub const BACKGROUND: [u8; 3] = [250, 250, 250];

/// Colours of what a change added and removed, and of the part they are drawn on.
pub const ADDED: [u8; 3] = [52, 168, 83];
pub const REMOVED: [u8; 3] = [220, 68, 55];
pub const PART: [u8; 3] = [196, 200, 208];

/// Muted colours for the parts of a commit's picture, picked by the part's name.
pub fn part_color(name: &str) -> [u8; 3] {
    const PALETTE: [[u8; 3]; 6] = [[150, 172, 204], [196, 200, 208], [204, 176, 140], [150, 190, 170], [190, 160, 190], [210, 196, 140]];
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    PALETTE[(hash % PALETTE.len() as u64) as usize]
}

/// The meshes as an RGB picture of `w` × `h`; the background alone when there is nothing.
pub fn draw(meshes: &[Mesh], w: usize, h: usize) -> Vec<u8> {
    const SS: usize = 2;
    let (bw, bh) = (w * SS, h * SS);
    let eye = Vec3::new(1.0, -1.0, 1.0).normalize();
    let forward = -eye;
    let right = forward.cross(Vec3::Z).normalize();
    let up = right.cross(forward);
    let light = (eye * 1.0 + up * 0.7 - right * 0.4).normalize();

    // Fit the view to everything: the box of the points on the screen's axes.
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for m in meshes {
        for p in m.points.as_chunks::<3>().0 {
            let p = Vec3::new(p[0], p[1], p[2]);
            for (i, v) in [p.dot(right), p.dot(up), p.dot(forward)].into_iter().enumerate() {
                lo[i] = lo[i].min(v);
                hi[i] = hi[i].max(v);
            }
        }
    }
    let mut out = BACKGROUND.repeat(w * h);
    if !(hi[0] >= lo[0] && hi[1] >= lo[1]) {
        return out;
    }
    let margin = 0.08;
    let scale = ((bw as f32 * (1.0 - 2.0 * margin)) / (hi[0] - lo[0]).max(1e-6)).min((bh as f32 * (1.0 - 2.0 * margin)) / (hi[1] - lo[1]).max(1e-6));
    let (cx, cy) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
    let depth_range = (hi[2] - lo[2]).max(1e-6);
    // What lies on another mesh's face is pulled this far towards the eye.
    let bias = depth_range * 2e-3 + 2.0 / scale;

    let n = bw * bh;
    let mut depth = vec![f32::INFINITY; n];
    let mut color = vec![[0.0f32; 3]; n];
    let mut normal = vec![Vec3::ZERO; n];
    let mut owner = vec![u32::MAX; n];
    for (mi, m) in meshes.iter().enumerate() {
        let base = Vec3::new(f32::from(m.color[0]), f32::from(m.color[1]), f32::from(m.color[2]));
        let vertex = |i: u32| -> Option<(Vec3, f32, f32, f32)> {
            let k = i as usize * 3;
            let p = Vec3::new(*m.points.get(k)?, *m.points.get(k + 1)?, *m.points.get(k + 2)?);
            let x = bw as f32 / 2.0 + (p.dot(right) - cx) * scale;
            let y = bh as f32 / 2.0 - (p.dot(up) - cy) * scale;
            Some((p, x, y, p.dot(forward) - if m.over { bias } else { 0.0 }))
        };
        for t in m.triangles.as_chunks::<3>().0 {
            let (Some(a), Some(b), Some(c)) = (vertex(t[0]), vertex(t[1]), vertex(t[2])) else { continue };
            let mut nrm = (b.0 - a.0).cross(c.0 - a.0).normalize_or_zero();
            if nrm.dot(eye) < 0.0 {
                nrm = -nrm; // either side may face the eye: a mesh's winding is not trusted
            }
            let shade = 0.42 + 0.58 * nrm.dot(light).max(0.0);
            let rgb = (base * shade).to_array();
            let area = (b.1 - a.1) * (c.2 - a.2) - (b.2 - a.2) * (c.1 - a.1);
            if area.abs() < 1e-9 {
                continue;
            }
            let x0 = a.1.min(b.1).min(c.1).floor().max(0.0) as usize;
            let x1 = (a.1.max(b.1).max(c.1).ceil() as usize).min(bw.saturating_sub(1));
            let y0 = a.2.min(b.2).min(c.2).floor().max(0.0) as usize;
            let y1 = (a.2.max(b.2).max(c.2).ceil() as usize).min(bh.saturating_sub(1));
            for y in y0..=y1 {
                let py = y as f32 + 0.5;
                for x in x0..=x1 {
                    let px = x as f32 + 0.5;
                    let w0 = ((b.1 - px) * (c.2 - py) - (b.2 - py) * (c.1 - px)) / area;
                    let w1 = ((c.1 - px) * (a.2 - py) - (c.2 - py) * (a.1 - px)) / area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let d = w0 * a.3 + w1 * b.3 + w2 * c.3;
                    let i = y * bw + x;
                    if d < depth[i] {
                        depth[i] = d;
                        color[i] = rgb;
                        normal[i] = nrm;
                        owner[i] = mi as u32;
                    }
                }
            }
        }
    }

    // Lines: a jump in depth or a fold within a mesh, and wherever one mesh meets another or
    // the background.
    let jump = 3.0 / scale * SS as f32 + depth_range * 0.02;
    let line = |i: usize, j: usize| -> f32 {
        match (owner[i], owner[j]) {
            (u32::MAX, u32::MAX) => 1.0,
            (a, b) if a != b => 0.35,
            _ if (depth[i] - depth[j]).abs() > jump => 0.35,
            _ if normal[i].dot(normal[j]) < 0.85 => 0.6,
            _ => 1.0,
        }
    };
    let mut big = vec![[0.0f32; 3]; n];
    let bg = BACKGROUND.map(f32::from);
    for y in 0..bh {
        for x in 0..bw {
            let i = y * bw + x;
            let mut k = 1.0f32;
            if x + 1 < bw {
                k = k.min(line(i, i + 1));
            }
            if y + 1 < bh {
                k = k.min(line(i, i + bw));
            }
            let c = if owner[i] == u32::MAX { bg } else { color[i] };
            // An outline against the background darkens the background side too.
            let edge = if owner[i] == u32::MAX && k < 1.0 { [60.0; 3] } else { c.map(|v| v * k) };
            big[i] = if owner[i] == u32::MAX && k >= 1.0 { bg } else { edge };
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.0f32; 3];
            for dy in 0..SS {
                for dx in 0..SS {
                    let p = big[(y * SS + dy) * bw + x * SS + dx];
                    for c in 0..3 {
                        sum[c] += p[c];
                    }
                }
            }
            let o = (y * w + x) * 3;
            for c in 0..3 {
                out[o + c] = (sum[c] / (SS * SS) as f32).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box from `lo` to `hi` as 12 triangles.
    fn cube(lo: [f32; 3], hi: [f32; 3]) -> (Vec<f32>, Vec<u32>) {
        let mut points = Vec::new();
        for i in 0..8 {
            points.extend([if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }]);
        }
        let quads = [[0, 1, 3, 2], [4, 5, 7, 6], [0, 1, 5, 4], [2, 3, 7, 6], [0, 2, 6, 4], [1, 3, 7, 5]];
        let triangles = quads.iter().flat_map(|q| [q[0], q[1], q[2], q[0], q[2], q[3]]).collect();
        (points, triangles)
    }

    fn at(rgb: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
        let i = (y * w + x) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    }

    #[test]
    fn nothing_is_the_background() {
        assert_eq!(draw(&[], 8, 4), BACKGROUND.repeat(32));
    }

    #[test]
    fn a_box_fills_the_middle_shaded_with_its_outline() {
        let (p, t) = cube([0.0; 3], [10.0; 3]);
        let (w, h) = (80, 60);
        let rgb = draw(&[Mesh { points: &p, triangles: &t, color: [200, 200, 200], over: false }], w, h);
        assert_eq!(at(&rgb, w, 0, 0), BACKGROUND, "the corner is empty");
        let mid = at(&rgb, w, w / 2, h / 2);
        assert_ne!(mid, BACKGROUND, "the box is in the middle");
        // The top (facing up) and the two sides seen are lit differently.
        let top = at(&rgb, w, w / 2, h / 4);
        let left = at(&rgb, w, w / 3, h * 2 / 3);
        assert_ne!(top, left);
        // Somewhere along the middle row, going outwards, is the dark outline.
        let darkest = (0..w).map(|x| at(&rgb, w, x, h / 2)[0]).min().unwrap();
        assert!(darkest < 120, "{darkest}");
    }

    #[test]
    fn what_was_added_shows_on_the_part_it_lies_on() {
        // The part is 20 long; its last 10 were added: the added box shares its outer faces.
        let (p, t) = cube([0.0; 3], [20.0, 10.0, 10.0]);
        let (pa, ta) = cube([10.0, 0.0, 0.0], [20.0, 10.0, 10.0]);
        let (w, h) = (120, 80);
        let rgb = draw(
            &[Mesh { points: &p, triangles: &t, color: PART, over: false }, Mesh { points: &pa, triangles: &ta, color: ADDED, over: true }],
            w,
            h,
        );
        let greenish = rgb.as_chunks::<3>().0.iter().filter(|c| i32::from(c[1]) > i32::from(c[0]) + 40 && i32::from(c[1]) > i32::from(c[2]) + 40).count();
        assert!(greenish > w * h / 20, "the added half is green: {greenish} pixels");
    }

    #[test]
    fn colours_are_picked_by_name_every_time_alike() {
        assert_eq!(part_color("Body"), part_color("Body"));
    }
}
