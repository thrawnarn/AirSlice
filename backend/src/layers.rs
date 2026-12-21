//! Variable layer height: a layer height profile worked out from the model's
//! slopes, as OrcaSlicer's "Adaptive" button in the variable layer height
//! tool does (`Slicing.cpp` `layer_height_profile_adaptive`, `SlicingAdaptive.cpp`,
//! OrcaSlicer 2.4.2). Its command line can't make one, but it slices with a
//! profile found in the project (`Metadata/layer_heights_profile.txt`).
//!
//! The profile is a flat list of (z, layer height) pairs from z = 0, the
//! object's bottom after its first instance's turn and scale. OrcaSlicer drops
//! a profile whose last z isn't the object's height (within 0.001 mm).

/// Orca's `LAYER_HEIGHT_CHANGE_STEP`: one layer differs from the one below by at most this.
const CHANGE_STEP: f64 = 0.04;
/// Orca's `EPSILON`.
const EPSILON: f64 = 1e-4;
/// Resolution of the height lookup, mm.
const BIN: f64 = 0.001;

/// How fine to go: the quality factor of Orca's tool (0 = finest, 1 = fastest).
pub fn quality(mode: &str) -> Option<f32> {
    match mode {
        "detail" => Some(0.15),
        "balanced" => Some(0.5),
        "fast" => Some(0.85),
        _ => None,
    }
}

/// Layer heights the profile works with, mm.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub first: f64,
    pub layer: f64,
    pub min: f64,
    pub max: f64,
}

impl Limits {
    /// Sane values whatever the profiles say.
    pub fn new(first: Option<f64>, layer: Option<f64>, min: Option<f64>, max: Option<f64>) -> Limits {
        let pos = |v: Option<f64>| v.filter(|v| v.is_finite() && *v > 0.0);
        let layer = pos(layer).unwrap_or(0.2);
        let min = pos(min).unwrap_or(0.08).min(layer);
        let max = pos(max).unwrap_or(0.28).max(layer);
        Limits { first: pos(first).unwrap_or(layer), layer, min, max }
    }
}

/// One triangle as the profile sees it.
#[derive(Debug, Clone, Copy)]
pub struct Face {
    pub z_min: f32,
    pub z_max: f32,
    /// |normal.z| and the normal's horizontal length.
    pub n_cos: f32,
    pub n_sin: f32,
}

impl Face {
    pub fn of(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<Face> {
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if !len.is_finite() || len < 1e-12 {
            return None;
        }
        Some(Face {
            z_min: a[2].min(b[2]).min(c[2]),
            z_max: a[2].max(b[2]).max(c[2]),
            n_cos: (n[2] / len).abs(),
            n_sin: ((n[0] * n[0] + n[1] * n[1]).sqrt() / len),
        })
    }

    /// Orca's `layer_height_from_slope` (Vojtěch's triangle area metric, clamped at 90°).
    fn height(&self, deviation: f64) -> f64 {
        let slope = if self.n_cos > 1e-5 { 1.44 * deviation * (self.n_sin as f64 / self.n_cos as f64).sqrt() } else { f64::MAX };
        (deviation / 0.184).min(slope)
    }
}

/// Minimum over ranges of bins, read at single bins (a segment tree that
/// only takes range updates and point queries).
struct MinTree {
    size: usize,
    tags: Vec<f64>,
}

impl MinTree {
    fn new(bins: usize) -> MinTree {
        let size = bins.next_power_of_two().max(1);
        MinTree { size, tags: vec![f64::MAX; 2 * size] }
    }

    /// Bins lo..hi (exclusive) take at most `v`.
    fn update(&mut self, lo: usize, hi: usize, v: f64) {
        let (mut l, mut r) = (lo.min(self.size) + self.size, hi.min(self.size) + self.size);
        while l < r {
            if l & 1 == 1 {
                self.tags[l] = self.tags[l].min(v);
                l += 1;
            }
            if r & 1 == 1 {
                r -= 1;
                self.tags[r] = self.tags[r].min(v);
            }
            l /= 2;
            r /= 2;
        }
    }

    fn get(&self, bin: usize) -> f64 {
        let mut i = bin.min(self.size - 1) + self.size;
        let mut v = f64::MAX;
        while i >= 1 {
            v = v.min(self.tags[i]);
            i /= 2;
        }
        v
    }
}

fn bin(z: f64) -> usize {
    (z / BIN).floor().max(0.0) as usize
}

/// The adaptive profile of an object `height` mm tall (faces with z from 0).
pub fn adaptive(faces: &[Face], height: f64, lim: Limits, quality: f32) -> Vec<f64> {
    let q = quality.clamp(0.0, 1.0) as f64;
    let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let deviation = if q < 0.5 { lerp(lim.min, lim.layer, 2.0 * q) } else { lerp(lim.max, lim.layer, 2.0 * (1.0 - q)) };

    let mut faces: Vec<(f64, f64, f64)> = faces
        .iter()
        .map(|f| (f.z_min as f64, f.z_max as f64, f.height(deviation)))
        .filter(|f| f.2 < lim.max)
        .collect();
    faces.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    // Faces that span a height: zmin < z and zmax >= z + EPSILON.
    let mut tree = MinTree::new(bin(height) + 2);
    for &(lo, hi, h) in &faces {
        if hi - lo > EPSILON {
            tree.update(bin(lo) + 1, bin(hi - EPSILON) + 1, h);
        }
    }

    let mut profile = vec![0.0, lim.first, lim.first, lim.first];
    let mut z = lim.first;
    let mut next = 0usize;
    while z + EPSILON < height {
        // The faces crossing the layer's bottom.
        let mut h = lim.max.min(tree.get(bin(z))).max(lim.min);
        // Faces starting within the layer. Also those just below its bottom:
        // the tree knows a face from the bin after the one it starts in, so
        // one starting in z's own bin (0.001 mm, rounding is enough) is in neither.
        while next < faces.len() && faces[next].0 < z - BIN {
            next += 1;
        }
        if h > lim.min {
            let mut i = next;
            while i < faces.len() && faces[i].0 < z + h {
                let (lo, hi, fh) = faces[i];
                i += 1;
                if hi < z + EPSILON {
                    continue;
                }
                let gap = lo - z;
                if fh < gap {
                    h = gap;
                } else if fh < h {
                    h = fh;
                }
            }
            h = h.max(lim.min);
        }
        let last = profile[profile.len() - 1];
        if h > last + CHANGE_STEP {
            h = last + CHANGE_STEP;
        } else if h < last - CHANGE_STEP {
            h = last - CHANGE_STEP;
        }
        profile.extend([z, h]);
        z += h;
    }
    let gap = height - profile[profile.len() - 2];
    if gap > 0.0 {
        profile.extend([height, gap.clamp(lim.min, lim.max)]);
    }
    profile
}

/// `Metadata/layer_heights_profile.txt`: one line per object, by its
/// 1-based place among the project's objects (the order their build items
/// first name them). Objects without a profile are left out.
pub fn profile_file(profiles: &[Option<Vec<f64>>]) -> String {
    let mut out = String::new();
    for (i, p) in profiles.iter().enumerate() {
        let Some(p) = p else { continue };
        let values: Vec<String> = p.iter().map(|v| format!("{v:.6}")).collect();
        out.push_str(&format!("object_id={}|{}\n", i + 1, values.join(";")));
    }
    out
}

/// Layer count and range of heights of a profile, for the job log.
pub fn summary(p: &[f64]) -> (usize, f64, f64) {
    let hs: Vec<f64> = p.chunks(2).skip(2).map(|c| c[1]).collect();
    let lo = hs.iter().copied().fold(f64::MAX, f64::min);
    let hi = hs.iter().copied().fold(0.0, f64::max);
    (hs.len() + 1, if hs.is_empty() { 0.0 } else { lo }, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIM: Limits = Limits { first: 0.2, layer: 0.2, min: 0.08, max: 0.28 };

    /// A cone standing on its base: radius `r`, height `h`, `n` sides.
    fn cone(r: f32, h: f32, n: usize) -> Vec<Face> {
        let mut out = Vec::new();
        for i in 0..n {
            let a = std::f32::consts::TAU * i as f32 / n as f32;
            let b = std::f32::consts::TAU * (i + 1) as f32 / n as f32;
            let p1 = [r * a.cos(), r * a.sin(), 0.0];
            let p2 = [r * b.cos(), r * b.sin(), 0.0];
            out.extend(Face::of([0.0, 0.0, h], p1, p2));
            out.extend(Face::of([0.0, 0.0, 0.0], p2, p1));
        }
        out
    }

    /// A box with vertical walls.
    fn tower(h: f32) -> Vec<Face> {
        let (a, b, c, d) = ([0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]);
        let mut out = Vec::new();
        for (p, q) in [(a, b), (b, c), (c, d), (d, a)] {
            out.extend(Face::of([p[0], p[1], 0.0], [q[0], q[1], 0.0], [q[0], q[1], h]));
            out.extend(Face::of([p[0], p[1], 0.0], [q[0], q[1], h], [p[0], p[1], h]));
        }
        out.extend(Face::of([0.0, 0.0, h], [10.0, 0.0, h], [10.0, 10.0, h]));
        out
    }

    fn check_shape(p: &[f64], height: f64) {
        assert_eq!(p.len() % 2, 0);
        assert_eq!(&p[..4], &[0.0, 0.2, 0.2, 0.2]);
        assert!((p[p.len() - 2] - height).abs() < 1e-9, "ends at the top");
        for w in p.chunks(2).collect::<Vec<_>>().windows(2) {
            assert!(w[1][0] >= w[0][0], "z goes up");
        }
        for c in p.chunks(2) {
            assert!((LIM.min - 1e-9..=LIM.max + 1e-9).contains(&c[1]), "{c:?}");
        }
    }

    #[test]
    fn vertical_walls_get_thick_layers() {
        let p = adaptive(&tower(20.0), 20.0, LIM, 0.5);
        check_shape(&p, 20.0);
        let (layers, _, hi) = summary(&p);
        assert!((hi - 0.28).abs() < 1e-9);
        // Ramps up 0.04 per layer, then 0.28 throughout.
        assert!(layers < 20.0f64.div_euclid(0.28) as usize + 6, "{layers}");
    }

    #[test]
    fn a_shallow_slope_gets_thin_layers() {
        // 20 mm radius, 5 mm tall: about 14° from flat.
        let flat = adaptive(&cone(20.0, 5.0, 64), 5.0, LIM, 0.5);
        check_shape(&flat, 5.0);
        let (_, lo, _) = summary(&flat);
        assert!((lo - 0.08).abs() < 1e-9, "{lo}");
        // A steep cone (5 mm radius, 40 mm tall) can use thicker layers.
        let steep = adaptive(&cone(5.0, 40.0, 64), 40.0, LIM, 0.5);
        check_shape(&steep, 40.0);
        let mid: Vec<f64> = steep.chunks(2).filter(|c| c[0] > 5.0 && c[0] < 35.0).map(|c| c[1]).collect();
        assert!(mid.iter().all(|h| *h > 0.2), "{mid:?}");
    }

    #[test]
    fn quality_changes_the_layer_count() {
        let faces = cone(20.0, 8.0, 64);
        let fine = summary(&adaptive(&faces, 8.0, LIM, quality("detail").unwrap())).0;
        let mid = summary(&adaptive(&faces, 8.0, LIM, quality("balanced").unwrap())).0;
        let fast = summary(&adaptive(&faces, 8.0, LIM, quality("fast").unwrap())).0;
        assert!(fine > mid && mid > fast, "{fine} {mid} {fast}");
    }

    #[test]
    fn heights_change_gradually() {
        let p = adaptive(&cone(20.0, 10.0, 64).into_iter().chain(tower(30.0)).collect::<Vec<_>>(), 30.0, LIM, 0.5);
        let hs: Vec<f64> = p.chunks(2).map(|c| c[1]).collect();
        for w in hs.windows(2).take(hs.len() - 2) {
            assert!((w[1] - w[0]).abs() <= CHANGE_STEP + 1e-9, "{w:?}");
        }
    }

    #[test]
    fn a_slope_starting_at_a_layer_is_seen() {
        // Walls, then a nearly flat slope from `s` up: whatever `s` is, the
        // first layer that reaches it is already getting thinner.
        for i in 0..3000 {
            let s = 5.0 + i as f32 * 0.001;
            let mut faces = tower(s);
            faces.extend(Face::of([0.0, 0.0, s], [40.0, 0.0, s], [0.0, 40.0, s + 2.0]));
            let p = adaptive(&faces, s as f64 + 2.0, LIM, 0.5);
            let layers: Vec<(f64, f64)> = p.chunks(2).map(|c| (c[0], c[1])).collect();
            let at = layers.iter().position(|(z, _)| *z >= s as f64 - BIN).unwrap();
            assert!(layers[at].1 <= layers[at - 1].1 - CHANGE_STEP + 1e-6 || layers[at].1 <= LIM.min + 1e-6, "{s}: {:?}", &layers[at - 1..=at]);
        }
    }

    #[test]
    fn file_format() {
        let text = profile_file(&[Some(vec![0.0, 0.2, 0.2, 0.2, 1.0, 0.28]), None, Some(vec![0.0, 0.2, 0.2, 0.2, 0.5, 0.1])]);
        assert_eq!(
            text,
            "object_id=1|0.000000;0.200000;0.200000;0.200000;1.000000;0.280000\nobject_id=3|0.000000;0.200000;0.200000;0.200000;0.500000;0.100000\n"
        );
    }

    #[test]
    fn limits_stay_sane() {
        let l = Limits::new(None, Some(0.32), Some(0.08), Some(0.28));
        assert_eq!((l.first, l.layer, l.min, l.max), (0.32, 0.32, 0.08, 0.32));
        let l = Limits::new(Some(f64::NAN), None, Some(-1.0), None);
        assert_eq!((l.first, l.layer, l.min, l.max), (0.2, 0.2, 0.08, 0.28));
    }
}
