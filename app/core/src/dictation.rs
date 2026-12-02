//! Dictation: the user's microphone, cut into utterances for the model.

use std::sync::{Arc, Mutex};

use anyhow::Result;

use crate::mic::Mic;
use crate::protocol::MIC_STREAM;
use crate::vad::{Segmenter, Utterance};

/// How many 20 ms frames make up one level reading: ten a second.
const LEVEL_FRAMES: usize = 5;

fn rms(frame: &[i16]) -> f32 {
    let sum: f64 = frame.iter().map(|&s| (s as f64) * (s as f64)).sum();
    ((sum / frame.len().max(1) as f64).sqrt() / 32768.0) as f32
}

/// A microphone being listened to. Stopping, or dropping, ends it.
pub struct Dictation {
    mic: Mic,
    segmenter: Arc<Mutex<Segmenter>>,
}

impl Dictation {
    /// Starts listening. `on_utterance` hears each stretch of speech once the
    /// speaker pauses; `on_level` hears how loud the microphone is, ten times
    /// a second (0 to 1, as a share of full scale); `on_error` hears of the
    /// microphone failing, after which `stop` still gives what was left.
    /// All three run on the audio thread, so they must not wait.
    pub fn start(
        device: Option<&str>,
        started_ms: u64,
        mut on_utterance: impl FnMut(Utterance) + Send + 'static,
        mut on_level: impl FnMut(f32) + Send + 'static,
        on_error: impl FnMut(String) + Send + 'static,
    ) -> Result<Self> {
        let segmenter = Arc::new(Mutex::new(Segmenter::new(MIC_STREAM)));
        let heard = segmenter.clone();
        let (mut frames, mut loudest) = (0, 0.0f32);
        let mic = Mic::start(
            device,
            started_ms,
            move |t_ms, frame| {
                loudest = loudest.max(rms(frame));
                frames += 1;
                if frames == LEVEL_FRAMES {
                    on_level(std::mem::take(&mut loudest));
                    frames = 0;
                }
                if let Some(utterance) = heard.lock().unwrap().feed(t_ms, frame) {
                    on_utterance(utterance);
                }
            },
            on_error,
        )?;
        Ok(Self { mic, segmenter })
    }

    /// The device in use.
    pub fn device(&self) -> &str {
        self.mic.name()
    }

    /// Stops listening. Returns the speech that was still open, if it holds
    /// enough to keep.
    pub fn stop(self) -> Option<Utterance> {
        let Self { mic, segmenter } = self;
        // The microphone first: its thread is the one that feeds the segmenter.
        drop(mic);
        let last = segmenter.lock().unwrap().close();
        last
    }
}
