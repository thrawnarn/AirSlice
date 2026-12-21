//! A small shaded picture of a mesh (STL/OBJ), for files kept in a
//! collection: MakerWorld models come with pictures, bare meshes don't.
//! Orthographic view from the front right and above, flat Lambert shading,
//! a z-buffer, 2× supersampling, transparent background, written as PNG.

use std::io::Write;

/// Triangles drawn at most; bigger meshes are thinned evenly (a picture
/// this small can't show the difference).
const MAX_TRIANGLES: usize = 3_000_000;
const SUPERSAMPLE: usize = 2;
/// Mid grey-blue: reads on both the light and the dark card background.
const BASE: [f32; 3] = [168.0, 178.0, 188.0];

/// Render `positions` (+ `indices`, empty = triangle soup) as a `size` × `size` PNG.
pub fn render_png(positions: &[f32], indices: &[u32], size: usize) -> anyhow::Result<Vec<u8>> {
    let tri_count = if indices.is_empty() { positions.len() / 9 } else { indices.len() / 3 };
    if tri_count == 0 {
        anyhow::bail!("no triangles");
    }
    let point = |t: usize, k: usize| -> [f32; 3] {
        let i = if indices.is_empty() { t * 3 + k } else { indices[t * 3 + k] as usize };
        let o = i * 3;
        if o + 2 < positions.len() { [positions[o], positions[o + 1], positions[o + 2]] } else { [0.0; 3] }
    };
    let step = tri_count.div_ceil(MAX_TRIANGLES).max(1);

    // View: turn around Z, then look from the front, tilted down.
    let (az, el) = ((-35f32).to_radians(), 28f32.to_radians());
    let (ca, sa, ce, se) = (az.cos(), az.sin(), el.cos(), el.sin());
    let view = |p: [f32; 3]| -> [f32; 3] {
        let x = p[0] * ca - p[1] * sa;
        let y = p[0] * sa + p[1] * ca;
        let z = p[2];
        // screen x, screen y (up), depth (into the screen)
        [x, y * se + z * ce, y * ce - z * se]
    };

    let mut lo = [f32::MAX; 2];
    let mut hi = [f32::MIN; 2];
    for t in (0..tri_count).step_by(step) {
        for k in 0..3 {
            let v = view(point(t, k));
            if !v[0].is_finite() || !v[1].is_finite() {
                continue;
            }
            lo = [lo[0].min(v[0]), lo[1].min(v[1])];
            hi = [hi[0].max(v[0]), hi[1].max(v[1])];
        }
    }
    let span = (hi[0] - lo[0]).max(hi[1] - lo[1]);
    if !span.is_finite() || span <= 0.0 {
        anyhow::bail!("the mesh has no size");
    }
    let n = size * SUPERSAMPLE;
    let scale = n as f32 * 0.88 / span;
    let (cx, cy) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
    let to_px = |v: [f32; 3]| -> [f32; 3] { [n as f32 / 2.0 + (v[0] - cx) * scale, n as f32 / 2.0 - (v[1] - cy) * scale, v[2]] };

    // Light from the upper left, a little towards the viewer.
    let light = normalize([-0.45, 0.75, -0.5]);
    let mut depth = vec![f32::MAX; n * n];
    let mut shade = vec![0f32; n * n];
    for t in (0..tri_count).step_by(step) {
        let (a, b, c) = (view(point(t, 0)), view(point(t, 1)), view(point(t, 2)));
        let normal = normalize(cross(sub(b, a), sub(c, a)));
        if !normal[0].is_finite() {
            continue;
        }
        // Meshes from the wild have flipped normals: light both sides.
        let lit = 0.32 + 0.68 * dot(normal, light).abs();
        let (pa, pb, pc) = (to_px(a), to_px(b), to_px(c));
        let area = edge(pa, pb, pc);
        if area.abs() < 1e-9 {
            continue;
        }
        let x0 = pa[0].min(pb[0]).min(pc[0]).floor().max(0.0) as usize;
        let x1 = (pa[0].max(pb[0]).max(pc[0]).ceil() as usize).min(n - 1);
        let y0 = pa[1].min(pb[1]).min(pc[1]).floor().max(0.0) as usize;
        let y1 = (pa[1].max(pb[1]).max(pc[1]).ceil() as usize).min(n - 1);
        if x0 > x1 || y0 > y1 {
            continue;
        }
        for y in y0..=y1 {
            for x in x0..=x1 {
                let p = [x as f32 + 0.5, y as f32 + 0.5, 0.0];
                let (w0, w1, w2) = (edge(pb, pc, p) / area, edge(pc, pa, p) / area, edge(pa, pb, p) / area);
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let d = w0 * pa[2] + w1 * pb[2] + w2 * pc[2];
                let i = y * n + x;
                if d < depth[i] {
                    depth[i] = d;
                    shade[i] = lit;
                }
            }
        }
    }

    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let (mut sum, mut covered) = (0f32, 0usize);
            for sy in 0..SUPERSAMPLE {
                for sx in 0..SUPERSAMPLE {
                    let i = (y * SUPERSAMPLE + sy) * n + x * SUPERSAMPLE + sx;
                    if depth[i] < f32::MAX {
                        sum += shade[i];
                        covered += 1;
                    }
                }
            }
            if covered == 0 {
                continue;
            }
            let l = sum / covered as f32;
            let o = (y * size + x) * 4;
            for k in 0..3 {
                rgba[o + k] = (BASE[k] * l).clamp(0.0, 255.0) as u8;
            }
            rgba[o + 3] = (255 * covered / (SUPERSAMPLE * SUPERSAMPLE)) as u8;
        }
    }
    encode_png(&rgba, size, size)
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn normalize(a: [f32; 3]) -> [f32; 3] {
    let l = dot(a, a).sqrt();
    [a[0] / l, a[1] / l, a[2] / l]
}
fn edge(a: [f32; 3], b: [f32; 3], p: [f32; 3]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for data in chunks {
        for &b in *data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(kind);
    out.extend(data);
    out.extend(crc32(&[kind, data]).to_be_bytes());
}

/// 8-bit RGBA PNG.
pub fn encode_png(rgba: &[u8], width: usize, height: usize) -> anyhow::Result<Vec<u8>> {
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for row in rgba.chunks(width * 4) {
        raw.push(0); // no filter
        raw.extend(row);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&raw)?;
    let idat = z.finish()?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend((width as u32).to_be_bytes());
    ihdr.extend((height as u32).to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_png_spec() {
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
    }

    #[test]
    fn renders_a_cube() {
        // 12 triangles of a 10 mm cube, as soup.
        let v = |x: f32, y: f32, z: f32| [x * 10.0, y * 10.0, z * 10.0];
        let quads = [
            [v(0., 0., 0.), v(1., 0., 0.), v(1., 1., 0.), v(0., 1., 0.)],
            [v(0., 0., 1.), v(1., 0., 1.), v(1., 1., 1.), v(0., 1., 1.)],
            [v(0., 0., 0.), v(1., 0., 0.), v(1., 0., 1.), v(0., 0., 1.)],
            [v(0., 1., 0.), v(1., 1., 0.), v(1., 1., 1.), v(0., 1., 1.)],
            [v(0., 0., 0.), v(0., 1., 0.), v(0., 1., 1.), v(0., 0., 1.)],
            [v(1., 0., 0.), v(1., 1., 0.), v(1., 1., 1.), v(1., 0., 1.)],
        ];
        let mut p = Vec::new();
        for q in quads {
            for i in [0, 1, 2, 0, 2, 3] {
                p.extend(q[i]);
            }
        }
        let png = render_png(&p, &[], 64).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(render_png(&[], &[], 64).is_err());
    }
}
