//! A SECS 2R CamillaDSP export folder as the sender's correction.
//!
//! The folder holds `secs-design.json`, whose `inputs` and `outputs` name
//! the pipeline's channels by SECS speaker role, and under `configs/` the
//! correcting configuration, beside a bypass one the manifest names. Inputs are matched to the rendered speakers by name;
//! a speaker the design does not cover, or a design input with no speaker,
//! is refused rather than played silently. Outputs follow the design: its
//! main speakers, then its subwoofers.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use super::camilla::{Config, Pipeline};
use crate::layout::canonical;

/// Frames processed at a time, which is also the latency the correction adds.
pub const BLOCK: usize = 1024;

pub struct Design {
    pipeline: Pipeline,
    /// The rendered channel feeding each pipeline input.
    routing: Vec<usize>,
    channels_in: usize,
    pub outputs: Vec<String>,
    /// How much the correction delays the sound: its block, and the filter
    /// latency SECS 2R reports for its designs.
    pub latency_ms: f64,
    /// Frames waiting for a whole block, one buffer per pipeline input.
    pending: Vec<Vec<f64>>,
    /// Reusable block buffers handed to the pipeline, avoiding per-block allocation.
    work: Vec<Vec<f64>>,
}

/// The correcting configuration of the export in `folder`, described by
/// `manifest`: the one `.yml` under `configs/` that is not the bypass.
pub fn config_path(folder: &Path, manifest: &serde_json::Value) -> Result<PathBuf, Box<dyn Error>> {
    let bypass = manifest["bypass_config"].as_str().map(|p| folder.join(p));
    let configs: Vec<PathBuf> = fs::read_dir(folder.join("configs"))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "yml") && Some(p) != bypass.as_ref())
        .collect();
    match configs.as_slice() {
        [config] => Ok(config.clone()),
        _ => Err(format!("{} must hold exactly one correcting .yml", folder.join("configs").display()).into()),
    }
}

impl Design {
    /// Loads the design in `folder` for rendered channels named `labels`.
    pub fn load(folder: &Path, labels: &[String]) -> Result<Design, Box<dyn Error>> {
        let manifest: serde_json::Value = serde_json::from_slice(&fs::read(folder.join("secs-design.json"))?)?;
        let names = |key: &str| -> Result<Vec<String>, Box<dyn Error>> {
            serde_json::from_value(manifest[key].clone())
                .map_err(|_| format!("secs-design.json has no list of roles `{key}`").into())
        };
        let (inputs, outputs) = (names("inputs")?, names("outputs")?);
        if outputs.is_empty() {
            return Err("design has no outputs".into());
        }
        // The sender delays its PCM marks by this much, so a damaged value
        // could make it allocate without bound.
        let filter_latency_ms = match &manifest["latency_ms"] {
            serde_json::Value::Null => 0.0,
            value => value
                .as_f64()
                .filter(|ms| (0.0..=10_000.0).contains(ms))
                .ok_or_else(|| format!("secs-design.json latency_ms {value}; it must be between 0 and 10000 ms"))?,
        };

        let config = Config::load(&config_path(folder, &manifest)?)?;
        let pipeline = Pipeline::new(&config, BLOCK)?;
        if pipeline.inputs() != inputs.len() || pipeline.outputs() != outputs.len() {
            return Err("the configuration and secs-design.json disagree on the channel count".into());
        }

        // Each input takes a speaker of its own, as the two of LFE1 and LFE2.
        let mut routing = Vec::new();
        for role in &inputs {
            let speaker = (0..labels.len())
                .find(|i| !routing.contains(i) && canonical(&labels[*i]) == canonical(role))
                .ok_or_else(|| format!("design input {role} has no speaker in the layout"))?;
            routing.push(speaker);
        }
        if let Some((_, label)) = labels.iter().enumerate().find(|(index, _)| !routing.contains(index)) {
            return Err(format!("speaker {label} is not in the design").into());
        }
        let latency_ms = filter_latency_ms + BLOCK as f64 * 1000.0 / 48_000.0;
        Ok(Design {
            pipeline,
            channels_in: labels.len(),
            outputs,
            latency_ms,
            pending: vec![Vec::with_capacity(BLOCK); inputs.len()],
            work: vec![Vec::with_capacity(BLOCK); inputs.len()],
            routing,
        })
    }

    /// Takes interleaved rendered frames and appends the corrected frames of
    /// every block they complete to `out`, interleaved in output order.
    pub fn push(&mut self, frames: &[f32], out: &mut Vec<f32>) {
        for frame in frames.chunks_exact(self.channels_in) {
            for (buffer, &channel) in self.pending.iter_mut().zip(&self.routing) {
                buffer.push(f64::from(frame[channel]));
            }
            if self.pending[0].len() == BLOCK {
                self.work.resize_with(self.pending.len(), || Vec::with_capacity(BLOCK));
                self.work.truncate(self.pending.len());
                for (dst, src) in self.work.iter_mut().zip(&mut self.pending) {
                    dst.clear();
                    dst.extend_from_slice(src);
                    src.clear();
                }
                self.pipeline.process(&mut self.work);
                for n in 0..BLOCK {
                    out.extend(self.work.iter().map(|channel| channel[n] as f32));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_correcting_configuration_over_the_bypass() {
        let folder = std::env::temp_dir().join(format!("atmos67-configs-{}", std::process::id()));
        fs::create_dir_all(folder.join("configs")).unwrap();
        for name in ["room.yml", "room_bypass.yml"] {
            fs::write(folder.join("configs").join(name), "").unwrap();
        }
        let manifest = serde_json::json!({ "bypass_config": "configs/room_bypass.yml" });
        assert_eq!(config_path(&folder, &manifest).unwrap(), folder.join("configs/room.yml"));
        assert!(config_path(&folder, &serde_json::json!({})).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn refuses_a_latency_that_is_not_one() {
        let folder = std::env::temp_dir().join(format!("atmos67-latency-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        for latency in ["1e12", "-5", "\"soon\""] {
            fs::write(folder.join("secs-design.json"), format!(r#"{{"inputs": ["FL"], "outputs": ["FL"], "latency_ms": {latency}}}"#)).unwrap();
            let error = Design::load(&folder, &["FL".to_string()]).err().unwrap().to_string();
            assert!(error.contains("latency"), "{latency}: {error}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn refuses_a_design_with_no_outputs() {
        let folder = std::env::temp_dir().join(format!("atmos67-empty-out-{}", std::process::id()));
        fs::create_dir_all(folder.join("configs")).unwrap();
        fs::write(
            folder.join("secs-design.json"),
            r#"{"inputs": ["LFE"], "outputs": []}"#,
        )
        .unwrap();
        fs::write(
            folder.join("configs/design.yml"),
            "devices:\n  samplerate: 48000\n  capture: {\"channels\": 1}\nfilters:\nmixers:\n  drop: {\"channels\": {\"in\": 1, \"out\": 0}, \"mapping\": []}\npipeline:\n  - {\"type\": \"Mixer\", \"name\": \"drop\"}\n",
        )
        .unwrap();
        assert!(Design::load(&folder, &["LFE".to_string()]).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
