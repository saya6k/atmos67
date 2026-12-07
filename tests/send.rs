//! Runs the AES67 sender against sockets joined to its multicast groups.
//! Needs a network interface with a multicast route.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 7.1.4 as rendered: FL FR FC LFE Lb Rb Ls Rs TFL TFR TBL TBR.
const CHANNELS: usize = 12;
/// 192 packets of 48 frames are 9 blocks of the correction's 1024.
const PACKETS: usize = 192;
const GMID: &str = "00-11-22-FF-FE-33-44-55";

/// The tests share the RTP and SAP ports.
static PORTS: Mutex<()> = Mutex::new(());

/// Every sample is distinct and none is zero, unlike the idle silence.
fn input() -> Vec<f32> {
    (0..PACKETS * 48 * CHANNELS).map(|i| (i % 65_521 + 1) as f32 / 70_000.0).collect()
}

/// Kills a spawned sender if a test panics before waiting for it, so stray
/// RTP/SAP traffic cannot poison the tests that run after it.
struct Guard(Option<Child>);

impl Guard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn as_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child still running")
    }

    fn into_inner(mut self) -> Child {
        self.0.take().expect("child still running")
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn(first: Ipv4Addr, extra: &[&str]) -> Guard {
    Guard::new(
        Command::new(env!("CARGO_BIN_EXE_atmos67"))
            .args(["--layout", "7.1.4", "--aes67-send", "--aes67-address", &first.to_string()])
            .args(["--ptp-gmid", GMID, "--aes67-buffer-ms", "50"])
            .args(extra)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    )
}

struct Received {
    /// Per stream, (sequence, timestamp, samples) of the packets that carry audio.
    streams: Vec<Vec<(u16, u32, Vec<i32>)>>,
    /// Announced session descriptions.
    sdps: Vec<String>,
}

struct Ports {
    rtp: UdpSocket,
    sap: UdpSocket,
}

/// Joins the groups of `streams` streams from `first`, and SAP, before the
/// sender starts, so its first announcement is not missed.
fn listen(first: Ipv4Addr, streams: usize) -> Ports {
    let rtp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 5004)).unwrap();
    for index in 0..streams {
        let group = Ipv4Addr::from(u32::from(first) + index as u32);
        rtp.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED).unwrap();
    }
    rtp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let sap = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 9875)).unwrap();
    sap.join_multicast_v4(&Ipv4Addr::new(239, 255, 255, 255), &Ipv4Addr::UNSPECIFIED).unwrap();
    sap.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    Ports { rtp, sap }
}

/// Empties `rtp` of the idle silence received so far. It fills the receive
/// buffer in about 50 ms, after which the packets a test waits for would be
/// dropped.
fn drain(rtp: &UdpSocket) {
    let mut packet = [0u8; 2048];
    rtp.set_nonblocking(true).unwrap();
    while rtp.recv_from(&mut packet).is_ok() {}
    rtp.set_nonblocking(false).unwrap();
}

/// Feeds `input` to `child` and collects its streams, told apart by payload
/// size: `sizes[i]` is the channel count of stream `i`.
fn receive(ports: Ports, child: Guard, sizes: &[usize], input: &[f32]) -> Received {
    receive_packets(ports, child, sizes, input, PACKETS)
}

/// As `receive`, waiting for `packets` packets with audio in each stream.
fn receive_packets(ports: Ports, mut child: Guard, sizes: &[usize], input: &[f32], packets: usize) -> Received {
    let Ports { rtp, sap } = ports;

    drain(&rtp);
    let mut stdin = child.as_mut().stdin.take().unwrap();
    let bytes: Vec<u8> = input.iter().flat_map(|s| s.to_le_bytes()).collect();
    let writer = std::thread::spawn(move || stdin.write_all(&bytes).unwrap());

    let mut streams = vec![Vec::new(); sizes.len()];
    let mut packet = [0u8; 2048];
    while streams.iter().any(|stream| stream.len() < packets) {
        let (n, _) = rtp.recv_from(&mut packet).expect("sender stopped early");
        let Some(payload_len) = n.checked_sub(12) else {
            continue;
        };
        let packet = &packet[..n];
        assert_eq!(packet[..2], [0x80, 98]);
        let stream = sizes
            .iter()
            .position(|channels| channels * 48 * 3 == payload_len)
            .unwrap_or_else(|| panic!("{payload_len}-byte payload"));
        if packet[12..].iter().any(|b| *b != 0) {
            let samples = packet[12..]
                .as_chunks::<3>()
                .0
                .iter()
                .map(|b| i32::from_be_bytes([b[0], b[1], b[2], 0]) >> 8)
                .collect();
            streams[stream].push((
                u16::from_be_bytes(packet[2..4].try_into().unwrap()),
                u32::from_be_bytes(packet[4..8].try_into().unwrap()),
                samples,
            ));
        }
    }
    writer.join().unwrap();
    assert!(child.into_inner().wait().unwrap().success());

    let mut sdps = Vec::new();
    while sdps.len() < sizes.len() {
        let (n, _) = sap.recv_from(&mut packet).expect("no SAP announcement");
        if n < 8 {
            continue;
        }
        let text = String::from_utf8_lossy(&packet[8..n]).into_owned();
        if packet[0] == 0x20 && !sdps.contains(&text) {
            sdps.push(text);
        }
    }
    Received { streams, sdps }
}

/// Checks that the streams carry `expected` (interleaved frames of all the
/// output channels) within `tolerance` L24 steps.
fn check(received: &Received, sizes: &[usize], expected: &[f32], tolerance: i32) {
    let outputs: usize = sizes.iter().sum();
    let mut start = 0;
    for (stream, &width) in sizes.iter().enumerate() {
        let samples: Vec<i32> = received.streams[stream].iter().flat_map(|p| p.2.clone()).collect();
        let want: Vec<i32> = expected
            .chunks_exact(outputs)
            .flat_map(|frame| frame[start..start + width].to_vec())
            .map(|s| (s * 8_388_607.0).round() as i32)
            .collect();
        assert_eq!(samples.len(), want.len(), "stream {stream} length");
        let worst = samples.iter().zip(&want).map(|(a, b)| (a - b).abs()).max().unwrap();
        assert!(worst <= tolerance, "stream {stream} is off by {worst} steps");
        start += width;
    }
}

#[test]
fn sends_stdin_as_announced_l24_streams_on_ptp_time() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let first = Ipv4Addr::new(239, 69, 67, 201);
    let input = input();
    let ports = listen(first, 2);
    let received = receive(ports, spawn(first, &[]), &[8, 4], &input);
    check(&received, &[8, 4], &input, 0);

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + Duration::from_secs(37);
    let now = (now.as_nanos() * 48_000 / 1_000_000_000) as u32;
    for packets in &received.streams {
        for pair in packets.windows(2) {
            assert_eq!(pair[1].0, pair[0].0.wrapping_add(1));
            assert_eq!(pair[1].1, pair[0].1.wrapping_add(48));
        }
        // The audio was sent within the last few seconds of PTP time.
        assert!(now.wrapping_sub(packets[0].1) < 5 * 48_000);
    }
    // Both streams leave with the same timestamps, so receivers stay aligned.
    assert_eq!(received.streams[0][0].1, received.streams[1][0].1);
    assert!(received.sdps.iter().any(|sdp| sdp.contains("c=IN IP4 239.69.67.201/15")
        && sdp.contains("a=rtpmap:98 L24/48000/8")));
    assert!(received.sdps.iter().any(|sdp| sdp.contains("c=IN IP4 239.69.67.202/15")
        && sdp.contains("a=rtpmap:98 L24/48000/4")));
}

/// A SECS 2R export in miniature: its inputs in SECS order, the eleven
/// mains passed through and the LFE sent 6 dB down to a subwoofer.
fn write_design(folder: &Path) {
    let inputs = ["L", "R", "C", "Ls", "Rs", "Lb", "Rb", "Tfl", "Tfr", "Tbl", "Tbr", "LFE"];
    let outputs = ["L", "R", "C", "Ls", "Rs", "Lb", "Rb", "Tfl", "Tfr", "Tbl", "Tbr", "SW1"];
    let quote = |names: &[&str]| names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ");
    std::fs::create_dir_all(folder.join("configs")).unwrap();
    std::fs::write(
        folder.join("secs-design.json"),
        format!("{{\"inputs\": [{}], \"outputs\": [{}]}}", quote(&inputs), quote(&outputs)),
    )
    .unwrap();
    let mapping: Vec<String> = (0..12)
        .map(|n| {
            let gain = if n == 11 { -6.0206 } else { 0.0 };
            format!("{{\"dest\": {n}, \"sources\": [{{\"channel\": {n}, \"gain\": {gain}, \"inverted\": false}}]}}")
        })
        .collect();
    std::fs::write(
        folder.join("configs/design.yml"),
        format!(
            "devices:\n  samplerate: 48000\n  capture: {{\"channels\": 12}}\nfilters:\nmixers:\n  route: {{\"channels\": {{\"in\": 12, \"out\": 12}}, \"mapping\": [{}]}}\npipeline:\n  - {{\"type\": \"Mixer\", \"name\": \"route\"}}\n",
            mapping.join(", ")
        ),
    )
    .unwrap();
}

#[test]
fn corrects_with_a_secs_design() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let folder = std::env::temp_dir().join(format!("atmos67-design-{}", std::process::id()));
    write_design(&folder);
    let first = Ipv4Addr::new(239, 69, 67, 211);
    let input = input();
    let ports = listen(first, 2);
    let socket = folder.with_extension("control");
    let child = spawn(first, &["--dsp", folder.to_str().unwrap(), "--control", socket.to_str().unwrap()]);
    let connection = (0..50)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            UnixStream::connect(&socket).ok()
        })
        .expect("control socket");
    (&connection).write_all(b"latency\n").unwrap();
    let mut reply = String::new();
    BufReader::new(&connection).read_line(&mut reply).unwrap();
    // The 50 ms buffer and the correction's 1024-frame block.
    assert_eq!(reply, "ok 71.3\n");
    let received = receive(ports, child, &[8, 4], &input);
    // Rendered FL FR FC LFE Lb Rb Ls Rs TFL … TBR leave in the design's order,
    // L R C Ls Rs Lb Rb Tfl … Tbr, then SW1.
    let expected: Vec<f32> = input
        .as_chunks::<CHANNELS>()
        .0
        .iter()
        .flat_map(|f| [f[0], f[1], f[2], f[6], f[7], f[4], f[5], f[8], f[9], f[10], f[11], f[3] * 0.5])
        .collect();
    check(&received, &[8, 4], &expected, 1);
    std::fs::remove_dir_all(folder).unwrap();
    let _ = std::fs::remove_file(socket);
}

#[test]
fn takes_volume_commands_on_its_socket() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let socket = std::env::temp_dir().join(format!("atmos67-control-{}", std::process::id()));
    let first = Ipv4Addr::new(239, 69, 67, 221);
    let ports = listen(first, 2);
    let child = spawn(first, &["--volume", "-6.0206", "--control", socket.to_str().unwrap()]);
    let mut connection = (0..50)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            UnixStream::connect(&socket).ok()
        })
        .expect("control socket");
    connection.write_all(b"volume -12.0412\nvolume loud\nlatency\n").unwrap();
    let mut replies = BufReader::new(connection).lines();
    assert_eq!(replies.next().unwrap().unwrap(), "ok");
    assert!(replies.next().unwrap().unwrap().starts_with("error: "));
    // Without a correction, only the 50 ms playout buffer.
    assert_eq!(replies.next().unwrap().unwrap(), "ok 50.0");
    // A second connection is served while the first stays open.
    let second = UnixStream::connect(&socket).unwrap();
    (&second).write_all(b"status\n").unwrap();
    let mut answer = String::new();
    BufReader::new(&second).read_line(&mut answer).unwrap();
    drop(replies);
    let status: serde_json::Value = serde_json::from_str(answer.strip_prefix("ok ").expect(&answer)).unwrap();
    assert_eq!(status["grandmaster"], GMID);
    assert_eq!(status["streams"][1]["channels"].as_array().unwrap().len(), 4);
    assert_eq!(status["streams"][0]["address"], "239.69.67.221");
    assert_eq!(status["volume_db"], -12.0412);
    assert_eq!(status["playing"], false);

    let input = input();
    let received = receive(ports, child, &[8, 4], &input);
    let expected: Vec<f32> = input.iter().map(|s| s * 0.25).collect();
    check(&received, &[8, 4], &expected, 1);
    let _ = std::fs::remove_file(socket);
}

#[test]
fn sends_the_frames_marked_pcm_without_its_volume() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let first = Ipv4Addr::new(239, 69, 67, 241);
    let ports = listen(first, 2);
    let child = spawn(first, &["--volume", "-20", "--pcm-channel"]);
    // The first half of the frames is a bitstream's, the second plain PCM;
    // the switch falls inside a packet.
    let input = input();
    let switch = PACKETS * 48 / 2 + 7;
    let marked: Vec<f32> = input
        .as_chunks::<CHANNELS>().0.iter()
        .enumerate()
        .flat_map(|(n, frame)| frame.iter().copied().chain([if n < switch { 0.0 } else { 1.0 }]))
        .collect();
    let received = receive(ports, child, &[8, 4], &marked);
    let expected: Vec<f32> = input
        .as_chunks::<CHANNELS>().0.iter()
        .enumerate()
        .flat_map(|(n, frame)| frame.iter().map(move |s| if n < switch { s * 0.1 } else { *s }))
        .collect();
    check(&received, &[8, 4], &expected, 1);
}

#[test]
fn marks_pcm_frames_where_the_corrections_latency_puts_them() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let folder = std::env::temp_dir().join(format!("atmos67-latency-{}", std::process::id()));
    write_design(&folder);
    // A correction whose filters delay the sound by 96 frames, and say so.
    let manifest = folder.join("secs-design.json");
    let mut design: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    design["latency_ms"] = 2.0.into();
    std::fs::write(&manifest, design.to_string()).unwrap();
    let config = folder.join("configs/design.yml");
    let text = std::fs::read_to_string(&config).unwrap()
        .replace("filters:\n", "filters:\n  late: {\"type\": \"Delay\", \"parameters\": {\"delay\": 96, \"unit\": \"samples\"}}\n")
        + "  - {\"type\": \"Filter\", \"channels\": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11], \"names\": [\"late\"]}\n";
    std::fs::write(&config, text).unwrap();
    let first = Ipv4Addr::new(239, 69, 67, 216);
    let ports = listen(first, 2);
    let child = spawn(first, &["--dsp", folder.to_str().unwrap(), "--volume", "-20", "--pcm-channel"]);
    let input = input();
    let switch = PACKETS * 48 / 2 + 7;
    let marked: Vec<f32> = input
        .as_chunks::<CHANNELS>().0.iter()
        .enumerate()
        .flat_map(|(n, frame)| frame.iter().copied().chain([if n < switch { 0.0 } else { 1.0 }]))
        .collect();
    // The first two packets are the delay's silence.
    let received = receive_packets(ports, child, &[8, 4], &marked, PACKETS - 2);
    // Each frame keeps the volume its own mark gives, 96 frames later.
    let expected: Vec<f32> = input
        .as_chunks::<CHANNELS>().0.iter()
        .take(PACKETS * 48 - 96)
        .enumerate()
        .flat_map(|(n, f)| {
            let gain = if n < switch { 0.1 } else { 1.0 };
            [f[0], f[1], f[2], f[6], f[7], f[4], f[5], f[8], f[9], f[10], f[11], f[3] * 0.5].map(|s| s * gain)
        })
        .collect();
    check(&received, &[8, 4], &expected, 1);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn plays_measurement_frames_from_its_socket_in_place_of_the_program() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let socket = std::env::temp_dir().join(format!("atmos67-play-{}", std::process::id()));
    let first = Ipv4Addr::new(239, 69, 67, 231);
    let Ports { rtp, .. } = listen(first, 2);
    // A low volume, which measurement signals do not take.
    let mut child = spawn(first, &["--volume", "-40", "--control", socket.to_str().unwrap()]);
    let connection = (0..50)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            UnixStream::connect(&socket).ok()
        })
        .expect("control socket");

    // 100 frames: two whole packets and a part one, padded with silence.
    let frames: Vec<f32> = (0..100 * CHANNELS).map(|i| (i + 1) as f32 / 10_000.0).collect();
    let mut message = format!("play {CHANNELS} 100\n").into_bytes();
    message.extend(frames.iter().flat_map(|s| s.to_le_bytes()));
    drain(&rtp);
    (&connection).write_all(&message).unwrap();
    let mut reply = String::new();
    BufReader::new(&connection).read_line(&mut reply).unwrap();
    // The answer carries the PTP time the first frame was sent at.
    let started: u64 = reply.strip_prefix("ok ").expect(&reply).trim().parse().unwrap();

    let mut first_stream = Vec::new();
    let mut first_timestamp = None;
    let mut packet = [0u8; 2048];
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while first_stream.len() < 3 * 48 * 8 {
        assert!(std::time::Instant::now() < deadline, "no measurement packets");
        let (n, _) = rtp.recv_from(&mut packet).expect("sender stopped early");
        if n.checked_sub(12) == Some(8 * 48 * 3) && (!first_stream.is_empty() || packet[12..n].iter().any(|b| *b != 0)) {
            first_timestamp.get_or_insert(u32::from_be_bytes(packet[4..8].try_into().unwrap()));
            first_stream.extend(packet[12..n].as_chunks::<3>().0.iter().map(|b| i32::from_be_bytes([b[0], b[1], b[2], 0]) >> 8));
        }
    }
    drop(child.as_mut().stdin.take());
    assert!(child.into_inner().wait().unwrap().success());
    let want: Vec<i32> = frames
        .as_chunks::<CHANNELS>()
        .0
        .iter()
        .flat_map(|f| f[..8].to_vec())
        .map(|s| (s * 8_388_607.0).round() as i32)
        .chain(std::iter::repeat_n(0, 44 * 8))
        .collect();
    assert_eq!(first_stream, want);
    assert_eq!(first_timestamp, Some(started as u32));
    let _ = std::fs::remove_file(socket);
}

#[test]
fn reports_how_late_a_measurement_went_out() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let socket = std::env::temp_dir().join(format!("atmos67-late-{}", std::process::id()));
    let mut child = Guard::new(
        Command::new(env!("CARGO_BIN_EXE_atmos67"))
            .args(["--layout", "7.1.4", "--aes67-send", "--aes67-address", "239.69.67.235", "--ptp-gmid", GMID])
            .args(["--control", socket.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let connection = (0..50)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            UnixStream::connect(&socket).ok()
        })
        .expect("control socket");

    // Half a second of measurement, stalled for 30 ms in the middle: too
    // little to restart the timeline, enough for receivers to drop packets.
    let frames = 24_000;
    let mut message = format!("play {CHANNELS} {frames}\n").into_bytes();
    message.extend(std::iter::repeat_n(0.1f32.to_le_bytes(), frames * CHANNELS).flatten());
    (&connection).write_all(&message).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let pid = child.as_mut().id().to_string();
    assert!(Command::new("kill").args(["-STOP", &pid]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(30));
    assert!(Command::new("kill").args(["-CONT", &pid]).status().unwrap().success());
    let mut reply = String::new();
    BufReader::new(&connection).read_line(&mut reply).unwrap();
    assert!(reply.starts_with("ok "), "{reply}");

    drop(child.as_mut().stdin.take());
    let output = child.into_inner().wait_with_output().unwrap();
    assert!(output.status.success());
    let log = String::from_utf8_lossy(&output.stderr);
    let late: f64 = log
        .lines()
        .find_map(|line| line.strip_prefix("atmos67: measurement sent, at most "))
        .and_then(|rest| rest.strip_suffix(" ms late"))
        .unwrap_or_else(|| panic!("{log}"))
        .parse()
        .unwrap();
    assert!(late >= 25.0, "{late} ms");
    let _ = std::fs::remove_file(socket);
}

#[test]
fn aborts_a_measurement_at_once_when_the_timeline_restarts() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let socket = std::env::temp_dir().join(format!("atmos67-abort-{}", std::process::id()));
    let mut child = spawn(
        Ipv4Addr::new(239, 69, 67, 236),
        &["--control", socket.to_str().unwrap()],
    );
    let connection = (0..50)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            UnixStream::connect(&socket).ok()
        })
        .expect("control socket");

    // A 10-second sweep stalled past MAX_CLOCK_ERROR (100 ms) must fail
    // immediately instead of playing out the remaining seconds.
    let frames = 10 * 48_000;
    let mut message = format!("play {CHANNELS} {frames}\n").into_bytes();
    message.extend(std::iter::repeat_n(0.1f32.to_le_bytes(), frames * CHANNELS).flatten());
    let began = std::time::Instant::now();
    (&connection).write_all(&message).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let pid = child.as_mut().id().to_string();
    assert!(Command::new("kill").args(["-STOP", &pid]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(160));
    assert!(Command::new("kill").args(["-CONT", &pid]).status().unwrap().success());
    let mut reply = String::new();
    BufReader::new(&connection).read_line(&mut reply).unwrap();
    assert!(reply.starts_with("error:"), "{reply}");
    assert!(began.elapsed() < Duration::from_secs(3), "took {:?}", began.elapsed());

    drop(child.as_mut().stdin.take());
    assert!(child.into_inner().wait().unwrap().success());
    let _ = std::fs::remove_file(socket);
}

#[test]
fn a_play_that_stops_sending_frames_frees_the_sender() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let socket = std::env::temp_dir().join(format!("atmos67-stalled-{}", std::process::id()));
    let mut child = spawn(Ipv4Addr::new(239, 69, 67, 237), &["--control", socket.to_str().unwrap()]);
    let connect = || {
        (0..50)
            .find_map(|_| {
                std::thread::sleep(Duration::from_millis(100));
                UnixStream::connect(&socket).ok()
            })
            .expect("control socket")
    };
    // A client that announces 100 frames, sends 1 and stays connected.
    let stalled = connect();
    let mut message = format!("play {CHANNELS} 100\n").into_bytes();
    message.extend(std::iter::repeat_n(0u8, CHANNELS * 4));
    (&stalled).write_all(&message).unwrap();
    let mut reply = String::new();
    BufReader::new(&stalled).read_line(&mut reply).unwrap();
    assert!(reply.starts_with("error:"), "{reply}");

    // Another client can measure again.
    let next = connect();
    let mut message = format!("play {CHANNELS} 48\n").into_bytes();
    message.extend(std::iter::repeat_n(0u8, 48 * CHANNELS * 4));
    (&next).write_all(&message).unwrap();
    let mut reply = String::new();
    BufReader::new(&next).read_line(&mut reply).unwrap();
    assert!(reply.starts_with("ok "), "{reply}");

    drop(child.as_mut().stdin.take());
    assert!(child.into_inner().wait().unwrap().success());
    let _ = std::fs::remove_file(socket);
}

#[test]
fn sends_the_streams_a_plan_names() {
    let _ports = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let plan = std::env::temp_dir().join(format!("atmos67-streams-{}.json", std::process::id()));
    // SW1 is not an output without a correction: reported and left out.
    std::fs::write(
        &plan,
        r#"[{"name": "front", "address": "239.69.67.251", "channels": ["L", "FR", "C", "LFE", "SW1"]},
            {"name": "tops", "address": "239.69.67.252", "channels": ["TFL", "TFR", "TBL", "TBR", "Rs"]}]"#,
    )
    .unwrap();
    let first = Ipv4Addr::new(239, 69, 67, 251);
    let input = input();
    let ports = listen(first, 2);
    let child = spawn(first, &["--streams", plan.to_str().unwrap()]);
    let received = receive(ports, child, &[4, 5], &input);
    // Rendered FL FR FC LFE Lb Rb Ls Rs TFL TFR TBL TBR.
    let expected: Vec<f32> = input
        .as_chunks::<CHANNELS>()
        .0
        .iter()
        .flat_map(|f| [f[0], f[1], f[2], f[3], f[8], f[9], f[10], f[11], f[7]])
        .collect();
    check(&received, &[4, 5], &expected, 0);
    assert!(received.sdps.iter().any(|sdp| sdp.contains("\r\ns=front\r\n") && sdp.contains("L24/48000/4")));
    assert!(received.sdps.iter().any(|sdp| sdp.contains("\r\ns=tops\r\n") && sdp.contains("c=IN IP4 239.69.67.252/15")));
    std::fs::remove_file(plan).unwrap();
}

#[test]
fn refuses_an_empty_stream_plan() {
    let plan = std::env::temp_dir().join(format!("atmos67-empty-streams-{}.json", std::process::id()));
    std::fs::write(&plan, r#"[{"name": "missing", "address": "239.69.67.251", "channels": ["SW1"]}]"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_atmos67"))
        .args(["--layout", "5.1", "--aes67-send", "--ptp-gmid", GMID, "--streams", plan.to_str().unwrap()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    std::fs::remove_file(plan).unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no streams to send"));
}
