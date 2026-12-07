//! Reads HDMI capture (S16LE PCM, 2- or 8-channel, carrying IEC 61937
//! bursts) on stdin, decodes the audio and renders it to the given speaker
//! layout, writing interleaved FLOAT32LE PCM on stdout. Plain stereo or
//! multichannel LPCM (2 to 8 channels, in any of the formats `pcm` reads) is
//! played as a channel bed.

mod aes67;
mod calibrate;
mod dante;
mod decode;
mod dsp;
mod iec61937;
mod latency;
mod layout;
mod mat;
mod measure;
mod pcm;
mod render;
mod room;
mod send;
mod upmix;

use std::error::Error;
use std::io::{self, Read, Write};

use decode::dts::Dts;
use decode::eac3::Eac3;
use decode::ffmpeg::{Ffmpeg, Id};
use decode::joc::Joc;
use decode::truehd::TrueHd;
use iec61937::{
    Capture, DATA_TYPE_AC3, DATA_TYPE_DTS, DATA_TYPE_DTS_HD, DATA_TYPE_EAC3, DATA_TYPE_MAT,
    dts_hd_frame,
};
use layout::Layout;
use render::{BedMix, Panner};
use openjoc_api::OpenJocConfig;
use openjoc_scene::SpeakerLayout;

const USAGE: &str = "usage: atmos67 (--layout PRESET | --layout-file LAYOUT.json) [--input-channels 2..8] [--input-rate HZ]
           [--input-format S16_LE|S32_LE|FLOAT_LE] [--pcm-order alsa|smpte|cea] [--pcm-channel] [--upmix] < capture > speakers.f32le
       atmos67 (--layout PRESET | --layout-file LAYOUT.json) --aes67-sources > status.json
       atmos67 (--layout PRESET | --layout-file LAYOUT.json) --aes67-send --ptp-gmid ID [--ptp-domain N] [--aes67-address A.B.C.D] [--aes67-buffer-ms MS]
           [--dsp SECS_EXPORT_DIR] [--volume DB] [--control SOCKET] [--streams STREAMS.json] [--pcm-channel] < speakers.f32le
       atmos67 (--layout PRESET | --layout-file LAYOUT.json) --write-design DIR [--base SECS_EXPORT_DIR]
           [--subs N] [--crossover front|center|surround|back|top=HZ]... [--slope 12|24]
           [--trim ROLE=DB]... [--delay ROLE=MS]...
       atmos67 (--layout PRESET | --layout-file LAYOUT.json) --dsp DIR --dsp-only < speakers.f32le > corrected.f32le
       atmos67 calibrate start (--layout PRESET | --layout-file LAYOUT.json) --subs N --project DIR --control SOCKET --mic ALSA_DEVICE [--mic-cal FILE]
       atmos67 calibrate measure --project DIR --control SOCKET --mic ALSA_DEVICE --position N
       atmos67 calibrate finish --project DIR --control SOCKET --mic ALSA_DEVICE --out DIR
       atmos67 calibrate latency --control SOCKET --mic ALSA_DEVICE [--channel N]
       atmos67 dante list [--seconds N]
       atmos67 dante aes67 --device NAME [--ipv4 IP --port N] [--off]
       atmos67 dante connect --device NAME [--ipv4 IP --port N --protocol V] --stream STREAM --control SOCKET [--first-channel N]";

const OUTPUT_RATE: u64 = 48_000;

/// How far output may trail the input clock before silence is inserted. Two
/// E-AC-3 access units: steady decoding trails by about one and never
/// triggers it.
const MAX_LAG_FRAMES: u64 = 2 * 1536;

/// Output frames without a decodable burst that count as the stream having
/// stopped: one and a half E-AC-3 burst periods.
const GAP_FRAMES: u64 = 1536 * 3 / 2;

/// Errors go to stderr as text, which the Kodi add-on shows as it is.
fn main() {
    if let Err(error) = run() {
        eprintln!("atmos67: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    if std::env::args().nth(1).as_deref() == Some("calibrate") {
        return calibration(std::env::args().skip(2));
    }
    if std::env::args().nth(1).as_deref() == Some("dante") {
        return dante_command(std::env::args().skip(2));
    }
    let mut speakers = None;
    let mut input_channels = 2usize;
    // HDMI carries compressed audio at four times the 48 kHz audio rate.
    let mut input_rate = 192_000u32;
    let mut input_format = pcm::Format::S16;
    let mut pcm_order = pcm::ChannelOrder::Alsa;
    let mut print_sources = false;
    let mut upmix = false;
    let mut send = false;
    let mut send_config = send::Config {
        address: std::net::Ipv4Addr::new(239, 69, 67, 1),
        gmid: String::new(),
        domain: 0,
        buffer_ms: 100,
        volume_db: 0.0,
        control: None,
        streams: None,
        pcm_channel: false,
    };
    let mut dsp = None;
    let mut write_design = None;
    let mut dsp_only = false;
    let mut base = None;
    let mut manual = dsp::manual::Settings { order: 4, ..Default::default() };
    // `NAME=NUMBER`, as the --crossover, --trim and --delay flags take.
    let pair = |text: String| -> Result<(String, f64), Box<dyn Error>> {
        let (name, number) = text.split_once('=').ok_or(USAGE)?;
        Ok((name.to_string(), number.parse()?))
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(USAGE);
        match flag.as_str() {
            "--layout" => speakers = Some(SpeakerLayout::preset(&value()?)?),
            "--layout-file" => speakers = Some(SpeakerLayout::from_json_file(value()?)?),
            "--input-channels" => input_channels = value()?.parse()?,
            "--input-rate" => input_rate = value()?.parse()?,
            "--input-format" => input_format = pcm::Format::parse(&value()?).ok_or(USAGE)?,
            "--pcm-order" => pcm_order = pcm::ChannelOrder::parse(&value()?).ok_or(USAGE)?,
            "--aes67-sources" => print_sources = true,
            "--upmix" => upmix = true,
            "--aes67-send" => send = true,
            "--aes67-address" => send_config.address = value()?.parse()?,
            "--aes67-buffer-ms" => send_config.buffer_ms = value()?.parse()?,
            "--ptp-gmid" => send_config.gmid = value()?,
            "--ptp-domain" => send_config.domain = value()?.parse()?,
            "--dsp" => dsp = Some(std::path::PathBuf::from(value()?)),
            "--volume" => send_config.volume_db = value()?.parse()?,
            "--control" => send_config.control = Some(value()?.into()),
            "--streams" => send_config.streams = Some(value()?.into()),
            "--pcm-channel" => send_config.pcm_channel = true,
            "--dsp-only" => dsp_only = true,
            "--write-design" => write_design = Some(std::path::PathBuf::from(value()?)),
            "--base" => base = Some(std::path::PathBuf::from(value()?)),
            "--subs" => manual.subs = value()?.parse()?,
            "--slope" => {
                manual.order = match value()?.as_str() {
                    "12" => 2,
                    "24" => 4,
                    _ => return Err(USAGE.into()),
                }
            }
            "--crossover" => {
                let (group, hz) = pair(value()?)?;
                manual.crossover.insert(group, hz);
            }
            "--trim" => {
                let (role, db) = pair(value()?)?;
                manual.trims.insert(role, db);
            }
            "--delay" => {
                let (role, ms) = pair(value()?)?;
                manual.delays.insert(role, ms);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let speakers = speakers.ok_or(USAGE)?;
    // IEC 61937 bitstreams travel only in 16-bit 2- or 8-channel capture;
    // any other format or channel count carries plain PCM throughout.
    let can_carry_bitstream = input_format == pcm::Format::S16 && matches!(input_channels, 2 | 8);
    let modes = usize::from(print_sources) + usize::from(send) + usize::from(dsp_only) + usize::from(write_design.is_some());
    if modes > 1
        || (dsp.is_some() && !send && !dsp_only)
        || (base.is_some() && write_design.is_none())
        || !(2..=8).contains(&input_channels)
        || input_rate == 0
        || send && send_config.gmid.is_empty()
        || dsp_only && send_config.pcm_channel
        || !send::is_level(send_config.volume_db)
    {
        return Err(USAGE.into());
    }
    let labels = speakers.channel_labels().to_vec();
    if print_sources {
        print!("{}", aes67::status_json(labels.len()));
        return Ok(());
    }
    if let Some(folder) = write_design {
        dsp::manual::write(&folder, &labels, base.as_deref(), &manual)?;
        return Ok(());
    }
    if dsp_only {
        let folder = dsp.ok_or(USAGE)?;
        let mut design = dsp::design::Design::load(&folder, &labels)
            .map_err(|e| format!("{}: {e}", folder.display()))?;
        let (mut stdin, mut stdout) = (io::stdin().lock(), io::stdout().lock());
        let mut bytes = vec![0u8; 4 * labels.len() * dsp::design::BLOCK];
        let mut corrected = Vec::new();
        while stdin.read_exact(&mut bytes).is_ok() {
            let frames: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            corrected.clear();
            design.push(&frames, &mut corrected);
            let out: Vec<u8> = corrected.iter().flat_map(|s| s.to_le_bytes()).collect();
            stdout.write_all(&out)?;
        }
        return Ok(());
    }
    if send {
        let design = match dsp {
            Some(folder) => Some(
                dsp::design::Design::load(&folder, &labels)
                    .map_err(|e| format!("{}: {e}", folder.display()))?,
            ),
            None => None,
        };
        if let Some(design) = &design {
            eprintln!("atmos67: correcting with {} channels out [{}]", design.outputs.len(), design.outputs.join(" "));
        }
        let names = design.as_ref().map_or_else(|| labels.clone(), |d| d.outputs.clone());
        return send::run(labels.len(), &names, &send_config, design);
    }
    let layout = Layout::from_openjoc(&speakers)?;
    let panner = Panner::new(&layout);
    let config = OpenJocConfig::default().with_speaker_layout(speakers);
    // Output frames that `bytes` of capture last for.
    let frames_in = |bytes: u64| {
        bytes / (input_channels * input_format.bytes()) as u64 * OUTPUT_RATE / u64::from(input_rate)
    };
    let joc = Joc::new(config)?;
    let info = joc.output_info();
    let mut eac3 = Eac3::new(joc);
    let mut ac3 = None;
    let mut dts = Dts::default();
    let mut dts_x_reported = false;
    let mut truehd = TrueHd::default();
    eprintln!(
        "atmos67: output {} channels [{}{}], FLOAT32LE",
        info.channel_count + usize::from(send_config.pcm_channel),
        info.channel_labels.join(" "),
        if send_config.pcm_channel { " PCM" } else { "" }
    );

    let mut stdin = io::stdin().lock();
    let mut output = Output {
        out: io::stdout().lock(),
        channels: info.channel_count,
        pcm_channel: send_config.pcm_channel,
        frames: 0,
        buf: Vec::new(),
    };
    let mut capture = can_carry_bitstream.then(|| Capture::new(input_channels, input_rate));
    // Plain PCM: told from bitstream in 16-bit 2- or 8-channel capture, all
    // of it otherwise.
    let mut gate = can_carry_bitstream.then(|| pcm::Gate::new(input_channels, input_rate));
    let mut pcm = pcm::Pcm::new(input_channels, input_format, input_rate)?;
    let pcm_bed = BedMix::new(&layout, &panner, pcm_order.channels(input_channels));
    // Upmixing applies only to stereo PCM, and two full-range speakers would
    // only fold it back down.
    let full_range = layout.speakers.iter().filter(|s| !s.lfe).count();
    let mut upmix = if upmix && input_channels == 2 && full_range > 2 {
        Some(upmix::Upmix::new()?)
    } else {
        None
    };
    let upmix_bed = BedMix::new(&layout, &panner, &upmix::CHANNELS);
    let mut upmixed = Vec::new();
    let (mut pcm_bytes, mut pcm_frames) = (Vec::new(), Vec::new());
    let mut pcm_reported = false;
    let mut pcm_dropped_reported = false;
    let mut chunk = [0u8; 16384];
    let mut decoded = Vec::new();
    let mut input_bytes = 0u64;
    let mut last_skipped = None;
    let mut last_error = None;
    let mut last_burst_at = None;
    let mut last_decoder = None;
    loop {
        let n = stdin.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        input_bytes += n as u64;
        pcm_bytes.clear();
        match &mut gate {
            Some(gate) => gate.feed(&chunk[..n], &mut pcm_bytes),
            None => pcm_bytes.extend_from_slice(&chunk[..n]),
        }
        if !pcm_bytes.is_empty() {
            // The bitstream has ended: what its decoders hold plays first.
            if last_burst_at.take().is_some() {
                end_bitstream(&mut eac3, &mut ac3, &mut dts, &mut truehd, &mut decoded);
            }
            output.write(&decoded, false)?;
            decoded.clear();
            if !pcm_reported {
                // Fill the holdoff gap up to where this PCM begins, so the
                // resumed PCM stays on the capture clock without a silence
                // hole cut into it afterwards.
                let pending = gate.as_ref().map_or(0, pcm::Gate::pending_bytes) as u64;
                let due = frames_in(input_bytes.saturating_sub(pcm_bytes.len() as u64 + pending));
                output.write_silence(due.saturating_sub(output.frames))?;
                if !pcm_dropped_reported && !pcm_bed.dropped.is_empty() {
                    eprintln!("atmos67: no speaker for {}", pcm_bed.dropped.join(", "));
                    pcm_dropped_reported = true;
                }
                if input_channels == 2 {
                    eprintln!("atmos67: playing stereo PCM");
                } else {
                    eprintln!("atmos67: playing {input_channels}-channel PCM");
                }
                pcm_reported = true;
            }
            pcm_frames.clear();
            pcm.push(&pcm_bytes, &mut pcm_frames)?;
            match &mut upmix {
                Some(upmix) => {
                    upmixed.clear();
                    upmix.push(&pcm_frames, &mut upmixed)?;
                    upmix_bed.mix(&upmixed, upmix::CHANNELS.len(), &mut decoded);
                }
                None => pcm_bed.mix(&pcm_frames, input_channels, &mut decoded),
            }
            output.write(&decoded, true)?;
            decoded.clear();
        }
        if let Some(capture) = &mut capture {
            capture.feed(&chunk[..n]);
            while let Some((data_type, payload)) = capture.next_burst() {
                // Normalize the three DTS core burst lengths (types I/II/III)
                // together, but keep plain DTS core distinct from DTS-HD so
                // switching between them resets the DTS decoder cleanly.
                let dts_core = *DATA_TYPE_DTS.start();
                let decoder = if DATA_TYPE_DTS.contains(&data_type) { dts_core } else { data_type };
                let supported = matches!(
                    decoder,
                    DATA_TYPE_EAC3 | DATA_TYPE_AC3 | DATA_TYPE_MAT | DATA_TYPE_DTS_HD
                ) || decoder == dts_core;
                // Another format right after: what the last decoder holds plays first.
                if supported && last_decoder.replace(decoder).is_some_and(|last| last != decoder) {
                    end_bitstream(&mut eac3, &mut ac3, &mut dts, &mut truehd, &mut decoded);
                }
                let result = match data_type {
                    DATA_TYPE_EAC3 => eac3.decode(payload, &layout, &panner, &mut decoded),
                    DATA_TYPE_AC3 => {
                        Ffmpeg::get_or_open(&mut ac3, Id::AC3)?.decode(payload, &layout, &panner, &mut decoded)
                    }
                    DATA_TYPE_MAT => truehd.decode(payload, &layout, &panner, &mut decoded),
                    DATA_TYPE_DTS_HD => match dts_hd_frame(payload) {
                        Some(frame) => dts.decode_hd(frame, &layout, &panner, &mut decoded),
                        None => Err("malformed DTS-HD burst".to_owned()),
                    },
                    _ if DATA_TYPE_DTS.contains(&data_type) => {
                        dts.decode_core(payload, &layout, &panner, &mut decoded)
                    }
                    _ => {
                        // Null/pause bursts (0, 3) are normal filler; report anything else once.
                        if !matches!(data_type, 0 | 3) && last_skipped != Some(data_type) {
                            eprintln!(
                                "atmos67: skipping unsupported IEC 61937 data type {data_type:#04x}"
                            );
                            last_skipped = Some(data_type);
                        }
                        continue;
                    }
                };
                if !dts_x_reported && dts.is_dts_x_without_heights() {
                    eprintln!("atmos67: DTS:X objects are not rendered; playing the channel bed");
                    dts_x_reported = true;
                }
                match result {
                    Ok(()) => {
                        if pcm_reported {
                            pcm_reported = false;
                            let _ = pcm.reset();
                            // What the upmix holds of the PCM goes out before the
                            // bitstream, which `decoded` holds but has not written.
                            if let Some(upmix) = &mut upmix {
                                upmixed.clear();
                                upmix.finish(&mut upmixed)?;
                                let mut tail = Vec::new();
                                upmix_bed.mix(&upmixed, upmix::CHANNELS.len(), &mut tail);
                                output.write(&tail, true)?;
                            }
                        }
                        last_burst_at = Some(input_bytes);
                    }
                    // A damaged burst must not end a live stream: it is dropped.
                    Err(message) => {
                        if last_error.as_ref() != Some(&message) {
                            eprintln!("atmos67: dropping access units: {message}");
                            last_error = Some(message);
                        }
                    }
                }
            }
        }
        if last_burst_at.is_some_and(|at| frames_in(input_bytes - at) > GAP_FRAMES) {
            end_bitstream(&mut eac3, &mut ac3, &mut dts, &mut truehd, &mut decoded);
            last_burst_at = None;
        }
        output.write(&decoded, false)?;
        decoded.clear();
        // The sink downstream runs on the capture clock. Whenever no audio was
        // decoded (pause, dropped bursts, holdoff before PCM), fill the gap
        // with silence, without cutting silence into active PCM while the
        // gate, resampler or upmixer holds frames.
        if pcm_bytes.is_empty() {
            let held = upmix.as_ref().map_or(0, upmix::Upmix::held);
            let due = frames_in(input_bytes).saturating_sub(MAX_LAG_FRAMES);
            output.write_silence(due.saturating_sub(output.frames + held))?;
        }
    }
    if pcm_reported
        && let Some(upmix) = &mut upmix
    {
        upmixed.clear();
        upmix.finish(&mut upmixed)?;
        upmix_bed.mix(&upmixed, upmix::CHANNELS.len(), &mut decoded);
        output.write(&decoded, true)?;
        decoded.clear();
    }
    eac3.flush(&mut decoded);
    output.write(&decoded, false)?;
    Ok(())
}

/// Plays out what the decoders hold and forgets the stream, which has stopped.
fn end_bitstream(
    eac3: &mut Eac3,
    ac3: &mut Option<Ffmpeg>,
    dts: &mut Dts,
    truehd: &mut TrueHd,
    decoded: &mut Vec<f32>,
) {
    eac3.flush(decoded);
    if let Some(ac3) = ac3 {
        ac3.reset();
    }
    dts.reset();
    truehd.reset();
}

struct Output<W> {
    out: W,
    channels: usize,
    /// Each frame ends with one more channel: 1.0 when the frame is plain PCM
    /// from the capture, which Kodi has already set the volume of, else 0.0.
    pcm_channel: bool,
    frames: u64,
    buf: Vec<u8>,
}

impl<W: Write> Output<W> {
    fn write(&mut self, samples: &[f32], pcm: bool) -> io::Result<()> {
        if !samples.is_empty() {
            let mark = if pcm { 1.0f32 } else { 0.0 };
            self.buf.clear();
            if self.pcm_channel {
                for frame in samples.chunks_exact(self.channels) {
                    for s in frame {
                        self.buf.extend_from_slice(&s.to_le_bytes());
                    }
                    self.buf.extend_from_slice(&mark.to_le_bytes());
                }
            } else {
                for s in samples {
                    self.buf.extend_from_slice(&s.to_le_bytes());
                }
            }
            self.out.write_all(&self.buf)?;
            self.out.flush()?;
            self.frames += (samples.len() / self.channels) as u64;
        }
        Ok(())
    }

    fn write_silence(&mut self, frames: u64) -> io::Result<()> {
        if frames > 0 {
            let channels = self.channels + usize::from(self.pcm_channel);
            let len = frames as usize * channels * 4;
            self.buf.clear();
            self.buf.resize(len, 0);
            self.out.write_all(&self.buf)?;
            self.out.flush()?;
            self.frames += frames;
        }
        Ok(())
    }
}

/// `atmos67 calibrate STEP …`; see `calibrate`.
fn calibration(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let step = args.next().ok_or(USAGE)?;
    let mut options = calibrate::Options {
        project: Default::default(),
        control: Default::default(),
        microphone: String::new(),
        capture_command: None,
    };
    let (mut speakers, mut subs, mut position, mut out, mut mic_cal) = (None, 0usize, 1i64, None, None);
    let mut channel = 1usize;
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(USAGE);
        match flag.as_str() {
            "--layout" => speakers = Some(SpeakerLayout::preset(&value()?)?),
            "--layout-file" => speakers = Some(SpeakerLayout::from_json_file(value()?)?),
            "--subs" => subs = value()?.parse()?,
            "--project" => options.project = value()?.into(),
            "--control" => options.control = value()?.into(),
            "--mic" => options.microphone = value()?,
            "--mic-cal" => mic_cal = Some(std::path::PathBuf::from(value()?)),
            "--position" => position = value()?.parse()?,
            "--channel" => channel = value()?.parse()?,
            "--out" => out = Some(std::path::PathBuf::from(value()?)),
            // For tests: a command printing the microphone as FLOAT32LE.
            "--capture-command" => {
                options.capture_command = Some(value()?.split_whitespace().map(String::from).collect());
            }
            _ => return Err(USAGE.into()),
        }
    }
    if options.control.as_os_str().is_empty() || options.microphone.is_empty() {
        return Err(USAGE.into());
    }
    if step == "latency" {
        // Short periods, so the microphone's reads date its samples closely.
        let capture = options.capture_command.clone().unwrap_or_else(|| {
            ["arecord", "-q", "-D", &options.microphone, "-t", "raw", "-f", "FLOAT_LE", "-r", "48000", "-c", "1"]
                .iter()
                .chain(&["--period-time=5000", "--buffer-time=40000"])
                .map(|s| s.to_string())
                .collect()
        });
        let ms = latency::measure(&options.control, &capture, channel.checked_sub(1).ok_or(USAGE)?)?;
        println!("{}", serde_json::json!({ "step": "latency", "detail": format!("{ms:.1}") }));
        return Ok(());
    }
    if options.project.as_os_str().is_empty() {
        return Err(USAGE.into());
    }
    match step.as_str() {
        "start" => {
            let labels = speakers.ok_or(USAGE)?.channel_labels().to_vec();
            let (_, outputs) = dsp::manual::topology(&labels, subs)?;
            calibrate::start(&options, &outputs, mic_cal.as_deref())
        }
        "measure" => calibrate::measure(&options, position),
        "finish" => calibrate::finish(&options, &out.ok_or(USAGE)?),
        _ => Err(USAGE.into()),
    }
}

/// `atmos67 dante STEP …`: Dante receivers; see `dante`. Prints one JSON
/// object per line.
fn dante_command(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let step = args.next().ok_or(USAGE)?;
    let (mut device, mut stream, mut control, mut first, mut seconds, mut on) = (None, None, None, 1u16, 3u64, true);
    // Where `list` found the device, so it need not be looked for again.
    let (mut ipv4, mut port, mut protocol) = (None, None, None);
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(USAGE);
        match flag.as_str() {
            "--device" => device = Some(value()?),
            "--stream" => stream = Some(value()?),
            "--control" => control = Some(std::path::PathBuf::from(value()?)),
            "--first-channel" => first = value()?.parse()?,
            "--seconds" => seconds = value()?.parse()?,
            "--ipv4" => ipv4 = Some(value()?.parse()?),
            "--port" => port = Some(value()?.parse()?),
            "--protocol" => protocol = Some(value()?),
            "--off" => on = false,
            _ => return Err(USAGE.into()),
        }
    }
    let wait = std::time::Duration::from_secs(seconds);
    let find = |device: Option<String>| -> Result<dante::Device, Box<dyn Error>> {
        let device = device.ok_or(USAGE)?;
        Ok(match (ipv4, port, &protocol) {
            (Some(ipv4), Some(port), _) => dante::Device { name: device, ipv4, port, protocol_version: protocol.clone() },
            (None, None, None) => dante::find(&device, wait)?,
            // Where the device is takes both --ipv4 and --port.
            _ => return Err(USAGE.into()),
        })
    };
    match step.as_str() {
        "list" => {
            for found in dante::discover(wait)? {
                println!(
                    "{}",
                    serde_json::json!({ "name": found.name, "ipv4": found.ipv4.to_string(), "port": found.port,
                                        "protocol": found.protocol_version })
                );
            }
        }
        "aes67" => {
            let found = find(device)?;
            let confirmed = dante::set_aes67(&found, on)?;
            println!(
                "{}",
                serde_json::json!({ "device": found.name, "aes67": on, "confirmed": confirmed,
                                    "note": "takes effect after the device reboots" })
            );
        }
        "connect" => {
            let flow = dante::flow(&control.ok_or(USAGE)?, &stream.clone().ok_or(USAGE)?)?;
            let found = find(device)?;
            dante::subscribe(&found, &flow, first)?;
            println!(
                "{}",
                serde_json::json!({ "device": found.name, "stream": stream, "first_channel": first, "channels": flow.channels })
            );
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
