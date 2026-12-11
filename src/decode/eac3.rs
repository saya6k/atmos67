//! E-AC-3 bursts: Atmos through OpenJOC when the stream carries usable JOC
//! metadata, otherwise the channel bed through libavcodec.

use std::time::{Duration, Instant};

use super::ffmpeg::{Ffmpeg, Id, eac3_access_units};
use super::joc::Joc;
use crate::layout::Layout;
use crate::render::Panner;

/// After this many rejected bursts in a row the stream is taken to have no
/// usable Atmos metadata, and OpenJOC is tried only now and then.
const GIVE_UP_AFTER: u32 = 4;

/// How often OpenJOC is tried once given up on (about once a second).
const RETRY_BURSTS: u32 = 32;

/// OpenJOC's speed is judged over this much of its output, at 48 kHz.
const PACE_WINDOW_FRAMES: usize = 2 * 48_000;
/// Units decoded before the speed counts; the first ones set the session up.
const PACE_SKIP_UNITS: u32 = 8;
/// The largest share of real time OpenJOC may take. The decoder has other
/// work, and its input is the player's, which stalls once it falls behind.
const PACE_LIMIT: f64 = 0.9;

/// Whether OpenJOC keeps up with real time: on a Vero V (Cortex-A55) it
/// decodes E-AC-3 JOC at about 0.6 times real time (2026-12-11).
struct Pace {
    units: u32,
    spent: Duration,
    frames: usize,
}

impl Pace {
    fn new() -> Self {
        Self {
            units: 0,
            spent: Duration::ZERO,
            frames: 0,
        }
    }

    /// Records one unit that took `spent` to decode into `frames` of audio.
    /// Returns the share of real time decoding took, when a window has passed
    /// and that is over the limit.
    fn record(&mut self, spent: Duration, frames: usize) -> Option<f64> {
        self.units += 1;
        if self.units <= PACE_SKIP_UNITS {
            return None;
        }
        self.spent += spent;
        self.frames += frames;
        if self.frames < PACE_WINDOW_FRAMES {
            return None;
        }
        let share = self.spent.as_secs_f64() / (self.frames as f64 / 48_000.0);
        (self.spent, self.frames) = (Duration::ZERO, 0);
        (share > PACE_LIMIT).then_some(share)
    }
}

pub struct Eac3 {
    joc: Joc,
    /// Interleaved channels OpenJOC puts out.
    joc_channels: usize,
    pace: Pace,
    /// OpenJOC fell behind real time; the bed plays from then on.
    too_slow: bool,
    core: Option<Ffmpeg>,
    /// Bursts in a row that OpenJOC rejected or was not offered.
    rejected: u32,
    scratch: Vec<f32>,
}

impl Eac3 {
    pub fn new(joc: Joc) -> Self {
        Self {
            joc_channels: joc.output_info().channel_count.max(1),
            joc,
            pace: Pace::new(),
            too_slow: false,
            core: None,
            rejected: 0,
            scratch: Vec::new(),
        }
    }

    pub fn decode(
        &mut self,
        burst: &[u8],
        layout: &Layout,
        panner: &Panner,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        let units = eac3_access_units(burst);
        if units.is_empty() {
            return Err("no E-AC-3 frame in the burst".to_owned());
        }
        for unit in units {
            self.decode_unit(unit, layout, panner, out)?;
        }
        Ok(())
    }

    fn decode_unit(
        &mut self,
        unit: &[u8],
        layout: &Layout,
        panner: &Panner,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        let try_joc =
            !self.too_slow && (self.rejected < GIVE_UP_AFTER || self.rejected.is_multiple_of(RETRY_BURSTS));
        if try_joc {
            self.scratch.clear();
            let started = Instant::now();
            match self.joc.decode(unit, &mut self.scratch) {
                Ok(()) => {
                    self.rejected = 0;
                    out.extend_from_slice(&self.scratch);
                    if let Some(share) = self.pace.record(started.elapsed(), self.scratch.len() / self.joc_channels) {
                        eprintln!(
                            "atmos67: Atmos decoding of this E-AC-3 stream takes {share:.1} times real time; playing its channel bed"
                        );
                        self.too_slow = true;
                        // The unit OpenJOC holds back plays before the bed.
                        self.joc.flush(out);
                    }
                    return Ok(());
                }
                Err(reason) => {
                    // What OpenJOC held back from the unit before still plays.
                    out.extend_from_slice(&self.scratch);
                    // Say so when the bed takes over, not at every retry.
                    if self.rejected == 0 {
                        eprintln!(
                            "atmos67: no Atmos decoding for this E-AC-3 stream ({reason}); playing its channel bed"
                        );
                    }
                }
            }
        }
        let had_core = self.core.is_some();
        let core = Ffmpeg::get_or_open(&mut self.core, Id::EAC3)?;
        if had_core && self.rejected == 0 {
            // The bed decoder last saw some other part of the stream.
            core.reset();
        }
        self.rejected += 1;
        core.decode(unit, layout, panner, out)
    }

    /// Plays out held audio and forgets the stream; called when it stops.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        self.joc.flush(out);
        if let Some(core) = &mut self.core {
            core.reset();
        }
        self.rejected = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openjoc_api::OpenJocConfig;
    use openjoc_scene::SpeakerLayout;

    /// 1536 frames, one JOC access unit, taking `ms` to decode.
    fn units(pace: &mut Pace, count: usize, ms: u64) -> Option<f64> {
        (0..count).filter_map(|_| pace.record(Duration::from_millis(ms), 1536)).last()
    }

    #[test]
    fn a_decoder_slower_than_real_time_is_caught_after_a_window() {
        let mut pace = Pace::new();
        // 32 ms of audio a unit: 50 ms is 1.56 times real time.
        assert_eq!(units(&mut pace, PACE_SKIP_UNITS as usize + 62, 50), None);
        let share = units(&mut pace, 1, 50).unwrap();
        assert!((share - 50.0 / 32.0).abs() < 1e-9, "{share}");
    }

    #[test]
    fn a_decoder_that_keeps_up_is_left_alone() {
        let mut pace = Pace::new();
        // The units that set the session up may take long.
        assert_eq!(units(&mut pace, PACE_SKIP_UNITS as usize, 1000), None);
        assert_eq!(units(&mut pace, 1000, 20), None);
    }

    #[test]
    fn a_burst_without_a_frame_is_an_error() {
        let speakers = SpeakerLayout::preset("5.1").unwrap();
        let layout = Layout::from_openjoc(&speakers).unwrap();
        let panner = Panner::new(&layout);
        let mut eac3 = Eac3::new(Joc::new(OpenJocConfig::default().with_speaker_layout(speakers)).unwrap());
        let mut out = Vec::new();
        // Past the first few bursts OpenJOC is no longer tried: then only the
        // bed decoder sees them.
        for _ in 0..=GIVE_UP_AFTER {
            assert!(eac3.decode(&[0xA5; 64], &layout, &panner, &mut out).is_err());
        }
    }

    #[test]
    fn secondary_programme_in_a_burst_does_not_stop_openjoc() {
        let speakers = SpeakerLayout::preset("5.1").unwrap();
        let layout = Layout::from_openjoc(&speakers).unwrap();
        let panner = Panner::new(&layout);
        let mut capture = crate::iec61937::Capture::new(2, 192_000);
        capture.feed(include_bytes!("../../tests/fixtures/joc.spdif"));
        let mut bursts = Vec::new();
        while let Some((_, payload)) = capture.next_burst() {
            bursts.push(payload.to_vec());
        }
        // Append an E-AC-3 independent frame of substream 1 (secondary programme).
        let mut secondary = vec![0u8; 16];
        secondary[0] = 0x0B;
        secondary[1] = 0x77;
        secondary[2] = 1 << 3; // stream_type 0, substream 1
        secondary[3] = 7; // 8 words = 16 bytes
        secondary[5] = 16 << 3;
        let mut eac3 = Eac3::new(Joc::new(OpenJocConfig::default().with_speaker_layout(speakers)).unwrap());
        let mut out = Vec::new();
        for burst in &bursts {
            let mut combined = burst.clone();
            combined.extend_from_slice(&secondary);
            eac3.decode(&combined, &layout, &panner, &mut out).unwrap();
        }
        eac3.flush(&mut out);
        assert_eq!(eac3.rejected, 0);
        assert!(eac3.core.is_none());
        assert!(!out.is_empty());
    }
}
