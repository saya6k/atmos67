//! DTS, DTS-HD and DTS:X decoding through the `dca` crate (with libavcodec
//! fallback for plain core and non-DTS:X lossy HRA streams).
//!
//! DTS-HD Master Audio and lossy DTS-HD High Resolution Audio carriers with a
//! DTS:X extension are decoded by `dca::HdDecoder`, which extracts both
//! standard 7.1.4 height channels (removing their fold from the bed) and
//! experimental alternate presentations (IMAX Enhanced, etc.) that carry
//! dynamic objects with spherical coordinates. Plain DTS core and non-DTS:X
//! lossy HRA frames fall back to libavcodec so XBR/X96/LFE decoding is kept.

use dca::{
    ExssKind, FoldEstimator, FoldPlan, FoldRenderer, HdDecoder, HdError, HdFrame,
    SYNCWORD_CORE_BE, SYNCWORD_SUBSTREAM, SourceRole, SpatialChannel, SphericalPosition,
    XMetadata, XPresentation, exss_kind, exss_substream_size, gain_code_linear, parse_header,
};

use crate::decode::ffmpeg::{Ffmpeg, Id};
use crate::layout::{Layout, direction};
use crate::render::{BedMix, ObjectMix, Panner};

const CORE_SYNC: [u8; 4] = SYNCWORD_CORE_BE.to_be_bytes();
const SUBSTREAM_SYNC: [u8; 4] = SYNCWORD_SUBSTREAM.to_be_bytes();
/// Syncwords `dca` recognizes for standard and alternate DTS:X extensions.
const DTSX_MARKERS: [[u8; 4]; 5] = [
    0x0200_0850u32.to_be_bytes(),
    0xF140_00D0u32.to_be_bytes(),
    0xF140_00D1u32.to_be_bytes(),
    0xF140_00D3u32.to_be_bytes(),
    0xF140_00D4u32.to_be_bytes(),
];

/// Consecutive non-DTS:X lossy HRA frames before releasing a locked lossy
/// DTS:X presentation and falling back to libavcodec.
const LOSSY_UNLOCK_FRAMES: u32 = 8;

pub struct Dts {
    hd: Box<HdDecoder>,
    hd_active: bool,
    frame: HdFrame,
    locked: Option<XPresentation>,
    last_metadata: Option<XMetadata>,
    renderer: FoldRenderer,
    estimator: FoldEstimator,
    /// Routing for the current bed (+ fixed height) channel list.
    bed: Option<(Vec<&'static str>, BedMix)>,
    /// Last dropped-channel set already reported to stderr.
    last_dropped: Vec<String>,
    /// Dynamic object mixer for alternate DTS:X presentations.
    objects: Option<ObjectMix>,
    /// Last scheduled position per object feed, to ramp only on movement.
    last_positions: Vec<Option<SphericalPosition>>,
    /// Whether the locked alternate presentation has been reported once.
    presentation_reported: bool,
    /// Whether an unrecognized DTS:X extension has been reported once.
    unrecognized_dtsx_reported: bool,
    /// Consecutive lossy frames without a DTS:X extension while locked.
    lossy_non_dtsx_streak: u32,
    cleaned: Vec<f32>,
    bed_interleaved: Vec<f32>,
    obj_interleaved: Vec<f32>,
    obj_mixed: Vec<f32>,
    /// libavcodec fallback for plain DTS core and non-DTS:X lossy HRA.
    fallback: Option<Ffmpeg>,
}

impl Default for Dts {
    fn default() -> Self {
        Self {
            hd: Box::new(HdDecoder::new()),
            hd_active: false,
            frame: HdFrame::default(),
            locked: None,
            last_metadata: None,
            renderer: FoldRenderer::default(),
            estimator: FoldEstimator::default(),
            bed: None,
            last_dropped: Vec::new(),
            objects: None,
            last_positions: Vec::new(),
            presentation_reported: false,
            unrecognized_dtsx_reported: false,
            lossy_non_dtsx_streak: 0,
            cleaned: Vec::new(),
            bed_interleaved: Vec::new(),
            obj_interleaved: Vec::new(),
            obj_mixed: Vec::new(),
            fallback: None,
        }
    }
}

impl Dts {
    /// Decodes a plain DTS core burst (IEC 61937 types I/II/III).
    pub fn decode_core(
        &mut self,
        access_unit: &[u8],
        layout: &Layout,
        panner: &Panner,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        if self.hd_active {
            self.reset_hd();
        }
        Ffmpeg::get_or_open(&mut self.fallback, Id::DTS)?.decode(access_unit, layout, panner, out)
    }

    /// Decodes one unwrapped DTS-HD frame (`[core][exss]`). Lossless (XLL) and
    /// lossy DTS:X carriers go through `dca::HdDecoder`; plain core and
    /// non-DTS:X lossy HRA carriers fall back to libavcodec.
    pub fn decode_hd(
        &mut self,
        access_unit: &[u8],
        layout: &Layout,
        panner: &Panner,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        let Some((core, exss)) = split_hd(access_unit) else {
            return self.decode_core(access_unit, layout, panner, out);
        };
        let kind = exss_kind(exss);
        match kind {
            ExssKind::Core => return self.decode_core(access_unit, layout, panner, out),
            // Plain DTS-HD HRA (no DTS:X extension) goes to libavcodec so XBR,
            // X96 and float LFE synthesis are preserved. Once locked onto a
            // lossy DTS:X stream, stay on `dca` across brief dropout frames,
            // but unlock back to libavcodec if non-DTS:X frames persist.
            ExssKind::Lossy if !exss_has_dtsx_marker(exss) => {
                if self.locked.is_none() {
                    return self.decode_core(access_unit, layout, panner, out);
                }
                self.lossy_non_dtsx_streak += 1;
                if self.lossy_non_dtsx_streak >= LOSSY_UNLOCK_FRAMES {
                    self.reset_hd();
                    return self.decode_core(access_unit, layout, panner, out);
                }
            }
            ExssKind::Lossless | ExssKind::Lossy => {}
        }
        match self.hd.decode_into(core, exss, &mut self.frame) {
            Ok(()) => {
                if kind == ExssKind::Lossy {
                    if self.frame.x_present || self.frame.x_imax {
                        self.lossy_non_dtsx_streak = 0;
                    }
                    if self.locked.is_none() && XPresentation::detect(&self.frame).is_none() {
                        self.reset_hd();
                        return self.decode_core(access_unit, layout, panner, out);
                    }
                } else {
                    self.lossy_non_dtsx_streak = 0;
                }
                self.hd_active = true;
                if let Some(fallback) = &mut self.fallback {
                    fallback.reset();
                }
                self.render_frame(layout, panner, out)
            }
            // XLL Peak Bit Rate smoothing buffers across frames.
            Err(HdError::Pending) => {
                self.hd_active = true;
                Ok(())
            }
            Err(error) => {
                self.hd.reset();
                if kind == ExssKind::Lossy && self.locked.is_none() {
                    self.reset_hd();
                    return self.decode_core(access_unit, layout, panner, out);
                }
                Err(format!("DTS-HD decode failed: {error:?}"))
            }
        }
    }

    /// Whether a DTS:X stream fell back to an unpatched libavcodec without
    /// decoding its height or object channels.
    pub fn is_dts_x_without_heights(&self) -> bool {
        !self.hd_active
            && self.locked.is_none()
            && self.fallback.as_ref().is_some_and(Ffmpeg::is_dts_x_without_heights)
    }

    /// Forgets the stream so far, for when it stops or changes.
    pub fn reset(&mut self) {
        self.reset_hd();
        if let Some(fallback) = &mut self.fallback {
            fallback.reset();
        }
    }

    fn reset_hd(&mut self) {
        self.hd.reset();
        self.hd_active = false;
        self.locked = None;
        self.last_metadata = None;
        self.renderer.reset();
        self.estimator.reset();
        self.bed = None;
        self.last_dropped.clear();
        self.objects = None;
        self.last_positions.clear();
        self.presentation_reported = false;
        self.unrecognized_dtsx_reported = false;
        self.lossy_non_dtsx_streak = 0;
    }

    fn render_frame(
        &mut self,
        layout: &Layout,
        panner: &Panner,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        if self.frame.sample_rate != 48_000 {
            return Err(format!("{} Hz audio is not supported", self.frame.sample_rate));
        }
        let sample_count = self.frame.bed_sample_count();
        if sample_count == 0 {
            return Ok(());
        }
        let active: Vec<usize> = (0..self.frame.samples.len())
            .filter(|&s| self.frame.samples[s].is_some())
            .collect();
        if active.is_empty()
            || active.iter().any(|&s| self.frame.samples[s].as_ref().is_none_or(|c| c.len() != sample_count))
        {
            return Err("malformed DTS-HD bed channel length".to_owned());
        }

        let detected = XPresentation::detect(&self.frame);
        let presentation = match (detected, self.locked) {
            (Some(detected), prev) => {
                if prev.is_some_and(|p| p != detected) {
                    self.last_metadata = None;
                    self.estimator.reset();
                    self.renderer.reset();
                    self.objects = None;
                    self.last_positions.clear();
                    self.presentation_reported = false;
                }
                self.locked = Some(detected);
                Some(detected)
            }
            (None, Some(locked)) => Some(locked),
            (None, None) => None,
        };

        let Some(presentation) = presentation else {
            // Plain DTS-HD MA or HRA bed with no recognized DTS:X presentation.
            if (self.frame.x_present || self.frame.x_imax) && !self.unrecognized_dtsx_reported {
                eprintln!("atmos67: unrecognized DTS:X presentation; playing the channel bed");
                self.unrecognized_dtsx_reported = true;
            }
            let names = bed_speaker_names(&active);
            self.interleave_plain_bed(&active, sample_count);
            self.mix_bed(&names, layout, panner, out);
            return Ok(());
        };

        if !self.presentation_reported && presentation.is_experimental() {
            eprintln!(
                "atmos67: decoding DTS:X {} ({} object(s), experimental)",
                presentation.layout_label(),
                presentation.object_feeds().len()
            );
            self.presentation_reported = true;
        }

        let mut plan = if detected.is_some() {
            match XMetadata::parse(&self.frame.x_payload, presentation.feed_count()) {
                Ok(metadata) => {
                    self.last_metadata = Some(metadata);
                    FoldPlan::from_metadata(&metadata)
                }
                Err(_) => match (&self.last_metadata, presentation) {
                    (Some(metadata), _) => FoldPlan::from_metadata(metadata),
                    (None, XPresentation::Height) => {
                        FoldPlan::standard_heights(gain_code_linear(55).unwrap_or(std::f32::consts::FRAC_1_SQRT_2))
                    }
                    (None, _) => FoldPlan::all_unknown(presentation.feed_count()),
                },
            }
        } else {
            FoldPlan::all_unknown(presentation.feed_count())
        };

        let feeds: &[Vec<f32>] = if detected.is_some() { &self.frame.x_samples } else { &[] };
        if detected.is_some() && plan.has_unknown() {
            if let Some(metadata) = self.last_metadata {
                self.renderer.apply(&mut plan, &metadata, sample_count);
            }
            // Only estimate folds for dynamic objects once we have coordinates
            // to pan them; otherwise leave them folded in the bed.
            if plan.has_unknown()
                && (presentation.object_feeds().is_empty() || self.last_metadata.is_some())
            {
                self.estimator.refine(&mut plan, &self.frame.samples, feeds);
            }
        }
        let metadata = detected.and(self.last_metadata);

        // Build interleaved bed + fixed height channels (with known folds
        // subtracted from the bed so nothing plays twice).
        let fixed_feeds = presentation.fixed_feeds();
        if fixed_feeds.clone().any(|feed| {
            plan.source_is_known(feed) && feeds.get(feed).is_some_and(|w| w.len() < sample_count)
        }) {
            return Err("malformed DTS:X height channel length".to_owned());
        }
        let bed_width = active.len() + fixed_feeds.len();
        self.bed_interleaved.clear();
        self.bed_interleaved.resize(sample_count * bed_width, 0.0);
        self.cleaned.resize(sample_count, 0.0);

        for (col, &spkr) in active.iter().enumerate() {
            let raw = self.frame.samples[spkr].as_deref().expect("checked above");
            plan.clean_channel(spkr, raw, feeds, &mut self.cleaned);
            for (i, &sample) in self.cleaned.iter().enumerate() {
                self.bed_interleaved[i * bed_width + col] = sample;
            }
        }
        for (offset, feed) in fixed_feeds.enumerate() {
            if let Some(waveform) = feeds.get(feed).filter(|_| plan.source_is_known(feed)) {
                let col = active.len() + offset;
                for (i, &sample) in waveform[..sample_count].iter().enumerate() {
                    self.bed_interleaved[i * bed_width + col] = sample;
                }
            }
        }

        let mut names = bed_speaker_names(&active);
        names.reserve(presentation.fixed_channels().len());
        names.extend(presentation.fixed_channels().iter().map(|&ch| spatial_channel_name(ch)));

        let out_start = out.len();
        self.mix_bed(&names, layout, panner, out);

        // Render dynamic objects (if any) and sum into the bed output.
        let object_feeds = presentation.object_feeds();
        if !object_feeds.is_empty() {
            let feeds: &[Vec<f32>] = if detected.is_some() { &self.frame.x_samples } else { &[] };
            let obj_count = object_feeds.len();
            if self.objects.as_ref().is_none_or(|o| o.object_count() != obj_count) {
                self.objects = Some(ObjectMix::new(obj_count, layout.speakers.len()));
            }
            let objects = self.objects.as_mut().expect("set above");
            if self.last_positions.len() != obj_count {
                self.last_positions.resize(obj_count, None);
            }
            self.obj_interleaved.clear();
            self.obj_interleaved.resize(sample_count * obj_count, 0.0);

            for (obj_idx, feed) in object_feeds.enumerate() {
                let active_object = detected.is_some()
                    && plan.source_is_known(feed)
                    && feeds.get(feed).is_some_and(|w| w.len() >= sample_count);
                if active_object {
                    if let Some(SourceRole::Object { position, .. }) = metadata
                        .as_ref()
                        .and_then(|m| m.source(feed))
                        .map(|s| s.role)
                    {
                        let changed = self.last_positions[obj_idx] != Some(position);
                        if changed {
                            let ramp = if self.last_positions[obj_idx].is_none() {
                                0
                            } else {
                                sample_count as u32
                            };
                            // Both `dca::SphericalPosition` and `layout::direction`
                            // use 0° front, negative left, positive right, positive up.
                            let gains = panner.gains(direction(
                                position.azimuth_degrees(),
                                position.elevation_degrees(),
                            ));
                            objects.schedule(obj_idx, 0, ramp, gains);
                            self.last_positions[obj_idx] = Some(position);
                        }
                    }
                    let waveform = &feeds[feed][..sample_count];
                    for (i, &sample) in waveform.iter().enumerate() {
                        self.obj_interleaved[i * obj_count + obj_idx] = sample;
                    }
                } else {
                    // Snap cleanly to the next position after a dropout instead
                    // of ramping from a stale pre-dropout location.
                    self.last_positions[obj_idx] = None;
                }
            }

            self.obj_mixed.clear();
            objects.mix(&self.obj_interleaved, obj_count, &mut self.obj_mixed);
            for (dst, src) in out[out_start..].iter_mut().zip(&self.obj_mixed) {
                *dst += *src;
            }
        }

        Ok(())
    }

    fn interleave_plain_bed(&mut self, active: &[usize], sample_count: usize) {
        let width = active.len();
        self.bed_interleaved.clear();
        self.bed_interleaved.resize(sample_count * width, 0.0);
        for (col, &spkr) in active.iter().enumerate() {
            let channel = self.frame.samples[spkr].as_deref().expect("checked above");
            for (i, &sample) in channel[..sample_count].iter().enumerate() {
                self.bed_interleaved[i * width + col] = sample;
            }
        }
    }

    fn mix_bed(&mut self, names: &[&'static str], layout: &Layout, panner: &Panner, out: &mut Vec<f32>) {
        if self.bed.as_ref().map(|(known, _)| known.as_slice()) != Some(names) {
            let bed = BedMix::new(layout, panner, names);
            if !bed.dropped.is_empty() && bed.dropped != self.last_dropped {
                eprintln!("atmos67: no speaker for {}", bed.dropped.join(", "));
                self.last_dropped = bed.dropped.clone();
            }
            self.bed = Some((names.to_vec(), bed));
        }
        if let Some((_, bed)) = &self.bed {
            bed.mix(&self.bed_interleaved, names.len(), out);
        }
    }
}

/// Splits an unwrapped DTS-HD frame into `(core, exss)` slices when both are
/// present and complete.
fn split_hd(frame: &[u8]) -> Option<(&[u8], &[u8])> {
    if !frame.starts_with(&CORE_SYNC) {
        return None;
    }
    let info = parse_header(frame).ok()?;
    let core_size = info.frame_size;
    let exss = frame.get(core_size..)?;
    if !exss.starts_with(&SUBSTREAM_SYNC) {
        return None;
    }
    let exss_size = exss_substream_size(exss)?;
    let exss = exss.get(..exss_size)?;
    Some((&frame[..core_size], exss))
}

fn exss_has_dtsx_marker(exss: &[u8]) -> bool {
    exss.windows(4)
        .any(|window| DTSX_MARKERS.iter().any(|marker| window == marker))
}

/// Maps the active `dca` bed speaker indices (ETSI TS 102 114 Table 7-1 /
/// FFmpeg `DCASpeaker` bit positions) to `layout` names.
fn bed_speaker_names(active: &[usize]) -> Vec<&'static str> {
    let has_ls_rs = active.iter().any(|&s| matches!(s, 3 | 4));
    let has_lss_rss = active.iter().any(|&s| matches!(s, 9 | 10));
    let lone_rear = !has_ls_rs && !has_lss_rss;
    active
        .iter()
        .map(|&spkr| match spkr {
            0 => "FC",
            1 => "FL",
            2 => "FR",
            3 => if has_lss_rss { "Lb" } else { "Ls" },
            4 => if has_lss_rss { "Rb" } else { "Rs" },
            5 => "LFE",
            6 => "Cs",
            7 => if lone_rear { "Ls" } else { "Lb" },
            8 => if lone_rear { "Rs" } else { "Rb" },
            9 => "Ls",
            10 => "Rs",
            11 => "FLC",
            12 => "FRC",
            13 => "TFL",
            14 => "TFC",
            15 => "TFR",
            16 => "LFE",
            17 => "Lw",
            18 => "Rw",
            19 => "TC",
            20 => "Ltm",
            21 => "Rtm",
            22 => "TBC",
            23 => "TBL",
            24 => "TBR",
            _ => "unknown",
        })
        .collect()
}

/// The layout module's name for a `dca::SpatialChannel`.
fn spatial_channel_name(channel: SpatialChannel) -> &'static str {
    match channel {
        SpatialChannel::TopFrontLeft => "TFL",
        SpatialChannel::TopFrontRight => "TFR",
        SpatialChannel::TopFrontCenter => "TFC",
        SpatialChannel::TopSideLeft => "Ltm",
        SpatialChannel::TopSideRight => "Rtm",
        SpatialChannel::TopBackLeft => "TBL",
        SpatialChannel::TopBackRight => "TBR",
        SpatialChannel::WideLeft => "Lw",
        SpatialChannel::WideRight => "Rw",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dca::{BedFold, REFERENCE_MASK_7_1, SourceMetadata};
    use openjoc_scene::SpeakerLayout;

    fn preset(name: &str) -> Layout {
        Layout::from_openjoc(&SpeakerLayout::preset(name).unwrap()).unwrap()
    }

    fn named(layout: &Layout, name: &str) -> usize {
        layout.speakers.iter().position(|s| s.name == name).unwrap()
    }

    #[test]
    fn renders_alternate_dtsx_object_and_removes_its_bed_fold() {
        let layout = preset("7.1.4");
        let panner = Panner::new(&layout);
        let mut dts = Dts::default();

        // Construct an ObjectD0 frame (5 feeds: 1 object + 4 fixed heights)
        // where object 0 is folded into FL (speaker 1) at unity and positioned
        // at TFR (+45° azimuth, +45° elevation), while fixed heights are silent.
        let n = 64usize;
        let obj_wave = vec![0.5f32; n];
        let mut samples = vec![None; 9];
        for s in [0, 1, 2, 3, 4, 5, 7, 8] {
            samples[s] = Some(vec![0.0f32; n]);
        }
        // Fold object into FL (index 1) at 1.0.
        samples[1] = Some(obj_wave.clone());

        let mut x_samples = vec![vec![0.0f32; n]; 5];
        x_samples[0] = obj_wave;

        let mut gains = [0.0f32; dca::REFERENCE_CHANNELS];
        gains[1] = 1.0; // reference column 1 is FL in REFERENCE_MASK_7_1
        let position = SphericalPosition {
            azimuth_half_degrees: 90,   // +45° right
            elevation_half_degrees: 90, // +45° up -> TFR
            distance_64ths: 64,
        };
        let silent = BedFold::Known([0.0; dca::REFERENCE_CHANNELS]);
        let sources = [
            SourceMetadata {
                role: SourceRole::Object {
                    position,
                    centre_height_alternative: false,
                },
                fold: BedFold::Known(gains),
            },
            SourceMetadata { role: SourceRole::Height(SpatialChannel::TopFrontLeft), fold: silent },
            SourceMetadata { role: SourceRole::Height(SpatialChannel::TopFrontRight), fold: silent },
            SourceMetadata { role: SourceRole::Height(SpatialChannel::TopBackLeft), fold: silent },
            SourceMetadata { role: SourceRole::Height(SpatialChannel::TopBackRight), fold: silent },
        ];
        dts.last_metadata = XMetadata::from_sources_on(&sources, REFERENCE_MASK_7_1);
        dts.frame = HdFrame {
            sample_rate: 48_000,
            samples,
            x_samples,
            x_imax: true,
            ..HdFrame::default()
        };

        let mut out = Vec::new();
        dts.render_frame(&layout, &panner, &mut out).unwrap();
        assert_eq!(out.len(), n * 12);

        let fl = named(&layout, "FL");
        let tfr = named(&layout, "TFR");
        // The object's fold was subtracted from FL (now silent) and panned onto TFR.
        for frame in out.as_chunks::<12>().0 {
            assert!(frame[fl].abs() < 1e-5, "FL still has folded object: {}", frame[fl]);
            assert!((frame[tfr] - 0.5).abs() < 1e-4, "TFR got {}", frame[tfr]);
        }
    }

    #[test]
    fn dropout_frame_keeps_bed_audio_without_folding_loss() {
        let layout = preset("7.1.4");
        let panner = Panner::new(&layout);
        let mut dts = Dts {
            locked: Some(XPresentation::Height),
            ..Dts::default()
        };

        let n = 32usize;
        let mut samples = vec![None; 9];
        for s in [0, 1, 2, 3, 4, 5, 7, 8] {
            samples[s] = Some(vec![0.0f32; n]);
        }
        samples[1] = Some(vec![0.4f32; n]); // FL carries bed + folded height
        dts.frame = HdFrame {
            sample_rate: 48_000,
            samples,
            x_samples: Vec::new(), // extension missing on this frame
            ..HdFrame::default()
        };

        let mut out = Vec::new();
        dts.render_frame(&layout, &panner, &mut out).unwrap();
        let fl = named(&layout, "FL");
        let tfl = named(&layout, "TFL");
        for frame in out.as_chunks::<12>().0 {
            assert!((frame[fl] - 0.4).abs() < 1e-5);
            assert_eq!(frame[tfl], 0.0);
        }
    }

    #[test]
    fn maps_dca_bed_speakers_per_etsi_and_normalizes_surrounds() {
        // 7.1 carrying both Ls/Rs (3, 4) and Lss/Rss (9, 10) maps Lss/Rss to
        // sides and Ls/Rs to backs so the two pairs never collide.
        assert_eq!(
            bed_speaker_names(&[0, 1, 2, 3, 4, 5, 9, 10]),
            ["FC", "FL", "FR", "Lb", "Rb", "LFE", "Ls", "Rs"]
        );
        // Lone 5.1(back) pair (7, 8) normalizes to Ls/Rs like ffmpeg.rs.
        assert_eq!(
            bed_speaker_names(&[0, 1, 2, 5, 7, 8]),
            ["FC", "FL", "FR", "LFE", "Ls", "Rs"]
        );
        // Extended ETSI TS 102 114 Table 7-1 indices (including LFE2 at 16).
        assert_eq!(
            bed_speaker_names(&[11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24]),
            ["FLC", "FRC", "TFL", "TFC", "TFR", "LFE", "Lw", "Rw", "TC", "Ltm", "Rtm", "TBC", "TBL", "TBR"]
        );
    }

    #[test]
    fn rejects_non_48k_and_malformed_channel_lengths_without_panicking() {
        let layout = preset("7.1.4");
        let panner = Panner::new(&layout);
        let mut dts = Dts::default();
        let mut out = Vec::new();

        dts.frame.sample_rate = 96_000;
        assert!(dts.render_frame(&layout, &panner, &mut out).is_err());
        assert!(out.is_empty());

        let n = 32usize;
        let mut bad_bed = vec![None; 9];
        for s in [0, 1, 2, 3, 4, 5, 7, 8] {
            bad_bed[s] = Some(vec![0.0f32; n]);
        }
        bad_bed[2] = Some(vec![0.0f32; n - 4]);
        dts.frame = HdFrame {
            sample_rate: 48_000,
            samples: bad_bed,
            ..HdFrame::default()
        };
        assert!(dts.render_frame(&layout, &panner, &mut out).is_err());
        assert!(out.is_empty());

        // A truncated height waveform must never panic (either rejected before
        // touching `out` or safely ignored as an unrecognised presentation).
        let mut bed = vec![None; 9];
        for s in [0, 1, 2, 3, 4, 5, 7, 8] {
            bed[s] = Some(vec![0.0f32; n]);
        }
        dts.frame = HdFrame {
            sample_rate: 48_000,
            samples: bed,
            x_present: true,
            x_samples: vec![vec![0.0f32; n], vec![0.0f32; n], vec![0.0f32; n], vec![0.0f32; n - 4]],
            ..HdFrame::default()
        };
        match dts.render_frame(&layout, &panner, &mut out) {
            Err(_) => assert!(out.is_empty()),
            Ok(()) => assert_eq!(out.len(), n * 12),
        }
    }

    #[test]
    fn object_dropout_snaps_on_reentry_and_presentation_change_clears_metadata() {
        let layout = preset("7.1.4");
        let panner = Panner::new(&layout);
        let mut dts = Dts::default();

        let n = 32usize;
        let make_bed = || {
            let mut samples = vec![None; 9];
            for s in [0, 1, 2, 3, 4, 5, 7, 8] {
                samples[s] = Some(vec![0.0f32; n]);
            }
            samples
        };
        let silent = BedFold::Known([0.0; dca::REFERENCE_CHANNELS]);
        let make_meta = |az_half: i16| {
            let sources = [
                SourceMetadata {
                    role: SourceRole::Object {
                        position: SphericalPosition {
                            azimuth_half_degrees: az_half,
                            elevation_half_degrees: 90,
                            distance_64ths: 64,
                        },
                        centre_height_alternative: false,
                    },
                    fold: silent,
                },
                SourceMetadata { role: SourceRole::Height(SpatialChannel::TopFrontLeft), fold: silent },
                SourceMetadata { role: SourceRole::Height(SpatialChannel::TopFrontRight), fold: silent },
                SourceMetadata { role: SourceRole::Height(SpatialChannel::TopBackLeft), fold: silent },
                SourceMetadata { role: SourceRole::Height(SpatialChannel::TopBackRight), fold: silent },
            ];
            XMetadata::from_sources_on(&sources, REFERENCE_MASK_7_1)
        };

        // Frame 1: object active at TFR (+45°).
        dts.last_metadata = make_meta(90);
        let mut x = vec![vec![0.0f32; n]; 5];
        x[0] = vec![0.5f32; n];
        dts.frame = HdFrame { sample_rate: 48_000, samples: make_bed(), x_samples: x.clone(), x_imax: true, ..HdFrame::default() };
        let mut out = Vec::new();
        dts.render_frame(&layout, &panner, &mut out).unwrap();

        // Frame 2: dropout clears last_positions.
        dts.frame = HdFrame { sample_rate: 48_000, samples: make_bed(), x_samples: Vec::new(), ..HdFrame::default() };
        out.clear();
        dts.render_frame(&layout, &panner, &mut out).unwrap();
        assert_eq!(dts.last_positions, vec![None]);

        // Frame 3: re-entry at TFL (-45°) snaps on sample 0 rather than ramping from TFR.
        dts.last_metadata = make_meta(-90);
        dts.frame = HdFrame { sample_rate: 48_000, samples: make_bed(), x_samples: x, x_imax: true, ..HdFrame::default() };
        out.clear();
        dts.render_frame(&layout, &panner, &mut out).unwrap();
        let tfl = named(&layout, "TFL");
        let tfr = named(&layout, "TFR");
        assert!((out[tfl] - 0.5).abs() < 1e-4, "sample 0 TFL {}", out[tfl]);
        assert!(out[tfr].abs() < 1e-5, "sample 0 TFR leaked {}", out[tfr]);

        // Frame 4: switching presentation to standard Height clears stale metadata.
        dts.frame = HdFrame {
            sample_rate: 48_000,
            samples: make_bed(),
            x_present: true,
            x_samples: vec![vec![0.0f32; n]; 4],
            ..HdFrame::default()
        };
        out.clear();
        dts.render_frame(&layout, &panner, &mut out).unwrap();
        assert!(dts.last_metadata.is_none());
    }

    #[test]
    fn detects_dtsx_markers_in_exss() {
        assert!(!exss_has_dtsx_marker(&[0x64, 0x58, 0x20, 0x25, 0x00, 0x01]));
        assert!(exss_has_dtsx_marker(&[0x00, 0x02, 0x00, 0x08, 0x50, 0xFF]));
        assert!(exss_has_dtsx_marker(&[0xAA, 0xF1, 0x40, 0x00, 0xD3]));
    }
}
