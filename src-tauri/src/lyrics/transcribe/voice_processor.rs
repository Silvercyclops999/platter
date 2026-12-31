//! The voice separated on the processor, for a computer without a graphics
//! card (a Platter Bridge). The same model and weights file as on the card,
//! run by rten: about as fast as playing the song on four older cores, and
//! several times that on newer ones.
//!
//! How the model computes is in voice.onnx.gz (made by
//! scripts/export-voice-graph.py), with every weight left out and named as
//! in the weights file. Only the singing is computed to the end, in mono:
//! the speech model hears nothing else.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use demucs_core::TRAINING_LENGTH as SEGMENT;
use demucs_core::dsp::cac::cac_data_to_complex;
use demucs_core::dsp::stft::Stft;
use demucs_core::num_chunks;
use rten::{Model, ModelOptions, NodeId, RunOptions, ThreadPool, Value, ValueOrView};
use rten_tensor::NdTensor;

use super::engine::{Progress, Step, Stop};
use super::voice::{RATE, VoiceError, checked, demucs::to_speech};

static GRAPH: &[u8] = include_bytes!("voice.onnx.gz");
const N_FFT: usize = 4096;
const HOP: usize = N_FFT / 4;
const BINS: usize = N_FFT / 2;
const FRAMES: usize = SEGMENT.div_ceil(HOP);
/// Each stretch starts this long after the last: a quarter is heard twice.
const STRIDE: usize = SEGMENT * 3 / 4;

fn failed(e: impl std::fmt::Display) -> VoiceError {
    VoiceError::Failed(e.to_string())
}

/// The weights as the graph names them (.data after the name in the file),
/// each as 32-bit floats.
fn weights(file: &[u8]) -> Result<Vec<(String, Vec<u8>)>, VoiceError> {
    let st = safetensors::SafeTensors::deserialize(file).map_err(|e| failed(format!("voice model didn't load: {e}")))?;
    st.tensors()
        .into_iter()
        .map(|(name, t)| {
            let floats = match t.dtype() {
                safetensors::Dtype::F16 => {
                    t.data().as_chunks::<2>().0.iter().flat_map(|b| half::f16::from_le_bytes(*b).to_f32().to_le_bytes()).collect()
                }
                safetensors::Dtype::F32 => t.data().to_vec(),
                other => return Err(failed(format!("voice model has {other:?} weights"))),
            };
            Ok((format!("{name}.data"), floats))
        })
        .collect()
}

/// The loaded model.
struct Net {
    model: Model,
    mix: NodeId,
    mag: NodeId,
    out: [NodeId; 2],
    stft: Stft,
    pool: Arc<ThreadPool>,
}

impl Net {
    fn load(file: &Path, threads: usize) -> Result<Self, VoiceError> {
        let bytes = std::fs::read(file).map_err(|e| failed(format!("voice model unreadable: {e}")))?;
        let mut graph = Vec::new();
        flate2::read::GzDecoder::new(GRAPH).read_to_end(&mut graph).map_err(failed)?;
        let mut opts = ModelOptions::with_all_ops();
        for (name, data) in weights(&bytes)? {
            opts.external_data(&name, data);
        }
        drop(bytes);
        let model = opts.load(graph).map_err(|e| failed(format!("voice model didn't load: {e}")))?;
        let node = |n: &str| model.node_id(n).map_err(failed);
        let (mix, mag, out) = (node("mix")?, node("mag")?, [node("freq")?, node("time")?]);
        // Made here, so its threads have this thread's priority.
        let pool = Arc::new(ThreadPool::with_num_threads(threads.max(1)));
        Ok(Self { model, mix, mag, out, stft: Stft::new(N_FFT, HOP), pool })
    }

    /// The singing in one stretch (at most [`SEGMENT`] frames of stereo), in mono.
    fn stretch(&mut self, song: &[[f32; 2]]) -> Result<Vec<f32>, VoiceError> {
        let mut mix = vec![0.0f32; 2 * SEGMENT];
        for (i, f) in song.iter().enumerate() {
            mix[i] = f[0];
            mix[SEGMENT + i] = f[1];
        }
        // Left real, left imaginary, right real, right imaginary, each bins by frames.
        let mut mag = vec![0.0f32; 4 * BINS * FRAMES];
        for (side, out) in mix.chunks(SEGMENT).zip(mag.chunks_mut(2 * BINS * FRAMES)) {
            let spec = self.stft.forward(side).map_err(failed)?;
            let (re, im) = out.split_at_mut(BINS * FRAMES);
            for (t, bins) in spec.chunks(BINS).enumerate() {
                for (b, c) in bins.iter().enumerate() {
                    re[b * FRAMES + t] = c.re;
                    im[b * FRAMES + t] = c.im;
                }
            }
        }
        let mix = NdTensor::from_data([1, 2, SEGMENT], mix);
        let mag = NdTensor::from_data([1, 4, BINS, FRAMES], mag);
        let inputs: Vec<(NodeId, ValueOrView)> = vec![(self.mix, mix.into()), (self.mag, mag.into())];
        let run = RunOptions::default().with_thread_pool(Some(self.pool.clone()));
        let [freq, time] = self.model.run_n(inputs, self.out, Some(run)).map_err(failed)?;
        let (freq, time) = (floats(freq, 4 * BINS * FRAMES)?, floats(time, 2 * SEGMENT)?);
        // Both sides together before the transform back: it's the same sum.
        let (fl, fr) = freq.split_at(2 * BINS * FRAMES);
        let both: Vec<f32> = fl.iter().zip(fr).map(|(l, r)| (l + r) / 2.0).collect();
        let wave = self.stft.inverse(&cac_data_to_complex(&both, BINS, FRAMES), SEGMENT).map_err(failed)?;
        let (tl, tr) = time.split_at(SEGMENT);
        Ok(wave.iter().zip(tl.iter().zip(tr)).take(song.len()).map(|(f, (l, r))| f + (l + r) / 2.0).collect())
    }
}

fn floats(v: Value, len: usize) -> Result<Vec<f32>, VoiceError> {
    let t: rten_tensor::Tensor<f32> = v.try_into().map_err(|e| failed(format!("voice model gave back something else: {e:?}")))?;
    let out = t.into_data();
    if out.len() == len { Ok(out) } else { Err(failed(format!("voice model gave back {} samples, not {len}", out.len()))) }
}

/// How much sample `i` of a stretch counts where stretches overlap: most in
/// the middle.
fn weight(i: usize, len: usize) -> f32 {
    if len <= 1 { 1.0 } else { 1.0 - (2.0 * i as f32 / (len - 1) as f32 - 1.0).abs() }
}

/// Goes through a song in overlapping stretches and puts what `f` makes of
/// each back together. `f` gets the stretch and its number.
fn in_stretches(song: &[[f32; 2]], mut f: impl FnMut(usize, &[[f32; 2]]) -> Result<Vec<f32>, VoiceError>) -> Result<Vec<f32>, VoiceError> {
    let (mut out, mut sum) = (vec![0.0f32; song.len()], vec![0.0f32; song.len()]);
    for n in 0..num_chunks(song.len()) {
        let start = n * STRIDE;
        let part = &song[start..(start + SEGMENT).min(song.len())];
        let voice = f(n, part)?;
        for (i, v) in voice.iter().enumerate() {
            // Never quite nothing, so a song's very ends are kept.
            let w = weight(i, part.len()).max(1e-4);
            out[start + i] += v * w;
            sum[start + i] += w;
        }
    }
    for (o, s) in out.iter_mut().zip(sum) {
        *o /= s.max(1e-4);
    }
    Ok(out)
}

/// The singing in `song` (interleaved stereo at [`RATE`]) as 16 kHz mono.
/// The model is loaded for the song and freed after.
pub fn vocals(file: &Path, song: &[f32], threads: usize, stop: &Stop, progress: &Progress) -> Result<Vec<f32>, VoiceError> {
    progress(Step::Loading);
    let mut net = Net::load(file, threads)?;
    let song = song.as_chunks::<2>().0;
    let total = num_chunks(song.len());
    tracing::info!(stretches = total, threads, "separating the voice on the processor");
    progress(Step::Percent(0));
    let started = std::time::Instant::now();
    let mono = in_stretches(song, |n, part| {
        if stop.is_set() {
            return Err(VoiceError::Cancelled);
        }
        let v = net.stretch(part)?;
        progress(Step::Percent(((n + 1) * 100 / total).min(100) as u8));
        Ok(v)
    })?;
    drop(net);
    if stop.is_set() {
        return Err(VoiceError::Cancelled);
    }
    tracing::info!(audio_s = song.len() / RATE as usize, took_ms = started.elapsed().as_millis() as u64, "voice separated");
    Ok(to_speech(&checked(mono)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretches_go_back_together_as_the_song() {
        for len in [0usize, 1, 1000, SEGMENT, SEGMENT + 1, SEGMENT * 2 + 777] {
            let song: Vec<[f32; 2]> = (0..len).map(|i| { let x = (i as f32 * 0.01).sin(); [x, x] }).collect();
            let mut heard = 0;
            let out = in_stretches(&song, |n, part| {
                assert_eq!(n, heard);
                heard += 1;
                assert!(part.len() <= SEGMENT);
                Ok(part.iter().map(|f| f[0]).collect())
            })
            .unwrap();
            assert_eq!(out.len(), len);
            assert!(out.iter().zip(&song).all(|(a, b)| (a - b[0]).abs() < 1e-3), "{len}");
        }
    }

    #[test]
    fn a_stretch_that_goes_wrong_ends_it() {
        let song = vec![[0.0f32; 2]; SEGMENT * 2];
        let mut n = 0;
        let r = in_stretches(&song, |_, _| {
            n += 1;
            Err(VoiceError::Cancelled)
        });
        assert_eq!((r, n), (Err(VoiceError::Cancelled), 1));
    }

    /// The graph names its weights the way the weights file does, and
    /// nothing else is missing from it.
    #[test]
    fn the_graph_asks_for_the_weights_by_name() {
        let mut graph = Vec::new();
        flate2::read::GzDecoder::new(GRAPH).read_to_end(&mut graph).unwrap();
        let Err(e) = ModelOptions::with_all_ops().load(graph) else { panic!("loaded without its weights") };
        let e = e.to_string();
        assert!(e.contains("No such file") && e.contains("955717e8.") && e.contains(".data"), "{e}");
    }

    #[test]
    fn weights_that_cant_be_read_are_a_failed_separation() {
        let dir = tempfile::tempdir().unwrap();
        let none = Arc::new(|_| {}) as Progress;
        let missing = vocals(&dir.path().join("gone"), &[0.0; 4], 1, &Stop::new(), &none);
        assert!(matches!(missing, Err(VoiceError::Failed(m)) if m.contains("unreadable")));
        let bad = dir.path().join("bad.safetensors");
        std::fs::write(&bad, b"not a model").unwrap();
        assert!(matches!(vocals(&bad, &[0.0; 4], 1, &Stop::new(), &none), Err(VoiceError::Failed(m)) if m.contains("didn't load")));
    }

    #[test]
    fn half_floats_are_widened() {
        let half: Vec<u8> = [0.5f32, -2.0].iter().flat_map(|x| half::f16::from_f32(*x).to_le_bytes()).collect();
        let view = safetensors::tensor::TensorView::new(safetensors::Dtype::F16, vec![2], &half).unwrap();
        let file = safetensors::serialize([("a.b", view)], &None).unwrap();
        let w = weights(&file).unwrap();
        assert_eq!(w, vec![("a.b.data".to_string(), [0.5f32, -2.0].iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>())]);
    }
}
