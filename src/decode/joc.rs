//! E-AC-3 JOC (Dolby Digital Plus Atmos) through OpenJOC, which decodes and
//! renders to the speaker layout in one step.

use openjoc_api::{
    OpenJocConfig, OpenJocError, OpenJocOutputInfo, OpenJocPacket, OpenJocSession, OpenJocStatus,
};

pub struct Joc {
    session: OpenJocSession,
    /// Whether the session has taken audio since it was last flushed.
    active: bool,
}

impl Joc {
    pub fn new(config: OpenJocConfig) -> Result<Self, OpenJocError> {
        Ok(Self {
            session: OpenJocSession::new(config)?,
            active: false,
        })
    }

    pub fn output_info(&self) -> OpenJocOutputInfo {
        self.session.output_info()
    }

    /// Decodes one IEC 61937 burst payload, which holds exactly one access
    /// unit. A damaged or unsupported unit is dropped and reported as `Err`;
    /// the decoder is ready for the next one either way.
    pub fn decode(&mut self, access_unit: &[u8], out: &mut Vec<f32>) -> Result<(), String> {
        let packet = OpenJocPacket {
            data: access_unit,
            pts_samples: None,
            discontinuity: false,
            preroll: false,
        };
        for _ in 0..64 {
            self.receive(out);
            match self.session.push_packet(packet) {
                Ok(OpenJocStatus::OutputPending) => {
                    if self.receive(out) == 0 {
                        self.flush(out);
                        return Err("OpenJOC stalled on OutputPending".to_owned());
                    }
                }
                Ok(_) => {
                    self.active = true;
                    self.receive(out);
                    return Ok(());
                }
                Err(error) => {
                    // What the session holds back from the units before plays.
                    self.flush(out);
                    return Err(error.to_string());
                }
            }
        }
        self.flush(out);
        Err("OpenJOC exceeded OutputPending retries".to_owned())
    }

    /// Plays out the access unit the decoder holds back. Called when bursts
    /// stop, so that audio is not heard late when the stream resumes.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if self.active && self.session.drain().is_ok() {
            self.receive(out);
        }
        self.session.reset();
        self.active = false;
    }

    fn receive(&mut self, out: &mut Vec<f32>) -> usize {
        let before = out.len();
        while let Some(frame) = self.session.receive_frame() {
            out.extend_from_slice(&frame.interleaved_f32);
        }
        out.len() - before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iec61937::Capture;
    use openjoc_scene::SpeakerLayout;

    fn units() -> Vec<Vec<u8>> {
        let mut capture = Capture::new(2, 192_000);
        capture.feed(include_bytes!("../../tests/fixtures/joc.spdif"));
        let mut units = Vec::new();
        while let Some((_, payload)) = capture.next_burst() {
            units.push(payload.to_vec());
        }
        units
    }

    #[test]
    fn a_rejected_unit_plays_out_the_units_before_it() {
        let config = OpenJocConfig::default().with_speaker_layout(SpeakerLayout::preset("5.1").unwrap());
        let units = units();
        let mut flushed = Vec::new();
        let mut joc = Joc::new(config.clone()).unwrap();
        for unit in &units[..3] {
            joc.decode(unit, &mut flushed).unwrap();
        }
        joc.flush(&mut flushed);

        let mut out = Vec::new();
        let mut joc = Joc::new(config).unwrap();
        for unit in &units[..3] {
            joc.decode(unit, &mut out).unwrap();
        }
        // OpenJOC holds back a unit; a rejected one must not lose it.
        assert!(joc.decode(&[0x0B, 0x77, 0xA5, 0xA5, 0xA5, 0xA5, 0xA5, 0xA5], &mut out).is_err());
        assert_eq!(out.len(), flushed.len());
        // And the session starts over for the next unit.
        joc.decode(&units[3], &mut out).unwrap();
    }
}
