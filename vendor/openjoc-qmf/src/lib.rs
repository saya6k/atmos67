// pattern: Functional Core

//! f64 complex QMF transform from ETSI TS 103 420 clause 7.
//!
//! atmos67 patch: the clause 7 sums are evaluated with a 128-point FFT
//! instead of directly (O(N log N) instead of O(N^2)). The results match the
//! direct sums to rounding, not bit for bit.

use num_complex::Complex64;
use rustfft::{Fft, FftPlanner};
use std::f64::consts::PI;
use std::sync::{Arc, OnceLock};

/// Number of complex QMF subbands mandated by clause 7.4.
pub const QMF_BANDS: usize = 64;
/// Fixed causal latency of the normative analysis/synthesis identity path.
pub const QMF_ROUNDTRIP_LATENCY_SAMPLES: usize = 577;
/// Length of the normative prototype and analysis state.
pub const QMF_LENGTH: usize = 640;
const SYNTHESIS_LENGTH: usize = 2 * QMF_LENGTH;
#[cfg(test)]
const ANALYSIS_TILE_WIDTH: usize = 8;
#[cfg(test)]
const SYNTHESIS_TILE_WIDTH: usize = 8;
#[cfg(test)]
const PHASE_TABLE_LENGTH: usize = QMF_BANDS * (2 * QMF_BANDS);

#[allow(dead_code)]
mod generated {
    include!("generated_etsi_tables.rs");
}

fn prototype_f64() -> &'static [f64] {
    static PROTOTYPE: OnceLock<Box<[f64]>> = OnceLock::new();
    PROTOTYPE.get_or_init(|| {
        generated::PROT64
            .iter()
            .copied()
            .map(f64::from)
            .collect::<Vec<_>>()
            .into_boxed_slice()
    })
}

#[cfg(test)]
fn analysis_phase(subband: usize, folded_index: usize) -> Complex64 {
    let angle = PI * (subband as f64 + 0.5) * (folded_index as f64 - 0.5) / QMF_BANDS as f64;
    Complex64::from_polar(1.0, angle)
}

#[cfg(test)]
fn analysis_phases() -> &'static [[Complex64; ANALYSIS_TILE_WIDTH]] {
    static PHASES: OnceLock<Box<[[Complex64; ANALYSIS_TILE_WIDTH]]>> = OnceLock::new();
    PHASES.get_or_init(|| {
        let mut phases =
            vec![[Complex64::ZERO; ANALYSIS_TILE_WIDTH]; PHASE_TABLE_LENGTH / ANALYSIS_TILE_WIDTH]
                .into_boxed_slice();
        for (tile_index, tile) in phases.chunks_exact_mut(2 * QMF_BANDS).enumerate() {
            for (folded_index, row) in tile.iter_mut().enumerate() {
                for (lane, phase) in row.iter_mut().enumerate() {
                    *phase = analysis_phase(tile_index * ANALYSIS_TILE_WIDTH + lane, folded_index);
                }
            }
        }
        phases
    })
}

#[cfg(test)]
fn synthesis_phase(sample_index: usize, subband: usize) -> Complex64 {
    // Clause 7.3 centers the synthesis index at j - 128 + 1/2.
    let angle = PI / 256.0 * (2 * subband + 1) as f64 * (2.0 * sample_index as f64 - 255.0);
    Complex64::from_polar(1.0, angle)
}

#[cfg(test)]
struct SynthesisPhaseTile {
    real: [f64; SYNTHESIS_TILE_WIDTH],
    imag: [f64; SYNTHESIS_TILE_WIDTH],
}

#[cfg(test)]
fn synthesis_phases() -> &'static [SynthesisPhaseTile] {
    static PHASES: OnceLock<Vec<SynthesisPhaseTile>> = OnceLock::new();
    PHASES.get_or_init(|| {
        (0..PHASE_TABLE_LENGTH / SYNTHESIS_TILE_WIDTH)
            .map(|index| {
                let sample_start = index / QMF_BANDS * SYNTHESIS_TILE_WIDTH;
                let band = index % QMF_BANDS;
                let phases: [Complex64; SYNTHESIS_TILE_WIDTH] =
                    std::array::from_fn(|lane| synthesis_phase(sample_start + lane, band));
                SynthesisPhaseTile {
                    real: phases.map(|phase| phase.re),
                    imag: phases.map(|phase| phase.im),
                }
            })
            .collect()
    })
}

/// Length of the FFT both directions reduce to.
const FFT_LENGTH: usize = 2 * QMF_BANDS;

/// The unnormalised inverse DFT (`e^{+2 pi i k n / 128}`) and its scratch
/// length, which fits on the stack.
fn inverse_fft() -> &'static Arc<dyn Fft<f64>> {
    static FFT: OnceLock<Arc<dyn Fft<f64>>> = OnceLock::new();
    FFT.get_or_init(|| {
        let fft = FftPlanner::new().plan_fft_inverse(FFT_LENGTH);
        assert!(fft.get_inplace_scratch_len() <= FFT_LENGTH);
        fft
    })
}

fn run_inverse_fft(buffer: &mut [Complex64; FFT_LENGTH]) {
    let fft = inverse_fft();
    let mut scratch = [Complex64::ZERO; FFT_LENGTH];
    fft.process_with_scratch(buffer, &mut scratch[..fft.get_inplace_scratch_len()]);
}

fn unit(angle: f64) -> Complex64 {
    Complex64::from_polar(1.0, angle)
}

/// Clause 7.2: X[k] = sum_n u[n] e^{i pi (k + 1/2)(n - 1/2) / 64}, which is
/// e^{-i pi (k + 1/2) / 128} times the inverse DFT of u[n] e^{i pi n / 128}.
struct AnalysisTwiddles {
    pre: [Complex64; FFT_LENGTH],
    post: [Complex64; QMF_BANDS],
}

fn analysis_twiddles() -> &'static AnalysisTwiddles {
    static TWIDDLES: OnceLock<AnalysisTwiddles> = OnceLock::new();
    TWIDDLES.get_or_init(|| AnalysisTwiddles {
        pre: std::array::from_fn(|n| unit(PI * n as f64 / FFT_LENGTH as f64)),
        post: std::array::from_fn(|k| unit(-PI * (k as f64 + 0.5) / FFT_LENGTH as f64)),
    })
}

/// Clause 7.3: v[j] = Re(sum_k X[k] e^{i pi (2k + 1)(2j - 255) / 256}) / 64,
/// the real part of e^{i pi (j - 127.5) / 128} times the inverse DFT of
/// X[k] e^{-i 255 pi k / 128}.
struct SynthesisTwiddles {
    pre: [Complex64; QMF_BANDS],
    post: [Complex64; FFT_LENGTH],
}

fn synthesis_twiddles() -> &'static SynthesisTwiddles {
    static TWIDDLES: OnceLock<SynthesisTwiddles> = OnceLock::new();
    TWIDDLES.get_or_init(|| SynthesisTwiddles {
        pre: std::array::from_fn(|k| unit(-255.0 * PI * k as f64 / FFT_LENGTH as f64)),
        post: std::array::from_fn(|j| unit(PI * (j as f64 - 127.5) / FFT_LENGTH as f64)),
    })
}

fn synthesize_samples(subbands: &[Complex64; QMF_BANDS], output: &mut [f64]) {
    if subbands.iter().all(|value| *value == Complex64::ZERO) {
        output.fill(0.0);
        return;
    }
    let twiddles = synthesis_twiddles();
    let mut buffer = [Complex64::ZERO; FFT_LENGTH];
    for ((slot, value), twiddle) in buffer.iter_mut().zip(subbands).zip(&twiddles.pre) {
        *slot = value * twiddle;
    }
    run_inverse_fft(&mut buffer);
    for ((sample, value), twiddle) in output.iter_mut().zip(&buffer).zip(&twiddles.post) {
        *sample = (value * twiddle).re / 64.0;
    }
}

/// The direct clause 7.3 sum the FFT replaces, kept to test against.
#[cfg(test)]
fn synthesize_samples_direct(subbands: &[Complex64; QMF_BANDS], output: &mut [f64]) {
    if subbands.iter().all(|value| *value == Complex64::ZERO) {
        output.fill(0.0);
        return;
    }
    // Adjacent lanes accumulate independent samples, allowing SIMD without
    // changing the subband addition order of any individual sample.
    for (samples, phases) in output
        .chunks_exact_mut(SYNTHESIS_TILE_WIDTH)
        .zip(synthesis_phases().chunks_exact(QMF_BANDS))
    {
        let mut sums = [0.0; SYNTHESIS_TILE_WIDTH];
        for (value, row) in subbands.iter().zip(phases) {
            for (lane, sample) in sums.iter_mut().enumerate() {
                *sample += (value.re * row.real[lane] - value.im * row.imag[lane]) / 64.0;
            }
        }
        samples.copy_from_slice(&sums);
    }
}

/// Stateful, direct-equation f64 implementation of the clause 7 transform pair.
#[derive(Clone, Debug)]
pub struct ReferenceQmf64F64 {
    analysis_state: [f64; QMF_LENGTH],
    synthesis_state: [f64; SYNTHESIS_LENGTH],
}

impl ReferenceQmf64F64 {
    /// Creates a transform with both normative history buffers initialized to zero.
    #[must_use]
    pub fn new() -> Self {
        Self {
            analysis_state: [0.0; QMF_LENGTH],
            synthesis_state: [0.0; SYNTHESIS_LENGTH],
        }
    }

    /// Clears both analysis and synthesis history, for stream discontinuities.
    pub fn reset(&mut self) {
        self.analysis_state.fill(0.0);
        self.synthesis_state.fill(0.0);
    }

    /// Applies clauses 7.2 pseudocode 8 through 12 to one 64-sample block.
    #[must_use]
    pub fn analyze(&mut self, pcm: &[f64; QMF_BANDS]) -> [Complex64; QMF_BANDS] {
        self.analysis_state
            .copy_within(0..QMF_LENGTH - QMF_BANDS, QMF_BANDS);
        for (destination, sample) in self.analysis_state[..QMF_BANDS]
            .iter_mut()
            .zip(pcm.iter().rev())
        {
            *destination = *sample;
        }

        let mut folded = [0.0; 2 * QMF_BANDS];
        for (state, window) in self
            .analysis_state
            .chunks_exact(folded.len())
            .zip(prototype_f64().chunks_exact(folded.len()))
        {
            for ((output, &sample), &weight) in folded.iter_mut().zip(state).zip(window) {
                *output += sample * weight;
            }
        }

        let mut subbands = [Complex64::ZERO; QMF_BANDS];
        if folded.iter().all(|&sample| sample == 0.0) {
            return subbands;
        }
        let twiddles = analysis_twiddles();
        let mut buffer = [Complex64::ZERO; FFT_LENGTH];
        for ((slot, &sample), twiddle) in buffer.iter_mut().zip(&folded).zip(&twiddles.pre) {
            *slot = twiddle * sample;
        }
        run_inverse_fft(&mut buffer);
        for ((output, value), twiddle) in subbands.iter_mut().zip(&buffer).zip(&twiddles.post) {
            *output = value * twiddle;
        }
        subbands
    }

    /// The direct clause 7.2 sum the FFT replaces, kept to test against.
    #[cfg(test)]
    fn analyze_direct(&mut self, pcm: &[f64; QMF_BANDS]) -> [Complex64; QMF_BANDS] {
        self.analysis_state
            .copy_within(0..QMF_LENGTH - QMF_BANDS, QMF_BANDS);
        for (destination, sample) in self.analysis_state[..QMF_BANDS]
            .iter_mut()
            .zip(pcm.iter().rev())
        {
            *destination = *sample;
        }
        let mut folded = [0.0; 2 * QMF_BANDS];
        for (state, window) in self
            .analysis_state
            .chunks_exact(folded.len())
            .zip(prototype_f64().chunks_exact(folded.len()))
        {
            for ((output, &sample), &weight) in folded.iter_mut().zip(state).zip(window) {
                *output += sample * weight;
            }
        }
        let mut subbands = [Complex64::ZERO; QMF_BANDS];
        if folded.iter().all(|&sample| sample == 0.0) {
            return subbands;
        }
        for (outputs, tile) in subbands
            .chunks_exact_mut(ANALYSIS_TILE_WIDTH)
            .zip(analysis_phases().chunks_exact(folded.len()))
        {
            let mut sums = [Complex64::ZERO; ANALYSIS_TILE_WIDTH];
            for (sample, phases) in folded.iter().copied().zip(tile) {
                for (output, phase) in sums.iter_mut().zip(phases) {
                    *output += Complex64::new(sample * phase.re, sample * phase.im);
                }
            }
            outputs.copy_from_slice(&sums);
        }
        subbands
    }

    /// Applies clauses 7.3 pseudocode 13 through 17 to one complex timeslot.
    #[must_use]
    pub fn synthesize(&mut self, subbands: &[Complex64; QMF_BANDS]) -> [f64; QMF_BANDS] {
        self.synthesis_state
            .copy_within(0..SYNTHESIS_LENGTH - 2 * QMF_BANDS, 2 * QMF_BANDS);

        synthesize_samples(subbands, &mut self.synthesis_state[..2 * QMF_BANDS]);

        let mut pcm = [0.0; QMF_BANDS];
        let prototype = prototype_f64();
        for (timeslot, output) in pcm.iter_mut().enumerate() {
            for fold in 0..QMF_LENGTH / QMF_BANDS {
                let window_index = fold * QMF_BANDS + timeslot;
                let synthesis_index = if fold % 2 == 0 {
                    2 * fold * QMF_BANDS + timeslot
                } else {
                    2 * (fold - 1) * QMF_BANDS + 3 * QMF_BANDS + timeslot
                };
                *output += self.synthesis_state[synthesis_index] * prototype[window_index];
            }
        }
        pcm
    }
}

impl Default for ReferenceQmf64F64 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(seed: usize, length: usize) -> Vec<f64> {
        (0..length)
            .map(|n| (((n * 7919 + seed * 104_729) % 2003) as f64 / 1001.5 - 1.0) * 0.8)
            .collect()
    }

    #[test]
    fn fft_analysis_matches_the_direct_sums() {
        let (mut fast, mut direct) = (ReferenceQmf64F64::new(), ReferenceQmf64F64::new());
        let pcm = signal(3, QMF_BANDS * 40);
        for block in pcm.chunks_exact(QMF_BANDS) {
            let block: &[f64; QMF_BANDS] = block.try_into().unwrap();
            let (a, b) = (fast.analyze(block), direct.analyze_direct(block));
            for (a, b) in a.iter().zip(&b) {
                assert!((a - b).norm() <= 1e-12 * (1.0 + b.norm()), "{a} {b}");
            }
        }
    }

    #[test]
    fn fft_synthesis_matches_the_direct_sums() {
        for seed in 0..20 {
            let values = signal(seed, 2 * QMF_BANDS);
            let subbands: [Complex64; QMF_BANDS] =
                std::array::from_fn(|k| Complex64::new(values[2 * k], values[2 * k + 1]));
            let (mut a, mut b) = ([0.0; 2 * QMF_BANDS], [0.0; 2 * QMF_BANDS]);
            synthesize_samples(&subbands, &mut a);
            synthesize_samples_direct(&subbands, &mut b);
            for (a, b) in a.iter().zip(&b) {
                assert!((a - b).abs() <= 1e-12, "{a} {b}");
            }
        }
    }

    const IMPULSE_POSITIONS: [usize; 5] = [0, 1, 31, 32, 63];

    fn analyze_indexed_reference(
        qmf: &mut ReferenceQmf64F64,
        pcm: &[f64; QMF_BANDS],
    ) -> [Complex64; QMF_BANDS] {
        qmf.analysis_state
            .copy_within(0..QMF_LENGTH - QMF_BANDS, QMF_BANDS);
        for (destination, sample) in qmf.analysis_state[..QMF_BANDS]
            .iter_mut()
            .zip(pcm.iter().rev())
        {
            *destination = *sample;
        }

        let mut folded = [0.0; 2 * QMF_BANDS];
        let prototype = prototype_f64();
        for (index, value) in folded.iter_mut().enumerate() {
            for fold in 0..QMF_LENGTH / (2 * QMF_BANDS) {
                let window_index = index + fold * 2 * QMF_BANDS;
                *value += qmf.analysis_state[window_index] * prototype[window_index];
            }
        }

        let mut subbands = [Complex64::ZERO; QMF_BANDS];
        for (subband, output) in subbands.iter_mut().enumerate() {
            for (index, sample) in folded.iter().copied().enumerate() {
                let phase = analysis_phase(subband, index);
                *output += Complex64::new(sample * phase.re, sample * phase.im);
            }
        }
        subbands
    }

    fn deterministic_block(block_index: usize) -> [f64; QMF_BANDS] {
        std::array::from_fn(|sample_index| {
            let residue = (block_index * 73 + sample_index * 19) % 503;
            let value = (residue as f64 - 251.0) / 256.0;
            if (block_index + sample_index) % 2 == 0 {
                value
            } else {
                -value
            }
        })
    }

    fn compare_block(
        candidate: &mut ReferenceQmf64F64,
        reference: &mut ReferenceQmf64F64,
        pcm: &[f64; QMF_BANDS],
        block_index: usize,
    ) {
        let expected = analyze_indexed_reference(reference, pcm);
        let actual = candidate.analyze_direct(pcm);
        for (subband, (actual, expected)) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                actual.re.to_bits(),
                expected.re.to_bits(),
                "real component differs at block {block_index}, subband {subband}"
            );
            assert_eq!(
                actual.im.to_bits(),
                expected.im.to_bits(),
                "imaginary component differs at block {block_index}, subband {subband}"
            );
        }
    }

    fn compare_zero_flush(
        candidate: &mut ReferenceQmf64F64,
        reference: &mut ReferenceQmf64F64,
        next_block_index: &mut usize,
    ) {
        let alternating_signed_zero =
            std::array::from_fn(|index| if index % 2 == 0 { -0.0 } else { 0.0 });
        compare_block(
            candidate,
            reference,
            &alternating_signed_zero,
            *next_block_index,
        );
        *next_block_index += 1;
        compare_block(candidate, reference, &[-0.0; QMF_BANDS], *next_block_index);
        *next_block_index += 1;
        for _ in 2..16 {
            compare_block(candidate, reference, &[0.0; QMF_BANDS], *next_block_index);
            *next_block_index += 1;
        }
    }

    #[test]
    fn tiled_synthesis_matches_original_sample_order_bits() {
        let mut output = [0.0; 2 * QMF_BANDS];
        for block_index in 0..128 {
            let real = deterministic_block(block_index);
            let imaginary = deterministic_block(block_index + 173);
            let subbands = std::array::from_fn(|band| match block_index {
                0 => Complex64::new(-0.0, 0.0),
                1 => Complex64::new(real[band] * f64::MIN_POSITIVE, imaginary[band]),
                2 => Complex64::new(real[band], imaginary[band] * f64::MIN_POSITIVE),
                _ => Complex64::new(real[band], imaginary[band]),
            });
            synthesize_samples_direct(&subbands, &mut output);

            for (sample_index, actual) in output.iter().enumerate() {
                let mut expected = 0.0;
                for (band, value) in subbands.iter().enumerate() {
                    expected += (value * synthesis_phase(sample_index, band)).re / 64.0;
                }
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "synthesis bits at block {block_index}, sample {sample_index}"
                );
            }
        }
    }

    #[test]
    fn tiled_analysis_matches_original_indexed_f64_bits() {
        let mut candidate = ReferenceQmf64F64::new();
        let mut reference = ReferenceQmf64F64::new();
        let mut block_index = 0;

        for history_index in 0..32 {
            compare_block(
                &mut candidate,
                &mut reference,
                &deterministic_block(history_index),
                block_index,
            );
            block_index += 1;
        }
        candidate.reset();
        reference.reset();
        compare_zero_flush(&mut candidate, &mut reference, &mut block_index);

        for signal_index in 0..256 {
            compare_block(
                &mut candidate,
                &mut reference,
                &deterministic_block(signal_index),
                block_index,
            );
            block_index += 1;
        }

        for (impulse_index, position) in IMPULSE_POSITIONS.iter().copied().enumerate() {
            let amplitude = if impulse_index % 2 == 0 { 1.0 } else { -0.5 };
            let mut impulse = [0.0; QMF_BANDS];
            impulse[position] = amplitude;
            compare_block(&mut candidate, &mut reference, &impulse, block_index);
            block_index += 1;
        }
        compare_zero_flush(&mut candidate, &mut reference, &mut block_index);

        candidate.reset();
        reference.reset();
        for (impulse_index, position) in IMPULSE_POSITIONS.iter().copied().enumerate() {
            let amplitude = if impulse_index % 2 == 0 { -1.0 } else { 0.25 };
            let mut impulse = [0.0; QMF_BANDS];
            impulse[position] = amplitude;
            compare_block(&mut candidate, &mut reference, &impulse, block_index);
            block_index += 1;
        }
        compare_zero_flush(&mut candidate, &mut reference, &mut block_index);

        assert_eq!(block_index, 346, "the regression corpus size changed");
    }
}
