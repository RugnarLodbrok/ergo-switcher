mod config;

use std::f64::consts::TAU;
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use libpulse_binding::{sample, stream};
use libpulse_simple_binding::Simple;
use serde::Deserialize;

use config::{Tone, Tones};

const SAMPLE_RATE: u32 = 48_000;
const SAMPLES_PER_MS: f64 = SAMPLE_RATE as f64 / 1000.0;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Signal {
    ManualSwitch,
    AutoSwitch,
    AutoSwitchDisabled,
    AutoSwitchEnabled,
}

#[derive(Clone)]
pub struct Sound {
    tones: Arc<Tones>,
    sender: Arc<Mutex<Option<Sender<Signal>>>>,
}

impl Sound {
    pub(crate) fn load(directory: &Path) -> Self {
        Self {
            tones: Arc::new(config::load(&directory.join(config::FILE))),
            sender: Arc::default(),
        }
    }

    pub(crate) fn play(&self, signal: Signal) {
        let mut sender = self.sender.lock().unwrap();
        if sender.is_none() {
            match start_worker(self.tones.clone()) {
                Ok(worker) => *sender = Some(worker),
                Err(error) => {
                    log::warn!("true-switcher: cannot start sound worker: {error}");
                    return;
                }
            }
        }
        if let Some(worker) = sender.as_ref()
            && let Err(error) = worker.send(signal)
        {
            log::warn!("true-switcher: sound worker unavailable: {error}");
            *sender = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn test_channel() -> (Self, mpsc::Receiver<Signal>) {
        let (sender, receiver) = mpsc::channel();
        (
            Self {
                tones: Arc::default(),
                sender: Arc::new(Mutex::new(Some(sender))),
            },
            receiver,
        )
    }
}

fn start_worker(tones: Arc<Tones>) -> std::io::Result<Sender<Signal>> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new().name("sound".into()).spawn(move || {
        let samples: std::collections::HashMap<_, _> = tones
            .iter()
            .map(|(&signal, tone)| (signal, synthesize(tone)))
            .collect();
        while let Ok(signal) = receiver.recv() {
            if let Err(error) = play(&samples[&signal]) {
                log::warn!("true-switcher: sound: {error}");
            }
        }
    })?;
    Ok(sender)
}

fn sample_count(duration_ms: f64) -> usize {
    (duration_ms * SAMPLES_PER_MS) as usize
}

fn synthesize(tone: &Tone) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (index, note) in tone.notes.iter().enumerate() {
        if index > 0 {
            bytes.resize(
                bytes.len() + sample_count(tone.pause_ms) * size_of::<i16>(),
                0,
            );
        }
        let count = sample_count(note.duration_ms);
        let fade_in = note.fade_in_ms * SAMPLES_PER_MS;
        let fade_out = note.fade_out_ms * SAMPLES_PER_MS;
        let angular_frequency = TAU * note.frequency_hz / f64::from(SAMPLE_RATE);
        for index in 0..count {
            let attack = fade_gain(index, fade_in);
            let release = fade_gain(count - 1 - index, fade_out);
            let wave = (angular_frequency * index as f64).sin();
            let sample = (wave * attack.min(release) * tone.volume * f64::from(i16::MAX)) as i16;
            bytes.extend_from_slice(&sample.to_ne_bytes());
        }
    }
    bytes
}

fn fade_gain(distance: usize, fade_samples: f64) -> f64 {
    if fade_samples == 0.0 {
        1.0
    } else {
        (distance as f64 / fade_samples).min(1.0)
    }
}

fn play(samples: &[u8]) -> Result<(), libpulse_binding::error::PAErr> {
    let spec = sample::Spec {
        format: sample::Format::S16NE,
        channels: 1,
        rate: SAMPLE_RATE,
    };
    let audio = Simple::new(
        None,
        "true-switcher",
        stream::Direction::Playback,
        None,
        "layout switch",
        &spec,
        None,
        None,
    )?;
    audio.write(samples)?;
    audio.drain()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_preserves_note_order_pause_and_linear_envelope() {
        let note = |frequency_hz| config::Note {
            frequency_hz,
            duration_ms: 1.0,
            fade_in_ms: 0.25,
            fade_out_ms: 0.25,
        };
        let tone = Tone {
            volume: 1.0,
            pause_ms: 0.5,
            notes: vec![note(3000.0), note(6000.0)],
        };
        let pcm = synthesize(&tone);
        let samples: Vec<_> = pcm
            .chunks_exact(2)
            .map(|bytes| i16::from_ne_bytes(bytes.try_into().unwrap()))
            .collect();
        let note_len = sample_count(1.0);
        let second_note = note_len + sample_count(tone.pause_ms);
        assert_eq!(samples.len(), second_note + note_len);
        assert!(
            samples[note_len..second_note]
                .iter()
                .all(|&sample| sample == 0)
        );
        assert_eq!(samples[0], 0);
        assert_eq!(samples[4], i16::MAX / 3);
        assert_eq!(samples[20], i16::MAX);
        assert_eq!(samples[44], -(i16::MAX / 4));
        assert_eq!(samples[note_len - 1], 0);
        assert_eq!(samples[second_note], 0);
        assert_eq!(samples[second_note + 2], i16::MAX / 6);
    }
}
