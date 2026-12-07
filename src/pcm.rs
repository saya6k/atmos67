//! Plain PCM in the capture: stereo music and menu sounds, or multichannel
//! LPCM decoded by Kodi (FLAC, Opus, AAC, LPCM) without transcoding to AC-3.
//! Played as a channel bed, so the correction applies to it as to everything
//! else.
//!
//! Kodi passes bitstreams through as 16-bit samples only (2 channels, or 8
//! for HBR), so capture in another sample format or channel count is PCM
//! throughout. In 16-bit 2- or 8-channel capture the two can follow each
//! other without the device being reopened, and are told apart by the
//! IEC 61937 sync word that starts every burst. Bursts, and the pause
//! bursts between them, come at least every 47 ms (an AC-3 or DTS frame at
//! 44.1 kHz), so capture that has gone `QUIET_MS` without one is PCM. While
//! it is, everything before the next sync word is PCM; the bitstream begins
//! with that word. Bitstream data is never played as PCM: the burst payload
//! and the holdoff after the last burst are dropped before PCM resumes.

use ffmpeg_next::format::Sample;
use ffmpeg_next::format::sample::Type;
use ffmpeg_next::software::resampling;
use ffmpeg_next::{ChannelLayout, frame};

use crate::iec61937::{HEADER_BYTES, SYNC, burst_padded_len};

/// Rate of everything downstream.
pub const RATE: u32 = 48_000;

/// Initial capture without a sync word for this long is PCM.
const QUIET_MS: u64 = 50;

/// Quiet time required after a burst payload finishes before switching back
/// to PCM: longer than two 48 kHz burst periods so one corrupted sync word
/// cannot turn a live bitstream into PCM noise.
const POST_SYNC_QUIET_MS: u64 = 100;

/// Capture sample formats, by their ALSA names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    S16,
    S32,
    F32,
}

impl Format {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "S16_LE" => Self::S16,
            "S32_LE" => Self::S32,
            "FLOAT_LE" => Self::F32,
            _ => return None,
        })
    }

    pub fn bytes(self) -> usize {
        match self {
            Self::S16 => 2,
            Self::S32 | Self::F32 => 4,
        }
    }
}

/// Channel ordering of multichannel LPCM capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelOrder {
    /// Linux ALSA default (`snd-aloop` without a driver chmap): FL FR BL BR FC LFE SL SR.
    Alsa,
    /// WAV / FFmpeg / ITU-R SMPTE order: FL FR FC LFE BL BR SL SR.
    Smpte,
    /// HDMI CEA-861 order: FL FR LFE FC BL BR SL SR.
    Cea,
}

impl ChannelOrder {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "alsa" => Self::Alsa,
            "smpte" => Self::Smpte,
            "cea" => Self::Cea,
            _ => return None,
        })
    }

    /// Channel names for `count` (`2..=8`) interleaved LPCM channels.
    /// Single-surround layouts (4.0, 5.0, 5.1, 6.1) name the surround pair
    /// `SL`/`SR`, matching `decode::ffmpeg`, so they play on the side speakers
    /// of a 7.1/7.1.4 layout.
    pub fn channels(self, count: usize) -> &'static [&'static str] {
        match (self, count) {
            (_, 2) => &["FL", "FR"],
            (Self::Alsa | Self::Cea, 3) => &["FL", "FR", "LFE"],
            (Self::Smpte, 3) => &["FL", "FR", "FC"],
            (_, 4) => &["FL", "FR", "SL", "SR"],
            (Self::Alsa, 5) => &["FL", "FR", "SL", "SR", "FC"],
            (Self::Smpte | Self::Cea, 5) => &["FL", "FR", "FC", "SL", "SR"],
            (Self::Alsa, 6) => &["FL", "FR", "SL", "SR", "FC", "LFE"],
            (Self::Smpte, 6) => &["FL", "FR", "FC", "LFE", "SL", "SR"],
            (Self::Cea, 6) => &["FL", "FR", "LFE", "FC", "SL", "SR"],
            (Self::Alsa, 7) => &["FL", "FR", "SL", "SR", "FC", "LFE", "BC"],
            (Self::Smpte, 7) => &["FL", "FR", "FC", "LFE", "BC", "SL", "SR"],
            (Self::Cea, 7) => &["FL", "FR", "LFE", "FC", "SL", "SR", "BC"],
            (Self::Alsa, 8) => &["FL", "FR", "BL", "BR", "FC", "LFE", "SL", "SR"],
            (Self::Smpte, 8) => &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"],
            (Self::Cea, 8) => &["FL", "FR", "LFE", "FC", "BL", "BR", "SL", "SR"],
            _ => &[],
        }
    }
}

/// Splits 16-bit capture into PCM, returned, and bitstream, left to the
/// IEC 61937 depacketizer which reads the same capture.
pub struct Gate {
    frame: usize,
    quiet: usize,
    post_quiet: usize,
    /// Capture not yet given out as PCM or dropped.
    pending: Vec<u8>,
    /// Bytes of the current IEC 61937 burst payload still to discard.
    skip_burst: usize,
    /// Bytes fed so far, to keep what is given out on frame boundaries.
    position: u64,
    /// A sync word has been seen.
    synced: bool,
    pcm: bool,
}

impl Gate {
    pub fn new(channels: usize, rate: u32) -> Self {
        let frame = channels.max(1) * 2;
        let rate = u64::from(rate.max(1));
        let quiet = (rate * QUIET_MS).div_ceil(1000) as usize * frame;
        let post_quiet = (rate * POST_SYNC_QUIET_MS).div_ceil(1000) as usize * frame;
        Self {
            frame,
            quiet,
            post_quiet,
            pending: Vec::new(),
            skip_burst: 0,
            position: 0,
            synced: false,
            pcm: false,
        }
    }

    /// Bytes currently buffered inside the gate (waiting for a split sync word
    /// or quiet holdoff).
    pub fn pending_bytes(&self) -> usize {
        self.pending.len()
    }

    /// Takes the next capture bytes and appends what is PCM to `out`, in
    /// whole frames.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        self.pending.extend_from_slice(bytes);
        self.position += bytes.len() as u64;
        loop {
            if self.skip_burst > 0 {
                let drop = self.skip_burst.min(self.pending.len());
                self.pending.drain(..drop);
                self.skip_burst -= drop;
                if self.skip_burst > 0 {
                    return;
                }
            }
            // Sync words start on 16-bit samples of the capture. A read may end
            // mid-sample, so `pending` need not start on one.
            let first_sample = ((self.position - self.pending.len() as u64) % 2) as usize;
            let first_sync = (first_sample..self.pending.len().saturating_sub(3))
                .step_by(2)
                .find(|&i| self.pending[i..i + 4] == SYNC);
            if let Some(first) = first_sync {
                let sync_abs = self.position - self.pending.len() as u64 + first as u64;
                // Before any sync word, capture quiet long enough is PCM too.
                if self.pcm || (!self.synced && first >= self.quiet) {
                    self.give(first, out);
                }
                self.pcm = false;
                self.synced = true;
                let sync_offset = (sync_abs - (self.position - self.pending.len() as u64)) as usize;
                self.pending.drain(..sync_offset);
                if self.pending.len() < HEADER_BYTES {
                    return;
                }
                // In 8-channel capture, a 2-channel IEC 61937 burst sits in
                // channels 0-1 of consecutive 16-byte frames (channels 2-7 zero),
                // so its Pc/Pd word is at `self.frame..self.frame + 4`.
                if self.frame > 4
                    && sync_abs.is_multiple_of(self.frame as u64)
                    && self.pending[4..8] == [0, 0, 0, 0]
                {
                    if self.pending.len() < self.frame + 4 {
                        return;
                    }
                    if self.pending[4..self.frame].iter().all(|&b| b == 0)
                        && self.pending[self.frame..self.frame + 4] != SYNC
                    {
                        let mut header = [0u8; HEADER_BYTES];
                        header[..4].copy_from_slice(&SYNC);
                        header[4..8].copy_from_slice(&self.pending[self.frame..self.frame + 4]);
                        let padded = burst_padded_len(&header);
                        self.pending.drain(..self.frame + 4);
                        self.skip_burst = (self.frame - 4) + padded.div_ceil(4) * self.frame;
                        continue;
                    }
                }
                let padded = burst_padded_len(&self.pending[..HEADER_BYTES]);
                self.pending.drain(..HEADER_BYTES);
                self.skip_burst = padded;
                continue;
            }
            if !self.pcm {
                let need = if self.synced { self.post_quiet } else { self.quiet };
                if self.pending.len() < need {
                    return;
                }
                self.pcm = true;
                if self.synced {
                    // The stuffing after the last burst and the start of the
                    // PCM cannot be told apart, so the holdoff window is dropped.
                    self.pending.drain(..need);
                }
            }
            self.give(self.pending.len().saturating_sub(SYNC.len() - 1), out);
            return;
        }
    }

    /// Gives out the first `len` pending bytes as whole frames and drops the
    /// rest of them.
    fn give(&mut self, len: usize, out: &mut Vec<u8>) {
        let start = self.position - self.pending.len() as u64;
        let skip = (self.frame - (start % self.frame as u64) as usize) % self.frame;
        if len > skip {
            let whole = (len - skip) / self.frame * self.frame;
            out.extend_from_slice(&self.pending[skip..skip + whole]);
            self.pending.drain(..skip + whole);
        } else {
            self.pending.drain(..len.min(self.pending.len()));
        }
    }
}

/// Interleaved PCM (`2..=8` channels) in any capture format and rate, as
/// interleaved FLOAT32 at 48 kHz.
pub struct Pcm {
    channels: usize,
    format: Format,
    rate: u32,
    resampler: Option<resampling::Context>,
    /// Bytes short of a whole frame.
    carry: Vec<u8>,
    samples: Vec<f32>,
}

impl Pcm {
    pub fn new(channels: usize, format: Format, rate: u32) -> Result<Self, String> {
        let resampler = make_resampler(channels, rate)?;
        Ok(Self { channels, format, rate, resampler, carry: Vec::new(), samples: Vec::new() })
    }

    /// Discards buffered filter tail and partial frame bytes when switching
    /// away from PCM, so the previous PCM does not leak into the next.
    pub fn reset(&mut self) -> Result<(), String> {
        self.carry.clear();
        self.resampler = make_resampler(self.channels, self.rate)?;
        Ok(())
    }

    /// Appends the frames of `bytes` to `out`.
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<f32>) -> Result<(), String> {
        self.carry.extend_from_slice(bytes);
        let frame = self.channels * self.format.bytes();
        let whole = self.carry.len() / frame * frame;
        self.samples.clear();
        let data = &self.carry[..whole];
        match self.format {
            Format::S16 => self.samples.extend(
                data.as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0),
            ),
            Format::S32 => self.samples.extend(
                data.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b) as f32 / 2_147_483_648.0),
            ),
            Format::F32 => self.samples.extend(data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b))),
        }
        self.carry.drain(..whole);
        let frames = self.samples.len() / self.channels;
        let Some(resampler) = &mut self.resampler else {
            out.extend_from_slice(&self.samples);
            return Ok(());
        };
        if frames == 0 {
            return Ok(());
        }
        let float = Sample::F32(Type::Packed);
        let layout = ChannelLayout::default(self.channels as i32);
        let mut input = frame::Audio::new(float, frames, layout);
        input.set_rate(self.rate);
        input.plane_mut::<f32>(0)[..frames * self.channels].copy_from_slice(&self.samples);
        // Room for every frame the input makes, and what the filter held back.
        let expected = (frames as u64 * u64::from(RATE)).div_ceil(u64::from(self.rate)) as usize;
        let delay = resampler.delay().map_or(0, |d| d.output.max(0) as usize);
        let margin = 64 * RATE.div_ceil(self.rate) as usize;
        let room = expected + delay + margin;
        let mut output = frame::Audio::new(float, room, layout);
        resampler.run(&input, &mut output).map_err(|e| e.to_string())?;
        out.extend_from_slice(&output.plane::<f32>(0)[..output.samples() * self.channels]);
        Ok(())
    }
}

fn make_resampler(channels: usize, rate: u32) -> Result<Option<resampling::Context>, String> {
    if rate == RATE {
        return Ok(None);
    }
    let float = Sample::F32(Type::Packed);
    let layout = ChannelLayout::default(channels as i32);
    Ok(Some(resampling::Context::get(float, layout, rate, float, layout, RATE).map_err(|e| e.to_string())?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A burst header and `payload` bytes, as a transmitter would send them.
    fn burst(payload: usize) -> Vec<u8> {
        let mut out = SYNC.to_vec();
        out.extend_from_slice(&[0x15, 0, payload as u8, (payload >> 8) as u8]);
        out.extend((0..payload).map(|i| (i % 251) as u8 | 1));
        out
    }

    /// Stereo 16-bit PCM of `frames` frames that say which they are (up to
    /// 32768) and never make a sync word.
    fn pcm(frames: usize) -> Vec<u8> {
        (0..frames).flat_map(|k| [k as u8, (k >> 8) as u8 & 0x7F, 1, 2]).collect()
    }

    /// Whether `part` is a run of whole frames of `whole`.
    fn whole_frames_of(part: &[u8], whole: &[u8]) -> bool {
        let Some(at) = whole.windows(4).position(|w| w == &part[..4]) else { return false };
        at.is_multiple_of(4) && part.len().is_multiple_of(4) && whole.get(at..at + part.len()) == Some(part)
    }

    fn run(gate: &mut Gate, input: &[u8], piece: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in input.chunks(piece) {
            gate.feed(chunk, &mut out);
        }
        out
    }

    const QUIET_FRAMES: usize = 48_000 * QUIET_MS as usize / 1000;

    #[test]
    fn pcm_from_the_start_plays_once_quiet_long_enough() {
        let input = pcm(10 * QUIET_FRAMES);
        let out = run(&mut Gate::new(2, 48_000), &input, 4096);
        // All but a frame or so held back for a split sync word.
        assert!(out.len() >= input.len() - 8 && input.starts_with(&out), "{} of {}", out.len(), input.len());
        // Nothing before the capture has been quiet long enough.
        assert!(run(&mut Gate::new(2, 48_000), &pcm(QUIET_FRAMES - 10), 4096).is_empty());
    }

    #[test]
    fn pcm_ends_exactly_where_the_bitstream_starts_at_any_split() {
        let tune = pcm(2 * QUIET_FRAMES);
        let input = [tune.clone(), burst(600), vec![0; 400], burst(600)].concat();
        // The last in one read, as at the start of a capture.
        for piece in [1, 2, 3, 7, 4096, input.len()] {
            let out = run(&mut Gate::new(2, 48_000), &input, piece);
            assert_eq!(out, tune, "pieces of {piece}");
        }
    }

    #[test]
    fn the_end_of_a_bitstream_is_never_played() {
        let after = pcm(3 * QUIET_FRAMES);
        let input = [burst(6000), after.clone()].concat();
        for piece in [5, 4096] {
            let out = run(&mut Gate::new(2, 48_000), &input, piece);
            // Some PCM is lost with the end of the burst, none of the burst plays.
            assert!(!out.is_empty() && whole_frames_of(&out, &after), "pieces of {piece}");
        }
    }

    #[test]
    fn a_bitstream_with_short_gaps_never_becomes_pcm() {
        // Sync to sync well within the 50 ms.
        let gap = vec![0; (QUIET_FRAMES - 300) * 4];
        let input = [burst(600), gap.clone(), burst(600), gap.clone(), burst(600)].concat();
        // At any split, including through a sync word.
        for piece in [1000, 7, 4093] {
            assert!(run(&mut Gate::new(2, 48_000), &input, piece).is_empty(), "pieces of {piece}");
        }
    }

    #[test]
    fn a_bitstream_read_in_odd_pieces_never_becomes_pcm() {
        // E-AC-3 at 192 kHz stereo: a burst and its stuffing every 32 ms.
        let mut period = burst(4096);
        period.resize(6144 * 4, 0);
        let input = period.repeat(20);
        for first in [1, 3, 4097] {
            let mut gate = Gate::new(2, 192_000);
            let mut out = Vec::new();
            gate.feed(&input[..first], &mut out);
            for chunk in input[first..].chunks(16_384) {
                gate.feed(chunk, &mut out);
            }
            assert!(out.is_empty(), "first read of {first}: {} bytes given out", out.len());
        }
    }

    #[test]
    fn given_out_pcm_stays_on_frame_boundaries() {
        // A burst of odd length, padded to whole frames as in a real stream.
        let mut input = burst(601);
        input.resize(input.len().div_ceil(4) * 4, 0);
        let after = pcm(3 * QUIET_FRAMES);
        input.extend_from_slice(&after);
        for piece in [333, 1001, 4096] {
            let out = run(&mut Gate::new(2, 48_000), &input, piece);
            assert!(!out.is_empty() && whole_frames_of(&out, &after), "pieces of {piece}");
        }
    }

    #[test]
    fn converts_each_format_at_48_khz_as_it_is() {
        let s16: Vec<u8> = [16_384i16, -32_768].iter().flat_map(|s| s.to_le_bytes()).collect();
        let s32: Vec<u8> = [1_073_741_824i32, i32::MIN].iter().flat_map(|s| s.to_le_bytes()).collect();
        let f32: Vec<u8> = [0.5f32, -1.0].iter().flat_map(|s| s.to_le_bytes()).collect();
        for (format, bytes) in [(Format::S16, s16), (Format::S32, s32), (Format::F32, f32)] {
            let mut stereo = Pcm::new(2, format, 48_000).unwrap();
            let mut out = Vec::new();
            // Split mid-frame: the rest of the frame waits for the next push.
            stereo.push(&bytes[..3], &mut out).unwrap();
            stereo.push(&bytes[3..], &mut out).unwrap();
            assert_eq!(out, [0.5, -1.0], "{format:?}");
        }
    }

    #[test]
    fn resamples_44_1_khz_to_48_khz_keeping_the_pitch() {
        let mut stereo = Pcm::new(2, Format::F32, 44_100).unwrap();
        let tone = |i: usize| (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin() as f32 * 0.5;
        let bytes: Vec<u8> = (0..44_100).flat_map(|i| [tone(i), tone(i)]).flat_map(f32::to_le_bytes).collect();
        let mut out = Vec::new();
        for chunk in bytes.chunks(16_384) {
            stereo.push(chunk, &mut out).unwrap();
        }
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        // One second in, about one second out (less what the filter holds).
        assert!((47_800..=48_000).contains(&left.len()), "{}", left.len());
        // 1 kHz at 48 kHz crosses zero upward 1000 times a second.
        let middle = &left[4_800..43_200];
        let crossings = middle.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((799..=801).contains(&crossings), "{crossings}");
        let peak = middle.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.01, "{peak}");
    }

    #[test]
    fn resamples_low_sample_rate_without_losing_samples() {
        let mut stereo = Pcm::new(2, Format::F32, 8_000).unwrap();
        let tone = |i: usize| (2.0 * std::f64::consts::PI * 500.0 * i as f64 / 8_000.0).sin() as f32 * 0.5;
        let bytes: Vec<u8> = (0..8_000).flat_map(|i| [tone(i), tone(i)]).flat_map(f32::to_le_bytes).collect();
        let mut out = Vec::new();
        for chunk in bytes.chunks(1024) {
            stereo.push(chunk, &mut out).unwrap();
        }
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        assert!((47_600..=48_000).contains(&left.len()), "{}", left.len());
        let middle = &left[4_800..43_200];
        let crossings = middle.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((399..=401).contains(&crossings), "{crossings}");
    }

    #[test]
    fn reset_clears_buffered_tail_and_partial_frame() {
        let mut stereo = Pcm::new(2, Format::F32, 44_100).unwrap();
        let loud: Vec<u8> = [0.5f32; 2 * 1024].iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut out = Vec::new();
        stereo.push(&loud[..loud.len() - 3], &mut out).unwrap();
        stereo.reset().unwrap();
        out.clear();
        let silence = vec![0u8; 2 * 256 * 4];
        stereo.push(&silence, &mut out).unwrap();
        assert!(out.iter().all(|s| *s == 0.0), "stale tail leaked after reset");
    }

    #[test]
    fn gate_quiet_window_stays_nonzero_at_low_rates() {
        let mut gate = Gate::new(2, 10);
        let mut out = Vec::new();
        gate.feed(&[1, 2], &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn long_burst_and_single_corrupted_sync_never_become_pcm() {
        // A burst longer than 50 ms (e.g. 32 kHz DTS-III or large E-AC-3) must
        // never leak its payload as PCM.
        let long = [burst(12_000), vec![0; 1024], burst(12_000)].concat();
        assert!(run(&mut Gate::new(2, 48_000), &long, 4096).is_empty());

        // One corrupted sync word in a 48 kHz 32 ms bitstream (64 ms gap).
        let mut damaged = burst(1024);
        damaged.resize(1536 * 4, 0);
        let mut bad = damaged.clone();
        bad[0] ^= 0xFF;
        let stream = [damaged.clone(), bad, damaged].concat();
        assert!(run(&mut Gate::new(2, 48_000), &stream, 4096).is_empty());
    }

    #[test]
    fn eight_channel_gate_blocks_hbr_and_widened_stereo_but_passes_lpcm() {
        // Real TrueHD-in-MAT 8-channel capture must never leak as PCM.
        let mat = include_bytes!("../tests/fixtures/tones-truehd-5.1.spdif");
        assert!(run(&mut Gate::new(8, 192_000), mat, 16_384).is_empty());

        // Widened 2-channel E-AC-3 inside 8-channel frames must never leak either.
        let joc = include_bytes!("../tests/fixtures/joc.spdif");
        let wide: Vec<u8> = joc.chunks(4).flat_map(|f| [f, &[0u8; 12]].concat()).collect();
        assert!(run(&mut Gate::new(8, 192_000), &wide, 16_384).is_empty());

        // 8-channel 16-bit LPCM plays out on 16-byte frame boundaries.
        let lpcm: Vec<u8> = (0..10 * QUIET_FRAMES)
            .flat_map(|k| [k as u8, (k >> 8) as u8 & 0x7F, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14])
            .collect();
        let out = run(&mut Gate::new(8, 48_000), &lpcm, 4093);
        assert!(out.len() >= lpcm.len() - 32 && out.len().is_multiple_of(16) && lpcm.starts_with(&out));
    }

    #[test]
    fn resamples_multichannel_pcm_keeping_channels_isolated() {
        for channels in 2..=8 {
            let mut pcm = Pcm::new(channels, Format::F32, 96_000).unwrap();
            let frames = 9_600;
            let mut input = vec![0.0f32; frames * channels];
            for i in 0..frames {
                let s = (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 96_000.0).sin() as f32 * 0.5;
                input[i * channels + (channels - 1)] = s;
            }
            let bytes: Vec<u8> = input.iter().flat_map(|s| s.to_le_bytes()).collect();
            let mut out = Vec::new();
            pcm.push(&bytes, &mut out).unwrap();
            let out_frames = out.len() / channels;
            assert!((4_700..=4_800).contains(&out_frames), "{channels}ch: {out_frames}");
            for c in 0..channels {
                let peak = (500..out_frames - 500)
                    .map(|i| out[i * channels + c].abs())
                    .fold(0f32, f32::max);
                if c == channels - 1 {
                    assert!((peak - 0.5).abs() < 0.02, "{channels}ch ch{c}: {peak}");
                } else {
                    assert!(peak < 1e-4, "{channels}ch ch{c} leaked {peak}");
                }
            }
        }
    }
}
