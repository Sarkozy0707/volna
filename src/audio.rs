//! Bounded, direct-voice PCM audio engine. Devices are opened only by `start`.
//! The wire format is 16 kHz, mono, signed 16-bit PCM, 40 ms per packet.
//! This prototype uses linear resampling; it does not provide Opus, AEC or VAD.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender},
};

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME_SAMPLES: usize = 640;
const CAPTURE_FRAMES: usize = 4;
const PLAYBACK_PACKETS: usize = 64;
const MAX_PEERS: usize = 16;
const JITTER_SAMPLES: usize = FRAME_SAMPLES * 4;
const PREBUFFER_SAMPLES: usize = FRAME_SAMPLES * 2;

#[derive(Default)]
struct Flags {
    muted: AtomicBool,
    deafened: AtomicBool,
    capture_epoch: AtomicU64,
    playback_epoch: AtomicU64,
    stream_error: AtomicBool,
}

struct CapturedFrame {
    epoch: u64,
    samples: [i16; FRAME_SAMPLES],
}

struct PlaybackPacket {
    epoch: u64,
    peer: String,
    samples: Vec<i16>,
}

pub struct AudioEngine {
    // Keep streams alive until leaving the voice room drops the engine.
    _input: cpal::Stream,
    _output: cpal::Stream,
    capture: Receiver<CapturedFrame>,
    playback: SyncSender<PlaybackPacket>,
    flags: Arc<Flags>,
}

impl AudioEngine {
    pub fn start() -> Result<Self> {
        let host = cpal::default_host();
        let input = host.default_input_device().context("Микрофон не найден")?;
        let output = host.default_output_device().context("Устройство вывода не найдено")?;
        let input_config = supported_config(&input, true)?;
        let output_config = supported_config(&output, false)?;
        let (capture_tx, capture_rx) = mpsc::sync_channel(CAPTURE_FRAMES);
        let (playback_tx, playback_rx) = mpsc::sync_channel(PLAYBACK_PACKETS);
        let flags = Arc::new(Flags::default());

        let input_stream = match input_config.sample_format() {
            cpal::SampleFormat::F32 => input_stream::<f32>(
                &input, &input_config.into(), capture_tx, flags.clone(),
            )?,
            cpal::SampleFormat::I16 => input_stream::<i16>(
                &input, &input_config.into(), capture_tx, flags.clone(),
            )?,
            cpal::SampleFormat::U16 => input_stream::<u16>(
                &input, &input_config.into(), capture_tx, flags.clone(),
            )?,
            format => bail!("Неподдерживаемый формат микрофона: {format}"),
        };
        let output_stream = match output_config.sample_format() {
            cpal::SampleFormat::F32 => output_stream::<f32>(
                &output, &output_config.into(), playback_rx, flags.clone(),
            )?,
            cpal::SampleFormat::I16 => output_stream::<i16>(
                &output, &output_config.into(), playback_rx, flags.clone(),
            )?,
            cpal::SampleFormat::U16 => output_stream::<u16>(
                &output, &output_config.into(), playback_rx, flags.clone(),
            )?,
            format => bail!("Неподдерживаемый формат вывода: {format}"),
        };
        output_stream.play().context("Не удалось включить вывод звука")?;
        input_stream.play().context("Не удалось включить микрофон")?;
        Ok(Self {
            _input: input_stream,
            _output: output_stream,
            capture: capture_rx,
            playback: playback_tx,
            flags,
        })
    }

    pub fn microphone(&mut self) -> Option<Vec<i16>> {
        let epoch = self.flags.capture_epoch.load(Ordering::Acquire);
        let muted = self.flags.muted.load(Ordering::Acquire);
        // The channel is bounded; draining stale generations cannot loop forever.
        for _ in 0..CAPTURE_FRAMES {
            let Ok(frame) = self.capture.try_recv() else { break };
            if !muted && frame.epoch == epoch {
                return Some(frame.samples.to_vec());
            }
        }
        None
    }

    pub fn play(&mut self, peer: &str, samples: Vec<i16>) {
        if self.flags.deafened.load(Ordering::Acquire)
            || peer.is_empty()
            || peer.len() > 128
            || samples.len() != FRAME_SAMPLES
        {
            return;
        }
        let _ = self.playback.try_send(PlaybackPacket {
            epoch: self.flags.playback_epoch.load(Ordering::Acquire),
            peer: peer.to_owned(),
            samples,
        });
    }

    pub fn set_muted(&mut self, muted: bool) {
        if self.flags.muted.swap(muted, Ordering::AcqRel) == muted { return; }
        self.flags.capture_epoch.fetch_add(1, Ordering::AcqRel);
        for _ in 0..CAPTURE_FRAMES {
            if self.capture.try_recv().is_err() { break; }
        }
    }

    pub fn set_deafened(&mut self, deafened: bool) {
        if self.flags.deafened.swap(deafened, Ordering::AcqRel) == deafened { return; }
        // Callback-owned buffers are cleared on the next audio callback, and
        // queued packets from previous generations cannot reappear on un-deafen.
        self.flags.playback_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// An asynchronous device error occurred. The UI can offer leave/rejoin.
    pub fn has_stream_error(&self) -> bool {
        self.flags.stream_error.load(Ordering::Acquire)
    }
}

fn accepted_format(format: cpal::SampleFormat) -> bool {
    matches!(format, cpal::SampleFormat::F32 | cpal::SampleFormat::I16 | cpal::SampleFormat::U16)
}

fn supported_config(device: &cpal::Device, input: bool) -> Result<cpal::SupportedStreamConfig> {
    let default = if input { device.default_input_config() } else { device.default_output_config() };
    if let Ok(config) = default {
        if accepted_format(config.sample_format()) && config.channels() > 0 && config.sample_rate().0 > 0 {
            return Ok(config);
        }
    }
    let ranges: Vec<_> = if input {
        device.supported_input_configs().context("Не удалось прочитать форматы микрофона")?.collect()
    } else {
        device.supported_output_configs().context("Не удалось прочитать форматы вывода")?.collect()
    };
    for range in ranges {
        if accepted_format(range.sample_format()) && range.channels() > 0 {
            let min = range.min_sample_rate().0;
            let max = range.max_sample_rate().0;
            if min > 0 && min <= max {
                return Ok(range.with_sample_rate(cpal::SampleRate(48_000_u32.clamp(min, max))));
            }
        }
    }
    bail!("Устройство не поддерживает аудиоформаты f32, i16 или u16")
}

trait AudioSample: cpal::SizedSample + Copy {
    fn mono(self) -> f32;
    fn output(sample: f32) -> Self;
}

impl AudioSample for f32 {
    fn mono(self) -> f32 { if self.is_finite() { self.clamp(-1.0, 1.0) } else { 0.0 } }
    fn output(sample: f32) -> Self { sample.clamp(-1.0, 1.0) }
}
impl AudioSample for i16 {
    fn mono(self) -> f32 { f32::from(self) / 32_768.0 }
    fn output(sample: f32) -> Self { (sample.clamp(-1.0, 1.0) * 32_768.0).clamp(-32_768.0, 32_767.0) as i16 }
}
impl AudioSample for u16 {
    fn mono(self) -> f32 { (f32::from(self) - 32_768.0) / 32_768.0 }
    fn output(sample: f32) -> Self { (sample.clamp(-1.0, 1.0) * 32_768.0 + 32_768.0).clamp(0.0, 65_535.0) as u16 }
}

/// Streaming linear interpolation; phase is bounded and crosses callback edges.
struct CaptureResampler {
    step: f64,
    phase: f64,
    previous: Option<f32>,
}

impl CaptureResampler {
    fn new(input_rate: u32) -> Self {
        Self { step: f64::from(input_rate) / f64::from(SAMPLE_RATE), phase: 0.0, previous: None }
    }

    fn reset(&mut self) {
        self.phase = 0.0;
        self.previous = None;
    }

    fn sample(&mut self, current: f32, mut emit: impl FnMut(f32)) {
        let Some(previous) = self.previous else {
            self.previous = Some(current);
            self.phase = self.step;
            emit(current);
            return;
        };
        self.phase -= 1.0;
        while self.phase <= 0.0 {
            let fraction = (self.phase + 1.0).clamp(0.0, 1.0) as f32;
            emit(previous + (current - previous) * fraction);
            self.phase += self.step;
        }
        self.previous = Some(current);
    }
}

fn input_stream<T: AudioSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    sender: SyncSender<CapturedFrame>,
    flags: Arc<Flags>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let mut resampler = CaptureResampler::new(config.sample_rate.0);
    let mut frame = [0_i16; FRAME_SAMPLES];
    let mut used = 0;
    let mut epoch = flags.capture_epoch.load(Ordering::Acquire);
    let errors = flags.clone();
    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let current_epoch = flags.capture_epoch.load(Ordering::Acquire);
            if current_epoch != epoch || flags.muted.load(Ordering::Acquire) {
                epoch = current_epoch;
                used = 0;
                resampler.reset();
            }
            if flags.muted.load(Ordering::Acquire) { return; }
            for input_frame in data.chunks_exact(channels) {
                let mono = input_frame.iter().map(|sample| sample.mono()).sum::<f32>() / channels as f32;
                resampler.sample(mono, |sample| {
                    frame[used] = <i16 as AudioSample>::output(sample);
                    used += 1;
                    if used == FRAME_SAMPLES {
                        let _ = sender.try_send(CapturedFrame { epoch, samples: frame });
                        used = 0;
                    }
                });
            }
        },
        move |_| { errors.stream_error.store(true, Ordering::Release); },
        None,
    ).context("Не удалось открыть микрофон")
}

struct PeerBuffer {
    peer: Option<String>,
    samples: [i16; JITTER_SAMPLES],
    read: usize,
    len: usize,
    primed: bool,
}

impl PeerBuffer {
    fn new() -> Self {
        Self { peer: None, samples: [0; JITTER_SAMPLES], read: 0, len: 0, primed: false }
    }

    fn clear(&mut self) {
        self.peer = None;
        self.read = 0;
        self.len = 0;
        self.primed = false;
    }

    fn append(&mut self, samples: &[i16]) {
        // Discard oldest audio on overflow; never grow the jitter buffer.
        for &sample in samples {
            if self.len == JITTER_SAMPLES {
                self.read = (self.read + 1) % JITTER_SAMPLES;
                self.len -= 1;
            }
            self.samples[(self.read + self.len) % JITTER_SAMPLES] = sample;
            self.len += 1;
        }
        if self.len >= PREBUFFER_SAMPLES { self.primed = true; }
    }

    fn sample(&mut self) -> Option<f32> {
        if !self.primed { return None; }
        if self.len == 0 {
            self.primed = false;
            return None;
        }
        let sample = self.samples[self.read];
        self.read = (self.read + 1) % JITTER_SAMPLES;
        self.len -= 1;
        Some(sample.mono())
    }
}

struct Mixer {
    peers: [PeerBuffer; MAX_PEERS],
}

impl Mixer {
    fn new() -> Self { Self { peers: std::array::from_fn(|_| PeerBuffer::new()) } }

    fn clear(&mut self) {
        for peer in &mut self.peers { peer.clear(); }
    }

    fn push(&mut self, packet: PlaybackPacket) {
        let slot = self.peers.iter().position(|buffer| buffer.peer.as_deref() == Some(packet.peer.as_str()))
            .or_else(|| self.peers.iter().position(|buffer| buffer.len == 0))
            // A speaker disappearing before the prebuffer fills must not reserve
            // a slot forever. Prefer evicting an unprimed partial speaker.
            .or_else(|| self.peers.iter().position(|buffer| !buffer.primed));
        if let Some(slot) = slot {
            let buffer = &mut self.peers[slot];
            if buffer.peer.as_deref() != Some(packet.peer.as_str()) {
                buffer.clear();
                buffer.peer = Some(packet.peer);
            }
            buffer.append(&packet.samples);
        }
    }

    fn sample(&mut self) -> f32 {
        let mut sum = 0.0_f32;
        for peer in &mut self.peers {
            if let Some(sample) = peer.sample() { sum += sample; }
        }
        sum.clamp(-1.0, 1.0)
    }
}

fn output_stream<T: AudioSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    receiver: Receiver<PlaybackPacket>,
    flags: Arc<Flags>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let step = f64::from(SAMPLE_RATE) / f64::from(config.sample_rate.0);
    let mut mixer = Mixer::new();
    let mut phase = 0.0_f64;
    let mut previous = 0.0_f32;
    let mut next = 0.0_f32;
    let mut epoch = flags.playback_epoch.load(Ordering::Acquire);
    let errors = flags.clone();
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let current_epoch = flags.playback_epoch.load(Ordering::Acquire);
            let deafened = flags.deafened.load(Ordering::Acquire);
            if epoch != current_epoch || deafened {
                epoch = current_epoch;
                mixer.clear();
                phase = 0.0;
                previous = 0.0;
                next = 0.0;
            }
            // Bound work even if the network is actively producing packets.
            for _ in 0..PLAYBACK_PACKETS {
                let Ok(packet) = receiver.try_recv() else { break };
                if !deafened && packet.epoch == epoch { mixer.push(packet); }
            }
            for output_frame in data.chunks_mut(channels) {
                let mono = if deafened { 0.0 } else { previous + (next - previous) * phase as f32 };
                for sample in output_frame { *sample = T::output(mono); }
                if !deafened {
                    phase += step;
                    while phase >= 1.0 {
                        previous = next;
                        next = mixer.sample();
                        phase -= 1.0;
                    }
                }
            }
        },
        move |_| { errors.stream_error.store(true, Ordering::Release); },
        None,
    ).context("Не удалось открыть вывод звука")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_resampling_preserves_time_across_chunks() {
        let mut resampler = CaptureResampler::new(48_000);
        let mut output = Vec::new();
        for chunk in [0..5, 5..10] {
            for sample in chunk { resampler.sample(sample as f32, |x| output.push(x)); }
        }
        assert_eq!(output, [0.0, 3.0, 6.0, 9.0]);
    }

    #[test]
    fn capture_reset_does_not_interpolate_old_microphone_audio() {
        let mut resampler = CaptureResampler::new(48_000);
        resampler.sample(1.0, |_| {});
        resampler.sample(1.0, |_| {});
        resampler.reset();
        let mut output = Vec::new();
        resampler.sample(-1.0, |x| output.push(x));
        assert_eq!(output, [-1.0]);
    }

    #[test]
    fn jitter_is_bounded_and_discards_oldest_samples() {
        let mut buffer = PeerBuffer::new();
        buffer.append(&vec![1; JITTER_SAMPLES]);
        buffer.append(&vec![2; FRAME_SAMPLES]);
        assert_eq!(buffer.len, JITTER_SAMPLES);
        for _ in 0..JITTER_SAMPLES - FRAME_SAMPLES { assert_eq!(buffer.sample(), Some(1.0 / 32_768.0)); }
        for _ in 0..FRAME_SAMPLES { assert_eq!(buffer.sample(), Some(2.0 / 32_768.0)); }
        assert_eq!(buffer.sample(), None);
    }

    #[test]
    fn jitter_waits_for_two_packets_after_underrun() {
        let mut buffer = PeerBuffer::new();
        buffer.append(&vec![1; FRAME_SAMPLES]);
        assert_eq!(buffer.sample(), None);
        buffer.append(&vec![1; FRAME_SAMPLES]);
        for _ in 0..FRAME_SAMPLES * 2 { assert!(buffer.sample().is_some()); }
        assert_eq!(buffer.sample(), None);
        buffer.append(&vec![1; FRAME_SAMPLES]);
        assert_eq!(buffer.sample(), None);
    }

    #[test]
    fn mixed_speakers_and_unsigned_silence_are_clamped() {
        let mut mixer = Mixer::new();
        for peer in ["alice", "bob"] {
            mixer.push(PlaybackPacket { epoch: 0, peer: peer.into(), samples: vec![i16::MAX; PREBUFFER_SAMPLES] });
        }
        assert_eq!(mixer.sample(), 1.0);
        assert_eq!(<u16 as AudioSample>::output(0.0), 32_768);
        assert_eq!(<i16 as AudioSample>::output(1.0), i16::MAX);
    }

    #[test]
    fn abandoned_partial_speakers_do_not_exhaust_mixer_slots() {
        let mut mixer = Mixer::new();
        for id in 0..MAX_PEERS {
            mixer.push(PlaybackPacket { epoch:0,peer:format!("gone-{id}"),samples:vec![0;FRAME_SAMPLES] });
        }
        for _ in 0..2 { mixer.push(PlaybackPacket { epoch:0,peer:"active".into(),samples:vec![123;FRAME_SAMPLES] }); }
        assert_eq!(mixer.sample(),123.0/32_768.0);
    }
}
