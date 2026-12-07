//! Stereo PCM spread over the room by libavfilter's `surround` filter, an
//! STFT upmixer in the FreeSurround tradition: each frequency bin goes where
//! its level and phase difference between the channels place it, so a sound
//! panned to the middle comes from the centre speaker and what the channels
//! do not share (reverberation, ambience) from the surrounds. The 7.1 it makes
//! goes onto the layout as a bed.

use ffmpeg_next::format::Sample;
use ffmpeg_next::format::sample::Type;
use ffmpeg_next::{ChannelLayout, filter, frame};

const RATE: u32 = 48_000;

/// The filter's channels, in the order of a frame of its output.
pub const CHANNELS: [&str; 8] = ["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"];

/// Frames the output trails the input by: half the analysis window. The
/// filter puts out a hop (also half the window) at a time, so the output can
/// trail by up to twice this, which must stay under the decoder's
/// `MAX_LAG_FRAMES` or silence is inserted. The window is 2048, not the
/// filter's 4096, for that reason.
pub const LATENCY_FRAMES: usize = 1024;

/// No LFE: bass management sends the lows to the subwoofers already. The
/// filter takes and gives planar float, so nothing converts formats (the
/// package's FFmpeg has no aresample).
const FILTERS: &str = "surround=chl_out=7.1:lfe=0:win_size=2048";

pub struct Upmix {
    graph: filter::Graph,
    /// Frames in and out since the filter was made.
    pushed: u64,
    produced: u64,
    frame: frame::Audio,
}

impl Upmix {
    pub fn new() -> Result<Self, String> {
        ffmpeg_next::init().map_err(|e| e.to_string())?;
        Ok(Self { graph: graph()?, pushed: 0, produced: 0, frame: frame::Audio::empty() })
    }

    /// Appends the upmixed frames of interleaved 48 kHz `stereo` to `out`,
    /// `CHANNELS` to a frame.
    pub fn push(&mut self, stereo: &[f32], out: &mut Vec<f32>) -> Result<(), String> {
        let frames = stereo.len() / 2;
        if frames == 0 {
            return Ok(());
        }
        let mut input = frame::Audio::new(Sample::F32(Type::Planar), frames, ChannelLayout::STEREO);
        input.set_rate(RATE);
        input.set_pts(Some(self.pushed as i64));
        for side in 0..2 {
            let plane = input.data_mut(side).as_chunks_mut::<4>().0;
            for (bytes, sample) in plane.iter_mut().zip(stereo[side..frames * 2].iter().step_by(2)) {
                *bytes = sample.to_le_bytes();
            }
        }
        self.graph.get("in").expect("made in graph()").source().add(&input).map_err(|e| e.to_string())?;
        self.pushed += frames as u64;
        let mut sink = self.graph.get("out").expect("made in graph()");
        // Anything but a frame (EAGAIN) means the filter wants more input.
        while sink.sink().frame(&mut self.frame).is_ok() {
            let samples = self.frame.samples();
            let start = out.len();
            out.resize(start + samples * CHANNELS.len(), 0.0);
            for channel in 0..CHANNELS.len() {
                let plane = self.frame.data(channel)[..samples * 4].as_chunks::<4>().0;
                for (i, bytes) in plane.iter().enumerate() {
                    out[start + i * CHANNELS.len() + channel] = f32::from_le_bytes(*bytes);
                }
            }
            self.produced += samples as u64;
        }
        Ok(())
    }

    /// Frames currently buffered inside the filter, waiting for more input or
    /// `finish`.
    pub fn held(&self) -> u64 {
        self.pushed.saturating_sub(self.produced)
    }

    /// Plays out what the filter holds, so that as many frames have come out
    /// as went in, and starts over. The last ones come from silence.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        let owed = self.held() as usize;
        if owed == 0 {
            return Ok(());
        }
        let start = out.len();
        let silence = vec![0.0; 2 * LATENCY_FRAMES];
        // A hop of silence brings out a hop; a few more than needed, in case.
        for _ in 0..owed / LATENCY_FRAMES + 4 {
            if out.len() >= start + owed * CHANNELS.len() {
                break;
            }
            self.push(&silence, out)?;
        }
        out.truncate(start + owed * CHANNELS.len());
        *self = Self::new()?;
        Ok(())
    }
}

fn graph() -> Result<filter::Graph, String> {
    let find = |name| filter::find(name).ok_or_else(|| format!("libavfilter has no {name} filter"));
    let mut graph = filter::Graph::new();
    let args = format!("time_base=1/{RATE}:sample_rate={RATE}:sample_fmt=fltp:channel_layout=stereo");
    graph.add(&find("abuffer")?, "in", &args).map_err(|e| e.to_string())?;
    graph.add(&find("abuffersink")?, "out", "").map_err(|e| e.to_string())?;
    graph
        .output("in", 0)
        .and_then(|p| p.input("out", 0))
        .and_then(|p| p.parse(FILTERS))
        .map_err(|e| format!("{FILTERS}: {e}"))?;
    graph.validate().map_err(|e| e.to_string())?;
    Ok(graph)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic white noise in [-1, 1).
    fn noise(seed: u64, frames: usize) -> Vec<f32> {
        let mut state = seed;
        (0..frames)
            .map(|_| {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (state >> 40) as f32 / (1u64 << 23) as f32 - 1.0
            })
            .collect()
    }

    /// Mean power per channel of `stereo` upmixed, skipping the first second.
    fn powers(stereo: &[f32]) -> Vec<f32> {
        let mut upmix = Upmix::new().unwrap();
        let mut out = Vec::new();
        // In pieces, as the capture comes.
        for chunk in stereo.chunks(2 * 441) {
            upmix.push(chunk, &mut out).unwrap();
        }
        let frames: Vec<&[f32; 8]> = out.as_chunks::<8>().0.iter().skip(RATE as usize).collect();
        (0..CHANNELS.len())
            .map(|c| frames.iter().map(|f| f[c] * f[c]).sum::<f32>() / frames.len() as f32)
            .collect()
    }

    fn interleave(left: &[f32], right: &[f32]) -> Vec<f32> {
        left.iter().zip(right).flat_map(|(l, r)| [*l, *r]).collect()
    }

    fn index(name: &str) -> usize {
        CHANNELS.iter().position(|c| *c == name).unwrap()
    }

    #[test]
    fn the_middle_plays_from_the_front_and_not_the_surrounds() {
        let mono = noise(1, 3 * RATE as usize);
        let p = powers(&interleave(&mono, &mono));
        assert!(p[index("FC")] > 0.1 * p[index("FL")], "{p:?}");
        for name in ["BL", "BR", "SL", "SR", "LFE"] {
            assert!(p[index(name)] < 1e-3 * p[index("FC")], "{name}: {p:?}");
        }
    }

    #[test]
    fn what_the_channels_do_not_share_reaches_the_surrounds() {
        let (left, right) = (noise(1, 3 * RATE as usize), noise(2, 3 * RATE as usize));
        let p = powers(&interleave(&left, &right));
        for name in ["BL", "BR", "SL", "SR"] {
            assert!(p[index(name)] > 0.1 * p[index("FL")], "{name}: {p:?}");
        }
    }

    #[test]
    fn a_click_comes_out_latency_frames_later() {
        let mut stereo = vec![0.0; 2 * RATE as usize];
        stereo[2 * 30_000] = 1.0;
        stereo[2 * 30_000 + 1] = 1.0;
        let mut upmix = Upmix::new().unwrap();
        let mut out = Vec::new();
        upmix.push(&stereo, &mut out).unwrap();
        let loudest = out
            .as_chunks::<8>()
            .0
            .iter()
            .map(|f| f.iter().map(|s| s.abs()).sum::<f32>())
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0;
        assert_eq!(loudest, 30_000 + LATENCY_FRAMES);
    }

    #[test]
    fn finishing_gives_back_as_many_frames_as_went_in() {
        let mut upmix = Upmix::new().unwrap();
        let mut out = Vec::new();
        for frames in [100, 4000, 1, 777] {
            upmix.push(&noise(3, 2 * frames), &mut out).unwrap();
        }
        upmix.finish(&mut out).unwrap();
        assert_eq!(out.len(), (100 + 4000 + 1 + 777) * CHANNELS.len());
        // And it starts over: the next push is counted afresh.
        out.clear();
        upmix.push(&noise(4, 2 * 50), &mut out).unwrap();
        upmix.finish(&mut out).unwrap();
        assert_eq!(out.len(), 50 * CHANNELS.len());
    }
}
