//! Dolby TrueHD from MAT frames, decoded with the `truehd` crate.
//!
//! A plain stream is routed onto the speaker layout as a channel bed. An
//! Atmos stream decodes to up to 16 object channels with metadata (OAMD)
//! saying where each one belongs: fixed bed channels first, then objects
//! with positions that move.

use truehd::process::decode::Decoder;
use truehd::process::extract::Extractor;
use truehd::process::parse::Parser;
use truehd::structs::channel::ChannelLabel;
use truehd::structs::oamd::{GAIN_MINUS_INFINITY, ObjectAudioMetadataPayload};
use truehd::utils::errors::ExtractError;

use crate::layout::Layout;
use crate::mat::Mat;
use crate::render::{BedMix, ObjectMix, Panner, channel_gains};
use crate::room::{Object, trim_gain};

/// Decoded samples are 24-bit.
const SCALE: f32 = 8_388_608.0;

/// The largest presentation a stream offers: index 3 is the 16-channel one,
/// and the decoder falls back to the largest present.
const PRESENTATIONS: [bool; 4] = [false, false, false, true];

#[derive(Default)]
pub struct TrueHd {
    mat: Mat,
    extractor: Extractor,
    parser: Parser,
    decoder: Decoder,
    stream: Vec<u8>,
    interleaved: Vec<f32>,
    /// Routing for the channels of the stream being decoded.
    bed: Option<(Vec<ChannelLabel>, BedMix)>,
    /// Set once the stream has sent object metadata.
    objects: Option<ObjectMix>,
}

impl TrueHd {
    /// Decodes the access units in one MAT frame and appends the rendered
    /// frames to `out`. After an error the decoder starts over at the next
    /// major sync.
    pub fn decode(
        &mut self,
        mat_frame: &[u8],
        layout: &Layout,
        panner: &Panner,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        self.stream.clear();
        let result = self.mat.push(mat_frame, &mut self.stream).and_then(|()| {
            self.extractor.push_bytes(&self.stream);
            self.drain(layout, panner, out)
        });
        if result.is_err() {
            // The objects' current gains and the bed's routing stay across a
            // damaged unit, but pending moves are dropped because skipped
            // frames advance real time without advancing `ObjectMix::clock`.
            let (bed, mut objects) = (self.bed.take(), self.objects.take());
            if let Some(objects) = &mut objects {
                objects.clear_updates();
            }
            self.reset();
            (self.bed, self.objects) = (bed, objects);
        }
        result
    }

    /// Forgets the stream so far, for when it stops or changes.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn drain(&mut self, layout: &Layout, panner: &Panner, out: &mut Vec<f32>) -> Result<(), String> {
        for frame in self.extractor.by_ref() {
            let frame = match frame {
                Ok(frame) => frame,
                // The rest of this access unit is in the next MAT frame.
                Err(ExtractError::InsufficientData) => break,
                Err(error) => return Err(error.to_string()),
            };
            let unit = self.parser.parse(&frame).map_err(|error| error.to_string())?;
            let decoded = self
                .decoder
                .decode_presentations(&unit, &PRESENTATIONS)
                .map_err(|error| error.to_string())?;
            let Some(decoded) = decoded.iter().rev().flatten().next() else {
                continue;
            };
            if decoded.is_duplicate {
                continue;
            }
            if decoded.sampling_frequency != 48_000 {
                return Err(format!("{} Hz audio is not supported", decoded.sampling_frequency));
            }
            if decoded.substream_info_changed
                || self.objects.as_ref().is_some_and(|o| o.object_count() != decoded.channel_count)
            {
                self.objects = None;
            }
            for payload in &decoded.oamd {
                let objects = self
                    .objects
                    .get_or_insert_with(|| ObjectMix::new(decoded.channel_count, layout.speakers.len()));
                schedule(objects, payload, layout, panner);
            }
            if self.objects.is_none()
                && self.bed.as_ref().map(|(labels, _)| labels) != Some(&decoded.channel_labels)
            {
                let names: Vec<&str> = decoded.channel_labels.iter().map(name).collect();
                let bed = BedMix::new(layout, panner, &names);
                if !bed.dropped.is_empty() {
                    eprintln!("atmos67: no speaker for {}", bed.dropped.join(", "));
                }
                self.bed = Some((decoded.channel_labels.clone(), bed));
            }
            self.interleaved.clear();
            for frame in &decoded.pcm_data[..decoded.sample_length] {
                let channels = &frame[..decoded.channel_count];
                self.interleaved.extend(channels.iter().map(|s| *s as f32 / SCALE));
            }
            if let Some(objects) = &mut self.objects {
                objects.mix(&self.interleaved, decoded.channel_count, out);
            } else if let Some((_, bed)) = &self.bed {
                bed.mix(&self.interleaved, decoded.channel_count, out);
            }
        }
        Ok(())
    }
}

/// Bed channel names in the order OAMD numbers them.
const BED_CHANNELS: [&str; 17] = [
    "FL", "FR", "FC", "LFE", "Ls", "Rs", "Lb", "Rb", "TFL", "TFR", "Ltm", "Rtm", "TBL", "TBR", "Lw",
    "Rw", "LFE",
];

/// OAMD counts an update block's start in units of this many samples.
const BLOCK_OFFSET_SAMPLES: u64 = 32;

/// Schedules the gain changes one metadata payload asks for. Each object has
/// one entry per update block; blocks start at their own offsets and ramp.
fn schedule(mix: &mut ObjectMix, payload: &ObjectAudioMetadataPayload, layout: &Layout, panner: &Panner) {
    let Some(element) = &payload.object_element else {
        return;
    };
    let program = &payload.program_assignment;
    let beds: Vec<&str> = program
        .bed_assignment
        .iter()
        .flat_map(|bed| bed.to_index_vec())
        .filter_map(|index| BED_CHANNELS.get(index).copied())
        .collect();
    let positions = payload.get_damf_pos();
    let divergence = payload.extended_object_element.as_ref();
    let update = &element.md_update_info;
    for (object, blocks) in element.object_data.iter().enumerate() {
        for (index, (block, timing)) in blocks.iter().zip(&update.block_update_info).enumerate() {
            let gain = &block.object_basic_info.object_gain;
            let gain = if block.b_object_not_active || *gain == GAIN_MINUS_INFINITY {
                0.0
            } else {
                10f32.powf(f32::from(*gain) / 20.0)
            };
            let mut target = if let Some(bed) = beds.get(object) {
                channel_gains(layout, panner, bed, &beds)
            } else if object < beds.len() + program.num_isf_objects {
                // Intermediate spatial format channels are not rendered.
                vec![0.0; layout.speakers.len()]
            } else if let Some(&[x, y, z]) = positions.get(object).and_then(|p| p.get(index)) {
                let info = &block.object_render_info;
                let source = panner.room.preprocess(Object {
                    // From DAMF coordinates (x and y from -1 to 1, y = 1 at
                    // the front) to TS 103 448 room coordinates.
                    position: [x / 2.0 + 0.5, 0.5 - y / 2.0, z].map(|v| v as f32),
                    size: info.object_size.map(|s| s as f32),
                    divergence: divergence
                        .and_then(|e| e.object_div_block.get(object)?.get(index))
                        .filter(|d| d.b_object_divergence)
                        .map_or(0.0, |d| d.object_divergence as f32),
                    // Screen anchoring would need the screen's size; taking
                    // it to span the front pair leaves positions as they
                    // are, but it still cancels snap (clause 5.1.2.2).
                    snap: info.b_object_snap && !info.b_object_use_screen_ref,
                    zone: info.zone_constraints_idx,
                    elevation: info.b_enable_elevation,
                });
                let trim = trim_gain(payload.trim_element.as_ref(), object, panner.room.trim_layout(&source), source.position);
                let mut gains = panner.room.gains(&source);
                for g in &mut gains {
                    *g *= trim;
                }
                gains
            } else {
                vec![0.0; layout.speakers.len()]
            };
            for value in &mut target {
                *value *= gain;
            }
            let delay = payload.evo_sample_offset
                + update.sample_offset as u64
                + u64::from(timing.block_offset_factor_bits) * BLOCK_OFFSET_SAMPLES;
            mix.schedule(object, delay, u32::from(timing.ramp_duration), target);
        }
    }
}

/// The layout module's name for a TrueHD channel.
fn name(label: &ChannelLabel) -> &'static str {
    match label {
        ChannelLabel::L => "FL",
        ChannelLabel::R => "FR",
        ChannelLabel::C => "FC",
        ChannelLabel::LFE | ChannelLabel::LFE2 => "LFE",
        ChannelLabel::Ls | ChannelLabel::Lsd => "Ls",
        ChannelLabel::Rs | ChannelLabel::Rsd => "Rs",
        ChannelLabel::Lb => "Lb",
        ChannelLabel::Rb => "Rb",
        ChannelLabel::Cb => "Cs",
        ChannelLabel::Tfl => "TFL",
        ChannelLabel::Tfr => "TFR",
        ChannelLabel::Tsl => "Ltm",
        ChannelLabel::Tsr => "Rtm",
        ChannelLabel::Tbl => "TBL",
        ChannelLabel::Tbr => "TBR",
        ChannelLabel::Lsc => "FLC",
        ChannelLabel::Rsc => "FRC",
        ChannelLabel::Lw => "Lw",
        ChannelLabel::Rw => "Rw",
        ChannelLabel::Tc => "TC",
        ChannelLabel::Tfc => "TFC",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iec61937::{Capture, DATA_TYPE_MAT};
    use openjoc_scene::SpeakerLayout;

    #[test]
    fn a_rejected_mat_frame_does_not_spoil_the_ones_after_it() {
        let layout = Layout::from_openjoc(&SpeakerLayout::preset("5.1").unwrap()).unwrap();
        let panner = Panner::new(&layout);
        let mut capture = Capture::new(8, 48_000);
        capture.feed(include_bytes!("../../tests/fixtures/tones-truehd-5.1.spdif"));
        let mut frames = Vec::new();
        while let Some((data_type, payload)) = capture.next_burst() {
            if data_type == DATA_TYPE_MAT {
                frames.push(payload.to_vec());
            }
        }
        assert!(frames.len() > 3, "{} MAT frames", frames.len());
        for broken in 1..frames.len() - 1 {
            let mut truehd = TrueHd::default();
            let mut out = Vec::new();
            for frame in &frames[..broken] {
                truehd.decode(frame, &layout, &panner, &mut out).unwrap();
            }
            assert!(truehd.decode(&frames[broken][..100], &layout, &panner, &mut out).is_err());
            for (i, frame) in frames.iter().enumerate().skip(broken + 1) {
                if let Err(e) = truehd.decode(frame, &layout, &panner, &mut out) {
                    panic!("frame {i} after a rejected frame {broken}: {e}");
                }
            }
        }
    }
}
