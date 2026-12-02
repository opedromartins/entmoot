//! The computer's own microphone, for dictation.
//!
//! Unlike the meeting audio, which the extension sends already at 16 kHz mono,
//! the device speaks whatever it likes (48 kHz stereo floats, usually): this
//! turns it into the 16 kHz mono PCM the rest of the app works with.

use std::sync::mpsc;
use std::thread::JoinHandle;

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamError};

use crate::SAMPLE_RATE;

/// Samples per frame handed on: 20 ms.
const FRAME: usize = SAMPLE_RATE as usize / 50;

/// Names of the input devices, the default first.
pub fn devices() -> Result<Vec<String>> {
    let host = cpal::default_host();
    let default = host.default_input_device().and_then(|d| d.name().ok());
    let mut names: Vec<String> = host.input_devices().context("listing the microphones")?.filter_map(|d| d.name().ok()).collect();
    names.sort();
    names.dedup();
    if let Some(default) = default {
        names.retain(|n| *n != default);
        names.insert(0, default);
    }
    #[cfg(target_os = "linux")]
    let names = useful_on_linux(names);
    Ok(names)
}

/// ALSA lists every way into every card (`hw:`, `plughw:`, `dsnoop:`, one
/// per subdevice), which mean nothing to the user and mostly fail while the
/// sound server holds the card. The sound server's own devices are the ones
/// to offer; it picks the microphone in the system's settings. Without one,
/// each card once, by `sysdefault`. `default` goes too: the window offers
/// the system's default already.
#[cfg(target_os = "linux")]
fn useful_on_linux(names: Vec<String>) -> Vec<String> {
    let server = |n: &str| n == "pipewire" || n == "pulse";
    let has_server = names.iter().any(|n| server(n));
    names.into_iter().filter(|n| server(n) || (!has_server && n.starts_with("sysdefault:"))).collect()
}

/// Mixes to mono and resamples by averaging over each output sample's span of
/// the input: crude next to a proper filter, and plenty for speech.
struct Resampler {
    /// Input samples per output sample.
    ratio: f64,
    sum: f64,
    /// How much of the current output sample has been seen, in input samples.
    seen: f64,
}

impl Resampler {
    fn new(from_hz: u32) -> Self {
        Self { ratio: from_hz as f64 / SAMPLE_RATE as f64, sum: 0.0, seen: 0.0 }
    }

    fn push(&mut self, x: f32, out: &mut Vec<f32>) {
        let mut weight = 1.0;
        while weight > 1e-9 {
            let room = self.ratio - self.seen;
            if weight >= room {
                self.sum += x as f64 * room;
                out.push((self.sum / self.ratio) as f32);
                weight -= room;
                self.sum = 0.0;
                self.seen = 0.0;
            } else {
                self.sum += x as f64 * weight;
                self.seen += weight;
                weight = 0.0;
            }
        }
    }
}

/// Interleaved device samples in, 20 ms frames of 16 kHz mono out.
struct Pipe<F: FnMut(u64, &[i16])> {
    channels: usize,
    resampler: Resampler,
    pending: Vec<i16>,
    resampled: Vec<f32>,
    /// Samples handed on so far: time comes from counting them, so frames are
    /// contiguous however the device times its callbacks.
    emitted: u64,
    start_ms: u64,
    on_frame: F,
}

impl<F: FnMut(u64, &[i16])> Pipe<F> {
    fn new(channels: usize, from_hz: u32, start_ms: u64, on_frame: F) -> Self {
        Self { channels: channels.max(1), resampler: Resampler::new(from_hz), pending: Vec::new(), resampled: Vec::new(), emitted: 0, start_ms, on_frame }
    }

    fn feed(&mut self, interleaved: &[f32]) {
        self.resampled.clear();
        for group in interleaved.chunks_exact(self.channels) {
            let mono = group.iter().sum::<f32>() / self.channels as f32;
            self.resampler.push(mono, &mut self.resampled);
        }
        self.pending.extend(self.resampled.iter().map(|&x| (x.clamp(-1.0, 1.0) * 32767.0) as i16));
        while self.pending.len() >= FRAME {
            let t_ms = self.start_ms + self.emitted * 1000 / SAMPLE_RATE as u64;
            (self.on_frame)(t_ms, &self.pending[..FRAME]);
            self.pending.drain(..FRAME);
            self.emitted += FRAME as u64;
        }
    }
}

/// An open microphone. Dropping it stops listening.
pub struct Mic {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    name: String,
}

impl Mic {
    /// Starts listening on the device called `device`, or on the system's
    /// default when none is named or the one named is gone. `on_frame` gets
    /// 20 ms of 16 kHz mono with the time of its first sample, `start_ms` plus
    /// what was heard before it; `on_error` hears of the device failing later
    /// (unplugged, say), after which no more frames come.
    pub fn start(
        device: Option<&str>,
        start_ms: u64,
        on_frame: impl FnMut(u64, &[i16]) + Send + 'static,
        on_error: impl FnMut(String) + Send + 'static,
    ) -> Result<Self> {
        let wanted = device.map(str::to_string);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        // The stream cannot leave the thread that built it.
        let thread = std::thread::spawn(move || match open(wanted.as_deref(), start_ms, on_frame, on_error) {
            Ok((stream, name)) => {
                ready_tx.send(Ok(name)).ok();
                // Ends when told to, or when the `Mic` is gone.
                stop_rx.recv().ok();
                drop(stream);
            }
            Err(e) => {
                ready_tx.send(Err(e)).ok();
            }
        });
        let name = ready_rx.recv().map_err(|_| anyhow!("a thread do microfone terminou sem responder"))??;
        Ok(Self { stop: Some(stop_tx), thread: Some(thread), name })
    }

    /// The device in use.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

fn open(
    wanted: Option<&str>,
    start_ms: u64,
    on_frame: impl FnMut(u64, &[i16]) + Send + 'static,
    mut on_error: impl FnMut(String) + Send + 'static,
) -> Result<(cpal::Stream, String)> {
    let host = cpal::default_host();
    let named = wanted.and_then(|name| host.input_devices().ok()?.find(|d| d.name().is_ok_and(|n| n == name)));
    if wanted.is_some() && named.is_none() {
        log::warn!("microphone {wanted:?} not found: using the default");
    }
    let device = named.or_else(|| host.default_input_device()).ok_or_else(|| anyhow!("Nenhum microfone foi encontrado."))?;
    let name = device.name().unwrap_or_default();
    let config = device.default_input_config().with_context(|| format!("opening the microphone {name}"))?;
    let (channels, hz, format) = (config.channels() as usize, config.sample_rate().0, config.sample_format());
    log::info!("microphone {name}: {hz} Hz, {channels} channel(s), {format:?}");
    let config = config.config();
    let pipe = Pipe::new(channels, hz, start_ms, on_frame);
    let on_stream_error = move |e: StreamError| {
        on_error(match e {
            StreamError::DeviceNotAvailable => "O microfone foi desconectado.".to_string(),
            e => format!("O microfone parou de responder: {e}"),
        })
    };
    let stream = match format {
        SampleFormat::F32 => listen::<f32, _>(&device, &config, pipe, on_stream_error),
        SampleFormat::I16 => listen::<i16, _>(&device, &config, pipe, on_stream_error),
        SampleFormat::U16 => listen::<u16, _>(&device, &config, pipe, on_stream_error),
        other => Err(anyhow!("formato de áudio sem suporte: {other:?}")),
    }?;
    stream.play().with_context(|| format!("starting the microphone {name}"))?;
    Ok((stream, name))
}

fn listen<T, F>(device: &cpal::Device, config: &cpal::StreamConfig, mut pipe: Pipe<F>, on_error: impl FnMut(StreamError) + Send + 'static) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
    F: FnMut(u64, &[i16]) + Send + 'static,
{
    let mut floats = Vec::new();
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _| {
            floats.clear();
            floats.extend(data.iter().map(|&s| f32::from_sample(s)));
            pipe.feed(&floats);
        },
        on_error,
        None,
    )?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(channels: usize, hz: u32, input: &[f32]) -> Vec<(u64, Vec<i16>)> {
        let frames = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = frames.clone();
        let mut pipe = Pipe::new(channels, hz, 10_000, move |t, f: &[i16]| kept.lock().unwrap().push((t, f.to_vec())));
        // In uneven pieces, as devices deliver it.
        for piece in input.chunks(channels * 441) {
            pipe.feed(piece);
        }
        let out = frames.lock().unwrap().clone();
        out
    }

    #[test]
    fn stereo_48k_becomes_mono_16k_in_20_ms_frames() {
        // One second of a constant: left 0.5, right 0.1, so the mono is 0.3.
        let input: Vec<f32> = (0..48_000).flat_map(|_| [0.5, 0.1]).collect();
        let out = run(2, 48_000, &input);
        assert_eq!(out.len(), 50);
        assert!(out.iter().all(|(_, f)| f.len() == FRAME));
        let level = (0.3f32 * 32767.0) as i16;
        assert!(out.iter().all(|(_, f)| f.iter().all(|&s| (s - level).abs() <= 2)), "{:?}", &out[1].1[..4]);
    }

    #[test]
    fn frames_are_stamped_without_gaps() {
        let out = run(1, 44_100, &vec![0.2; 44_100]);
        for (i, (t, _)) in out.iter().enumerate() {
            assert_eq!(*t, 10_000 + 20 * i as u64);
        }
        // A second of audio gives (nearly) a second of frames.
        assert!(out.len() >= 49);
    }

    #[test]
    fn sixteen_k_passes_through() {
        let input: Vec<f32> = (0..FRAME).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
        let out = run(1, 16_000, &input);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1[0], (0.5f32 * 32767.0) as i16);
        assert_eq!(out[0].1[1], (-0.5f32 * 32767.0) as i16);
    }
}
