//! Object panning in the Dolby Atmos room, after ETSI TS 103 448 (the AC-4
//! consumer object renderer, which shares its object metadata model with
//! TrueHD): point, size and divergence panners, snap, zone constraints,
//! disabled elevation and trim.
//!
//! The panners, snap targets, zone classes and trim are ported from
//! SpatialAudioBridge (https://github.com/kristofferR/SpatialAudioBridge,
//! Rust/SpatialAudioCore/src/render.rs and decode.rs at fb8f48c),
//! by the SpatialAudioBridge authors (kristofferR), Apache License 2.0
//! (LICENSES/SpatialAudioBridge-Apache-2.0.txt). Changed here: targets and
//! zone classes from the layout's directions, rows merged, zones that leave
//! no speaker fall back to all. Their
//! panner targets are the 7.1.4 and 9.1.6 tables of TS 103 448; here every
//! speaker of an arbitrary layout gets one from its direction, by a rule
//! that gives those tables' values for speakers at the nominal directions.

use std::f32::consts::FRAC_PI_2;

use truehd::structs::oamd::TrimElement;

use crate::layout::Layout;

// Speaker classes for zone constraints and elevation (TS 103 448 tables 4 and 5).
const FRONT: u8 = 1;
const CENTRE: u8 = 2;
const WIDE: u8 = 4;
const SIDE: u8 = 8;
const BACK: u8 = 16;
const ELEVATED: u8 = 32;

/// Snap locations: the 22.2 panner targets of TS 103 448 table A.9.
const SNAP_TARGETS: [([f32; 3], u8); 22] = [
    ([0., 0., 0.], FRONT),
    ([1., 0., 0.], FRONT),
    ([0.5, 0., 0.], CENTRE),
    ([0., 0.5, 0.], SIDE),
    ([1., 0.5, 0.], SIDE),
    ([0., 1., 0.], BACK),
    ([1., 1., 0.], BACK),
    ([0.25, 0.25, 1.], ELEVATED),
    ([0.75, 0.25, 1.], ELEVATED),
    ([0.25, 0.75, 1.], ELEVATED),
    ([0.75, 0.75, 1.], ELEVATED),
    ([0.25, 0.5, 1.], ELEVATED),
    ([0.75, 0.5, 1.], ELEVATED),
    ([0.5, 0.25, 1.], ELEVATED),
    ([0.5, 0.75, 1.], ELEVATED),
    ([0.5, 0.5, 1.], ELEVATED),
    ([0., 0., -1.], ELEVATED),
    ([1., 0., -1.], ELEVATED),
    ([0.5, 0., -1.], ELEVATED),
    ([0.5, 1., 0.], BACK),
    ([0., 0.2929, 0.], WIDE),
    ([1., 0.2929, 0.], WIDE),
];

/// Speaker classes excluded by `zone_constraints_idx` and `b_enable_elevation`.
fn excluded(zone: u8, elevation: bool) -> u8 {
    let zone = match zone {
        1 => BACK,
        2 => SIDE | WIDE,
        3 => FRONT | WIDE | SIDE,
        4 => SIDE | WIDE | BACK,
        5 => FRONT | CENTRE | WIDE,
        _ => 0,
    };
    if elevation { zone } else { zone | ELEVATED }
}

/// Mid-layer speakers other than the front three, and top speakers, left after zone
/// constraints. They select the trim configuration (TS 103 448 table 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrimLayout {
    pub mid: usize,
    pub top: usize,
}

impl TrimLayout {
    /// Trim configuration index, 8 for full 7.1.4 and 9.1.6.
    pub fn index(self) -> usize {
        let row = match self.mid {
            0 => 0,
            1..=3 => 1,
            _ => 2,
        };
        let column = match self.top {
            0 => 0,
            1..=2 => 3,
            _ => 6,
        };
        row + column
    }

    /// Default trim in decibels at a preprocessed position (pseudocode 16).
    pub fn default_db(self, [_, y, z]: [f32; 3]) -> f32 {
        let fraction = |count: usize| (count as f32 / 4.).min(1.);
        let max_trim = (-4.5 + 3. * fraction(self.mid) + 1.5 * fraction(self.top)).min(0.);
        let depth = (y / 0.6).clamp(0., 1.);
        let height = ((z.abs() - 0.2) / 0.8).clamp(0., 1.);
        max_trim * (depth + height).clamp(0., 1.)
    }
}

/// Atmos object metadata in TS 103 448 room coordinates: x from left to right and y from
/// front to back in [0, 1], z from the bed plane to the ceiling in [-1, 1].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Object {
    pub position: [f32; 3],
    /// Width, depth and height in [0, 1].
    pub size: [f32; 3],
    pub divergence: f32,
    pub snap: bool,
    /// `zone_constraints_idx` in [0, 5].
    pub zone: u8,
    pub elevation: bool,
}

/// Rows of speakers closer than this in y pan as one row, so that the
/// separable panner works on layouts measured off the nominal directions.
const ROW: f32 = 0.1;

pub struct Room {
    /// Output channel, panner target and zone class of each speaker except LFE.
    targets: Vec<(usize, [f32; 3], u8)>,
    /// Snap locations in the order TS 103 448 clause 5.1.4.2 breaks ties.
    snap: Vec<([f32; 3], u8)>,
    output_count: usize,
}

impl Room {
    pub fn new(layout: &Layout) -> Self {
        let mut speakers: Vec<(usize, &str, [f32; 3])> = layout
            .speakers
            .iter()
            .enumerate()
            .filter(|(_, speaker)| !speaker.lfe)
            .map(|(channel, speaker)| (channel, speaker.name.as_str(), target(speaker.direction)))
            .collect();
        let mut targets: Vec<(usize, [f32; 3], u8)> =
            speakers.iter().map(|&(channel, _, pos)| (channel, pos, 0)).collect();
        merge_rows(&mut targets);
        for ((_, name, _), (_, pos, zone_class)) in speakers.drain(..).zip(&mut targets) {
            *zone_class = speaker_class(name, *pos);
        }
        let mut snap = SNAP_TARGETS.to_vec();
        // Centre, then descending z, descending y and ascending x.
        let first = |p: &[f32; 3]| [[0.5, 0., 0.], [0.5, 0., 1.], [0.5, 0., -1.]].iter().position(|f| f == p);
        snap.sort_by(|(a, _), (b, _)| {
            let rank = |p: &[f32; 3]| first(p).unwrap_or(3);
            rank(a)
                .cmp(&rank(b))
                .then(b[2].total_cmp(&a[2]))
                .then(b[1].total_cmp(&a[1]))
                .then(a[0].total_cmp(&b[0]))
        });
        Self {
            targets,
            snap,
            output_count: layout.speakers.len(),
        }
    }

    /// Metadata preprocessing (TS 103 448 clauses 5.1.3 and 5.1.4): elevation, then snap.
    pub fn preprocess(&self, mut object: Object) -> Object {
        if !object.elevation {
            object.position[2] = 0.;
        }
        if object.snap {
            let excluded = excluded(object.zone, object.elevation);
            let distance = |(p, _): &&([f32; 3], u8)| {
                let d = [0, 1, 2].map(|i| (object.position[i] - p[i]).powi(2));
                d[0] / 16. + 4. * d[1] + 32. * d[2]
            };
            if let Some((position, _)) = self
                .snap
                .iter()
                .filter(|(_, class)| class & excluded == 0)
                .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            {
                object.position = *position;
            }
            object.size = [0.; 3];
            object.divergence = 0.;
        }
        object
    }

    /// Speaker counts selecting an object's trim configuration, after its zone constraints.
    pub fn trim_layout(&self, object: &Object) -> TrimLayout {
        let excluded = excluded(object.zone, object.elevation);
        let count = |classes: u8| {
            let included = |class: &u8| class & classes != 0 && class & excluded == 0;
            self.targets.iter().filter(|(_, _, class)| included(class)).count()
        };
        TrimLayout {
            mid: count(WIDE | SIDE | BACK),
            top: count(ELEVATED),
        }
    }

    /// Source panner (TS 103 448 clause 5.2) for preprocessed metadata: one
    /// gain per output channel, LFE silent.
    pub fn gains(&self, object: &Object) -> Vec<f32> {
        let excluded = excluded(object.zone, object.elevation);
        let mut allowed: Vec<_> = self.targets.iter().filter(|(_, _, class)| class & excluded == 0).collect();
        if allowed.is_empty() {
            // A zone that excludes every speaker of a small layout.
            allowed = self.targets.iter().collect();
        }
        let (channels, targets): (Vec<usize>, Vec<[f32; 3]>) = allowed.iter().map(|(c, p, _)| (*c, *p)).unzip();
        let gains = if object.divergence > 0. {
            divergence(&targets, object)
        } else if object.size.iter().any(|s| *s > 0.) {
            size(&targets, object)
        } else {
            point(&targets, object.position)
        };
        let mut result = vec![0.; self.output_count];
        for (channel, gain) in channels.into_iter().zip(gains) {
            result[channel] = gain;
        }
        result
    }
}

/// Panner target of a speaker in `direction` (+X right, +Y front, +Z up).
/// Speakers more than 20 degrees up go on the ceiling, inset from the walls
/// by half their angle from the zenith (a quarter of the room at 45
/// degrees); the others on the walls. On the walls the front speakers' 30
/// degrees map to the room's front corners and 90 stays at the side.
fn target([right, front, up]: [f64; 3]) -> [f32; 3] {
    let azimuth = right.atan2(front).to_degrees();
    let elevation = up.clamp(-1.0, 1.0).asin().to_degrees();
    let (z, inset, corner) = if elevation > 20.0 {
        (1.0, 0.5 * (90.0 - elevation) / 90.0, azimuth.abs())
    } else {
        let a = azimuth.abs();
        let corner = match a {
            a if a <= 30.0 => a * 45.0 / 30.0,
            a if a <= 90.0 => 45.0 + (a - 30.0) * 45.0 / 60.0,
            a => a,
        };
        (if elevation < -20.0 { -1.0 } else { 0.0 }, 0.5, corner)
    };
    let angle = corner.copysign(azimuth).to_radians();
    let (sin, cos) = angle.sin_cos();
    let scale = sin.abs().max(cos.abs());
    let [x, y] = [0.5 + inset * sin / scale, 0.5 - inset * cos / scale];
    [x, y, z].map(|v| (v * 1e4).round() as f32 / 1e4)
}

fn speaker_class(name: &str, pos: [f32; 3]) -> u8 {
    if pos[2] != 0. {
        return ELEVATED;
    }
    match crate::layout::canonical(name) {
        "FC" => CENTRE,
        "FL" | "FR" | "FLC" | "FRC" => FRONT,
        "Lw" | "Rw" => WIDE,
        "Ls" | "Rs" => SIDE,
        "Lb" | "Rb" | "Cs" => BACK,
        _ => class(pos),
    }
}

fn class([x, y, z]: [f32; 3]) -> u8 {
    match () {
        _ if z != 0. => ELEVATED,
        _ if y < 0.05 && (x - 0.5).abs() < 0.05 => CENTRE,
        _ if y < 0.05 => FRONT,
        _ if y < 0.4 => WIDE,
        _ if y < 0.8 => SIDE,
        _ => BACK,
    }
}

/// Gives speakers of one plane whose y differ by less than `ROW` their mean y.
fn merge_rows(targets: &mut [(usize, [f32; 3], u8)]) {
    let mut order: Vec<usize> = (0..targets.len()).collect();
    order.sort_by(|a, b| {
        let (pa, pb) = (targets[*a].1, targets[*b].1);
        pa[2].total_cmp(&pb[2]).then(pa[1].total_cmp(&pb[1]))
    });
    let mut start = 0;
    for end in 1..=order.len() {
        let breaks = end == order.len() || {
            let (prev, next) = (targets[order[end - 1]].1, targets[order[end]].1);
            prev[2] != next[2] || next[1] - prev[1] >= ROW
        };
        if breaks {
            let group = &order[start..end];
            let mean = group.iter().map(|i| targets[*i].1[1]).sum::<f32>() / group.len() as f32;
            for i in group {
                targets[*i].1[1] = mean;
            }
            start = end;
        }
    }
}

fn sign(value: f32) -> i8 {
    i8::from(value > 0.) - i8::from(value < 0.)
}

/// Gain of the target at `this` along one axis, given the coordinates of the targets that
/// share its plane or row (TS 103 448 pseudocode 4 to 6).
fn axis(this: f32, others: impl Iterator<Item = f32>, position: f32) -> f32 {
    let other = if this >= position {
        others.filter(|v| *v < this).reduce(f32::max)
    } else {
        others.filter(|v| *v > this).reduce(f32::min)
    };
    match other {
        None => 1.,
        Some(other) if sign(other - position) == sign(this - position) => 0.,
        Some(other) => ((this - position) / (other - this) * FRAC_PI_2)
            .cos()
            .max(0.),
    }
}

fn same(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.001
}

fn pan_z(targets: &[[f32; 3]], z: f32) -> Vec<f32> {
    let planes = || targets.iter().map(|t| t[2]);
    targets.iter().map(|t| axis(t[2], planes(), z)).collect()
}

fn pan_y(targets: &[[f32; 3]], y: f32) -> Vec<f32> {
    let gain = |t: &[f32; 3]| {
        let plane = targets.iter().filter(|o| same(o[2], t[2]));
        axis(t[1], plane.map(|o| o[1]), y)
    };
    targets.iter().map(gain).collect()
}

fn pan_x(targets: &[[f32; 3]], x: f32) -> Vec<f32> {
    let gain = |t: &[f32; 3]| {
        let row = targets
            .iter()
            .filter(|o| same(o[2], t[2]) && same(o[1], t[1]));
        axis(t[0], row.map(|o| o[0]), x)
    };
    targets.iter().map(gain).collect()
}

/// Point source panner (pseudocode 3): unit power over at most eight speakers.
fn point(targets: &[[f32; 3]], [x, y, z]: [f32; 3]) -> Vec<f32> {
    let (gx, gy, gz) = (pan_x(targets, x), pan_y(targets, y), pan_z(targets, z));
    (0..targets.len()).map(|j| gx[j] * gy[j] * gz[j]).collect()
}

fn normalized<T: Into<f64> + Copy>(gains: &[T]) -> Vec<f64> {
    let total = gains
        .iter()
        .map(|g| (*g).into().powi(2))
        .sum::<f64>()
        .sqrt();
    gains
        .iter()
        .map(|g| (*g).into() / total.max(1e-5))
        .collect()
}

/// Divergence panner (pseudocode 15): two sources spread along x, kept inside the room.
fn divergence(targets: &[[f32; 3]], object: &Object) -> Vec<f32> {
    let [x, y, z] = object.position;
    let spread = object.divergence.min((1. - (x - 0.5).abs() * 2.).max(0.));
    let (left, right) = (
        pan_x(targets, x - spread / 2.),
        pan_x(targets, x + spread / 2.),
    );
    let (gy, gz) = (pan_y(targets, y), pan_z(targets, z));
    let gains: Vec<f32> = (0..targets.len())
        .map(|j| gz[j] * gy[j] * (left[j] + right[j]))
        .collect();
    normalized(&gains).into_iter().map(|g| g as f32).collect()
}

/// Maps object width to the size panner's scale (pseudocode 7).
fn size_scale(width: f64) -> f64 {
    match width {
        w if w < 1e-5 => 0.,
        w if w <= 0.2 => 1.5 * w,
        w if w <= 0.5 => 7. / 3. * w - 1. / 6.,
        w if w <= 0.75 => 3.2 * w - 0.6,
        w => 4. * w - 1.2,
    }
}

/// Weight of a virtual source at `a` for an object at `b` of size `c` (pseudocode 8).
fn weight(a: f64, b: f64, c: f64) -> f64 {
    if c > 0. {
        10f64.powf(-(1.5 * (a - b) / c).powi(4))
    } else {
        0.
    }
}

/// Distance-based fade near the room boundaries (pseudocode 13).
fn fade(position: f64, size: f64, min: f64) -> f64 {
    let distance = (position - min).min(1. - position);
    if distance < size || distance < 0.2 {
        distance / size.max(0.2)
    } else {
        1.
    }
}

/// Size panner (TS 103 448 clause 5.2.3) for layouts without bottom speakers.
fn size(targets: &[[f32; 3]], object: &Object) -> Vec<f32> {
    const COUNTS: [usize; 3] = [20, 20, 8];
    let [x, y, z] = object.position.map(|p| f64::from(p).clamp(0., 1.));
    let size = object.size.map(|w| size_scale(w.into()));
    let bound = |axis: usize| size[axis].max(2. / (COUNTS[axis] - 1) as f64);
    let lb = [bound(0), bound(1), bound(2)];

    // Pseudocode 9: effective size and exponent.
    let mut sorted = size;
    sorted.sort_by(|a, b| b.total_cmp(a));
    let effective = 2. / 3. * sorted[0] + 2. / 9. * sorted[1] + 1. / 9. * sorted[2];
    let p = if effective > 0.5 {
        6. - (effective - 0.5) * 4. / 2.3
    } else {
        6.
    };

    // Pseudocode 10: weighted sums over equidistant virtual sources per axis.
    let pans: [&dyn Fn(f32) -> Vec<f32>; 3] =
        [&|v| pan_x(targets, v), &|v| pan_y(targets, v), &|v| {
            pan_z(targets, v)
        }];
    let w: Vec<Vec<f64>> = (0..3)
        .map(|axis| {
            let mut sums = vec![0.; targets.len()];
            for s in 0..COUNTS[axis] {
                let v = s as f64 / (COUNTS[axis] - 1) as f64;
                let weight = weight(v, [x, y, z][axis], lb[axis]);
                for (sum, gain) in sums.iter_mut().zip(pans[axis](v as f32)) {
                    *sum += (f64::from(gain) * weight).powf(p);
                }
            }
            sums
        })
        .collect();
    let inside: Vec<f64> = (0..targets.len())
        .map(|j| w[0][j] * w[1][j] * w[2][j])
        .collect();
    let inside = normalized(&inside);

    // Pseudocode 11: virtual sources on the six room boundaries, each weighted by the
    // other two axes' sums.
    let mut boundary = vec![0.; targets.len()];
    for axis in 0..3 {
        for at in [0., 1.] {
            let weight = weight(at, [x, y, z][axis], lb[axis]);
            for (j, gain) in pans[axis](at as f32).into_iter().enumerate() {
                let across = w[(axis + 1) % 3][j] * w[(axis + 2) % 3][j];
                boundary[j] += (f64::from(gain) * weight).powf(p) * across;
            }
        }
    }
    let boundary = normalized(&boundary);

    // Pseudocode 12: inside sources fade out towards the walls.
    let out = fade(x, lb[0], 0.) * fade(y, lb[1], 0.) * fade(z, lb[2], 0.);
    let sized: Vec<f64> = (0..targets.len())
        .map(|j| (boundary[j] + out * inside[j]).powf(1. / p))
        .collect();
    let sized = normalized(&sized);

    // Pseudocode 14: small objects crossfade from the point panner.
    let (alpha, beta) = if effective < 0.2 {
        let angle = effective / 0.2 * std::f64::consts::FRAC_PI_2;
        (angle.cos(), angle.sin())
    } else {
        (0., 1.)
    };
    let point = point(targets, object.position);
    let gains: Vec<f64> = (0..targets.len())
        .map(|j| alpha * f64::from(point[j]) + beta * sized[j])
        .collect();
    normalized(&gains).into_iter().map(|g| g as f32).collect()
}

/// Trim gain of an object at a preprocessed position (TS 103 448 clause 5.3). The configuration
/// follows the speakers left after zone constraints: 8 for the full layouts, where the default
/// trim is 0 dB. Without trim metadata the default trim applies. The centre trim applies only to
/// stereo, and TS 103 448 has no balance control, so balance metadata is ignored.
pub fn trim_gain(
    trim: Option<&TrimElement>,
    object: usize,
    layout: TrimLayout,
    position: [f32; 3],
) -> f32 {
    let default = layout.default_db(position);
    let decibels = match trim {
        None => default,
        Some(trim) if trim.b_disable_trim.get(object) == Some(&true) => 0.,
        Some(trim) => match (trim.global_trim_mode, &trim.trims[layout.index()]) {
            (1, _) => 0.,
            (2, Some(custom)) if custom.b_disable_trim => 0.,
            (2, Some(custom)) if !custom.b_default_trim => {
                let [_, y, z] = position;
                let surround = custom.trim_surround.unwrap_or(0.) as f32;
                let height = custom.trim_height.unwrap_or(0.) as f32;
                let front_to_back = if y >= 0.5 {
                    surround
                } else {
                    surround * 2. * y
                };
                front_to_back + height * z.abs()
            }
            _ => default,
        },
    };
    10f32.powf(decibels / 20.)
}


#[cfg(test)]
mod tests {
    use super::*;
    use openjoc_scene::SpeakerLayout;

    impl Object {
        pub fn point(position: [f32; 3]) -> Self {
            Self {
                position,
                size: [0.; 3],
                divergence: 0.,
                snap: false,
                zone: 0,
                elevation: true,
            }
        }
    }

    fn preset(name: &str) -> Layout {
        Layout::from_openjoc(&SpeakerLayout::preset(name).unwrap()).unwrap()
    }

    fn named(layout: &Layout, name: &str) -> usize {
        layout.speakers.iter().position(|s| s.name == name).unwrap()
    }

    fn target_of(room: &Room, channel: usize) -> [f32; 3] {
        room.targets.iter().find(|(c, _, _)| *c == channel).unwrap().1
    }

    fn power(gains: &[f32]) -> f32 {
        gains.iter().map(|g| g * g).sum()
    }

    fn active(gains: &[f32]) -> Vec<usize> {
        (0..gains.len()).filter(|i| gains[*i] > 1e-4).collect()
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn nominal_speakers_land_on_the_ts_103_448_targets() {
        let layout = preset("9.1.6");
        let room = Room::new(&layout);
        let expected = [
            ("FL", [0.0, 0.0, 0.0]),
            ("FC", [0.5, 0.0, 0.0]),
            ("FR", [1.0, 0.0, 0.0]),
            ("Lw", [0.0, 0.2929, 0.0]),
            ("Ls", [0.0, 0.5, 0.0]),
            ("Rb", [1.0, 1.0, 0.0]),
            ("TFL", [0.25, 0.25, 1.0]),
            ("Ltm", [0.25, 0.5, 1.0]),
            ("TBR", [0.75, 0.75, 1.0]),
        ];
        for (name, position) in expected {
            let found = layout.speakers.iter().position(|s| crate::layout::canonical(&s.name) == name);
            let target = target_of(&room, found.unwrap_or_else(|| panic!("{name}")));
            assert!((0..3).all(|i| close(target[i], position[i])), "{name}: {target:?}");
        }
    }

    #[test]
    fn a_source_on_a_target_plays_from_that_speaker_alone() {
        let layout = preset("7.1.4");
        let room = Room::new(&layout);
        for (channel, position, _) in &room.targets {
            assert_eq!(active(&room.gains(&Object::point(*position))), [*channel], "{position:?}");
        }
    }

    #[test]
    fn inside_the_room_follows_the_published_examples() {
        let layout = preset("7.1.4");
        let room = Room::new(&layout);
        let (fc, ls, rs) = (named(&layout, "FC"), named(&layout, "Ls"), named(&layout, "Rs"));
        // Halfway between the front wall and the listener: the centre at
        // -3 dB and the side pair at -6 dB each, nothing behind.
        let gains = room.gains(&Object::point([0.5, 0.25, 0.0]));
        assert_eq!(active(&gains).len(), 3, "{gains:?}");
        assert!(close(gains[fc], std::f32::consts::FRAC_1_SQRT_2) && close(gains[ls], 0.5) && close(gains[rs], 0.5), "{gains:?}");
        // The middle of the room: the side pair.
        let mut sides = vec![ls, rs];
        sides.sort();
        assert_eq!(active(&room.gains(&Object::point([0.5, 0.5, 0.0]))), sides);
        // The middle of the ceiling: the four tops equally.
        let gains = room.gains(&Object::point([0.5, 0.5, 1.0]));
        assert_eq!(active(&gains).len(), 4);
        assert!(active(&gains).iter().all(|i| close(gains[*i], 0.5)), "{gains:?}");
        assert!(close(power(&gains), 1.0));
    }

    #[test]
    fn zones_elevation_and_snap_limit_the_speakers() {
        let layout = preset("7.1.4");
        let room = Room::new(&layout);
        let fl = named(&layout, "FL");
        let at = |position: [f32; 3], f: &dyn Fn(&mut Object)| {
            let mut object = Object::point(position);
            f(&mut object);
            active(&room.gains(&room.preprocess(object)))
        };
        // Screen only: a rear-left object plays from the front left.
        assert_eq!(at([0.0, 1.0, 0.0], &|o| o.zone = 4), [fl]);
        // No elevation: a front-left ceiling object comes down to the front left.
        assert_eq!(at([0.0, 0.0, 1.0], &|o| o.elevation = false), [fl]);
        // Snap: near the front left is the front left, and its size goes.
        assert_eq!(at([0.1, 0.1, 0.0], &|o| { o.snap = true; o.size = [0.5; 3] }), [fl]);
    }

    #[test]
    fn size_and_divergence_spread_with_unit_power() {
        let layout = preset("7.1.4");
        let room = Room::new(&layout);
        let point = active(&room.gains(&Object::point([0.2, 0.3, 0.0])));
        let mut big = Object::point([0.2, 0.3, 0.0]);
        big.size = [0.6; 3];
        let gains = room.gains(&big);
        assert!(active(&gains).len() > point.len(), "{gains:?}");
        assert!(close(power(&gains), 1.0));
        let mut split = Object::point([0.5, 0.0, 0.0]);
        split.divergence = 1.0;
        let gains = room.gains(&split);
        let mut pair = vec![named(&layout, "FL"), named(&layout, "FR")];
        pair.sort();
        assert_eq!(active(&gains), pair);
        assert!(close(power(&gains), 1.0));
    }

    #[test]
    fn a_measured_layout_still_pans_onto_its_own_speakers() {
        let json = include_str!("../tests/fixtures/layout-5.1.2.json");
        let layout = Layout::from_openjoc(&SpeakerLayout::from_json_str(json).unwrap()).unwrap();
        let room = Room::new(&layout);
        // FL at 28 degrees and FR at 31 are one row, so the front left
        // corner is FL and not FC or FR.
        let gains = room.gains(&Object::point([0.0, 0.0, 0.0]));
        assert!(gains[named(&layout, "FL")] > 0.99, "{gains:?}");
        for (channel, position, _) in &room.targets {
            let gains = room.gains(&Object::point(*position));
            assert!(gains[*channel] > 0.99, "{position:?}: {gains:?}");
        }
    }

    #[test]
    fn default_trim_lowers_the_back_of_a_small_layout() {
        let full = Room::new(&preset("7.1.4"));
        let back = Object::point([0.0, 1.0, 0.0]);
        assert!(close(trim_gain(None, 0, full.trim_layout(&back), back.position), 1.0));
        let small = Room::new(&preset("5.1"));
        let trim = trim_gain(None, 0, small.trim_layout(&back), back.position);
        assert!(close(trim, 10f32.powf(-3.0 / 20.0)), "{trim}");
    }

    #[test]
    fn size_inside_the_room_stays_localized_and_finite() {
        let layout = preset("7.1.4");
        let room = Room::new(&layout);
        let mut inside = Object::point([0.25, 0.25, 0.5]);
        inside.size = [0.15; 3];
        let gains = room.gains(&inside);
        assert!(close(power(&gains), 1.0), "{gains:?}");
        assert!(gains[named(&layout, "TFL")] > 0.6, "{gains:?}");
        assert!(gains[named(&layout, "TBR")] < 0.05, "{gains:?}");

        let mut out_of_bounds = Object::point([1.2, 0.5, 0.5]);
        out_of_bounds.size = [0.3; 3];
        let gains = room.gains(&out_of_bounds);
        assert!(gains.iter().all(|g| g.is_finite()), "{gains:?}");
        assert!(close(power(&gains), 1.0), "{gains:?}");
    }

    #[test]
    fn wide_front_speakers_stay_in_the_front_zone() {
        use crate::layout::{Speaker, direction};
        let layout = Layout {
            speakers: vec![
                Speaker { name: "FL".into(), direction: direction(-35.0, 0.0), lfe: false },
                Speaker { name: "FR".into(), direction: direction(35.0, 0.0), lfe: false },
                Speaker { name: "FC".into(), direction: direction(0.0, 0.0), lfe: false },
            ],
        };
        let room = Room::new(&layout);
        let mut screen = Object::point([0.0, 1.0, 0.0]);
        screen.zone = 4; // screen only: must not exclude FL/FR
        assert_eq!(active(&room.gains(&screen)), [0]);
        assert_eq!(room.trim_layout(&Object::point([0.5, 0.5, 0.0])).mid, 0);
    }
}
