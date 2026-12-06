//! Explicit, local-only audio diagnostics. No room, network, recording or echo.
//! `new`/`poll` never enumerate or open devices. Each explicit start owns one
//! worker and one stream; its monotonic deadline works without GUI polling.
//! Call `stop` when Settings closes. Drop also cancels and joins both workers.
//! Driver setup/destruction can block; the deadlines are not a hard real-time
//! guarantee against a hung OS/audio driver. This module has no forced kill.

use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, SyncSender}},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MIC_LIMIT: Duration = Duration::from_secs(10);
const TONE_LIMIT: Duration = Duration::from_secs(2);
const START_LIMIT: Duration = Duration::from_secs(3);
const STOP_CHECK: Duration = Duration::from_millis(25);
const MAX_METER_SAMPLES: usize = 16_384;
const TONE_AMPLITUDE: f32 = 0.10;

#[derive(Clone, Debug)]
pub struct CheckView {
    pub status: String,
    pub mic_running: bool,
    pub tone_running: bool,
    /// Current interleaved-input RMS/peak, normalized to 0..=1; zero when idle.
    pub rms: f32,
    pub peak: f32,
    /// Diagnostic summary only; no input samples are retained.
    pub maximum_peak: f32,
    pub input_samples: u64,
    pub mic_remaining_ms: u64,
    pub tone_remaining_ms: u64,
    pub input_name: Option<String>,
    pub output_name: Option<String>,
    pub mic_error: Option<String>,
    pub tone_error: Option<String>,
}

impl Default for CheckView {
    fn default() -> Self {
        Self { status: "Устройства не проверяются".into(), mic_running: false, tone_running: false,
            rms: 0.0, peak: 0.0, maximum_peak: 0.0, input_samples: 0,
            mic_remaining_ms: 0, tone_remaining_ms: 0, input_name: None, output_name: None,
            mic_error: None, tone_error: None }
    }
}

#[derive(Default)]
pub struct AudioCheck { mic: Option<Run>, tone: Option<Run>, view: CheckView }

impl AudioCheck {
    pub fn new() -> Self { Self::default() }

    /// Opens only the default input device, for at most ten seconds of capture.
    pub fn start_microphone(&mut self) -> Result<()> {
        self.mic.take(); // Cancels/joins any previous input check before restart.
        self.view.mic_error = None; self.view.input_name = None;
        self.view.rms = 0.0; self.view.peak = 0.0;
        self.view.maximum_peak = 0.0; self.view.input_samples = 0;
        self.view.mic_running = false; self.view.mic_remaining_ms = 0;
        match Run::start(Kind::Microphone) {
            Ok((run, name)) => { self.view.mic_running = run.shared.active.load(Ordering::Acquire); self.view.mic_remaining_ms = run.remaining_ms(); self.mic = Some(run); self.view.input_name = Some(name); self.view.status = "Говорите: проверяем уровень микрофона, до 10 секунд".into(); Ok(()) }
            Err(error) => { self.view.mic_error = Some(clean(&format!("{error:#}"), 512)); self.view.status = "Микрофон не удалось включить".into(); Err(error) }
        }
    }

    /// Opens only the default output. A quiet 440 Hz tone has a two-second cap.
    /// Success means the stream started, not that a person heard the tone.
    pub fn start_tone(&mut self) -> Result<()> {
        self.tone.take();
        self.view.tone_error = None; self.view.output_name = None;
        self.view.tone_running = false; self.view.tone_remaining_ms = 0;
        match Run::start(Kind::Tone) {
            Ok((run, name)) => { self.view.tone_running = run.shared.active.load(Ordering::Acquire); self.view.tone_remaining_ms = run.remaining_ms(); self.tone = Some(run); self.view.output_name = Some(name); self.view.status = "Тестовый сигнал: 2 секунды. Проверьте громкость Windows".into(); Ok(()) }
            Err(error) => { self.view.tone_error = Some(clean(&format!("{error:#}"), 512)); self.view.status = "Вывод звука не удалось включить".into(); Err(error) }
        }
    }

    pub fn poll(&mut self) -> CheckView {
        if let Some(run) = &self.mic {
            let level = *run.shared.level.lock().unwrap_or_else(|e| e.into_inner());
            self.view.rms = level.rms; self.view.peak = level.peak;
            self.view.maximum_peak = level.maximum_peak; self.view.input_samples = level.samples;
            self.view.mic_running = run.shared.active.load(Ordering::Acquire);
            self.view.mic_remaining_ms = run.remaining_ms();
        }
        if let Some(run) = &self.tone {
            self.view.tone_running = run.shared.active.load(Ordering::Acquire);
            self.view.tone_remaining_ms = run.remaining_ms();
        }
        if self.mic.as_ref().is_some_and(|r| r.shared.finished.load(Ordering::Acquire)) {
            let run = self.mic.take().expect("checked input run");
            let outcome = run.outcome(); drop(run);
            self.view.mic_running = false; self.view.mic_remaining_ms = 0;
            self.view.rms = 0.0; self.view.peak = 0.0;
            self.view.status = match outcome {
                Outcome::Failed(message) => { self.view.mic_error = Some(message); "Проверка микрофона остановлена из-за ошибки".into() }
                Outcome::Completed => "Проверка микрофона завершена. Запись не сохранялась".into(),
                Outcome::Stopped => "Проверка микрофона остановлена".into(),
            };
        }
        if self.tone.as_ref().is_some_and(|r| r.shared.finished.load(Ordering::Acquire)) {
            let run = self.tone.take().expect("checked output run");
            let outcome = run.outcome(); drop(run);
            self.view.tone_running = false; self.view.tone_remaining_ms = 0;
            self.view.status = match outcome {
                Outcome::Failed(message) => { self.view.tone_error = Some(message); "Тестовый сигнал остановлен из-за ошибки".into() }
                Outcome::Completed => "Сигнал завершён. Если его не было слышно, проверьте устройство вывода Windows".into(),
                Outcome::Stopped => "Тестовый сигнал остановлен".into(),
            };
        }
        if self.view.mic_running && self.view.tone_running { self.view.status = "Проверяем микрофон и вывод; запись не сохраняется".into(); }
        else if self.view.mic_running { self.view.status = "Говорите: проверяем уровень микрофона, до 10 секунд".into(); }
        else if self.view.tone_running { self.view.status = "Тестовый сигнал: 2 секунды".into(); }
        self.view.clone()
    }

    pub fn stop(&mut self) {
        self.mic.take(); self.tone.take();
        self.view.mic_running = false; self.view.tone_running = false;
        self.view.mic_remaining_ms = 0; self.view.tone_remaining_ms = 0;
        self.view.rms = 0.0; self.view.peak = 0.0;
        self.view.status = "Проверка остановлена. Устройства освобождены".into();
    }
}

impl Drop for AudioCheck { fn drop(&mut self) { self.stop(); } }

#[derive(Clone, Copy)]
enum Kind { Microphone, Tone }
impl Kind {
    fn limit(self) -> Duration { match self { Self::Microphone => MIC_LIMIT, Self::Tone => TONE_LIMIT } }
    fn thread_name(self) -> &'static str { match self { Self::Microphone => "volna-input-check", Self::Tone => "volna-output-check" } }
}

#[derive(Clone, Copy, Default)]
struct Level { rms: f32, peak: f32, maximum_peak: f32, samples: u64 }
#[derive(Clone)]
enum Outcome { Completed, Stopped, Failed(String) }
#[derive(Default)]
struct Shared {
    active: AtomicBool, finished: AtomicBool, cancelled: AtomicBool, stream_error: AtomicBool,
    deadline: OnceLock<Instant>, level: Mutex<Level>, outcome: Mutex<Option<Outcome>>,
}
impl Shared {
    fn complete(&self, outcome: Outcome) {
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        self.active.store(false, Ordering::Release);
        self.finished.store(true, Ordering::Release);
    }
    fn may_process(&self, now: Instant) -> bool {
        !self.cancelled.load(Ordering::Acquire)
            && self.deadline.get().is_some_and(|deadline| now < *deadline)
    }
}

struct Run { shared: Arc<Shared>, stop: SyncSender<()>, worker: Option<JoinHandle<()>> }
impl Run {
    fn start(kind: Kind) -> Result<(Self, String)> {
        let shared = Arc::new(Shared::default());
        let (stop, stop_rx) = mpsc::sync_channel(1);
        let (ready, ready_rx) = mpsc::sync_channel(1);
        let state = shared.clone();
        let worker = thread::Builder::new().name(kind.thread_name().into()).spawn(move || {
            struct FinishGuard(Arc<Shared>);
            impl Drop for FinishGuard {
                fn drop(&mut self) { if !self.0.finished.load(Ordering::Acquire) { self.0.complete(Outcome::Failed("Проверка звука аварийно завершилась".into())); } }
            }
            let _guard = FinishGuard(state.clone());
            if let Err(error) = run_device(kind, &state, &stop_rx, &ready) {
                let message = clean(&format!("{error:#}"), 512);
                let _ = ready.try_send(Err(message.clone()));
                state.complete(Outcome::Failed(message));
            }
        }).context("Не удалось запустить локальную проверку звука")?;
        let run = Self { shared, stop, worker: Some(worker) };
        match ready_rx.recv_timeout(START_LIMIT) {
            Ok(Ok(name)) => Ok((run, name)),
            Ok(Err(message)) => bail!(message),
            Err(_) => bail!("Устройство не подготовилось вовремя. Проверка отменена"),
        } // On error, Run::drop cancels and joins; no detached capture worker.
    }
    fn remaining_ms(&self) -> u64 {
        self.shared.deadline.get().map_or(0, |deadline| deadline.saturating_duration_since(Instant::now()).as_millis().min(u128::from(u64::MAX)) as u64)
    }
    fn outcome(&self) -> Outcome {
        self.shared.outcome.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| Outcome::Failed("Проверка завершилась без результата".into()))
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::Release);
        let _ = self.stop.try_send(());
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

fn run_device(kind: Kind, shared: &Arc<Shared>, stop: &Receiver<()>, ready: &SyncSender<std::result::Result<String, String>>) -> Result<()> {
    let host = cpal::default_host();
    // Output test must never access the default input, and vice versa.
    let input = matches!(kind, Kind::Microphone);
    let device = if input { host.default_input_device().context("Микрофон Windows не найден")? }
        else { host.default_output_device().context("Устройство вывода Windows не найдено")? };
    let name = clean(&device.name().unwrap_or_else(|_| if input { "Микрофон Windows".into() } else { "Вывод Windows".into() }), 160);
    let supported = supported_config(&device, input)?;
    let config: cpal::StreamConfig = supported.clone().into();
    let stream = match (input, supported.sample_format()) {
        (true, cpal::SampleFormat::F32) => input_stream::<f32>(&device, &config, shared.clone())?,
        (true, cpal::SampleFormat::I16) => input_stream::<i16>(&device, &config, shared.clone())?,
        (true, cpal::SampleFormat::U16) => input_stream::<u16>(&device, &config, shared.clone())?,
        (false, cpal::SampleFormat::F32) => output_stream::<f32>(&device, &config, shared.clone())?,
        (false, cpal::SampleFormat::I16) => output_stream::<i16>(&device, &config, shared.clone())?,
        (false, cpal::SampleFormat::U16) => output_stream::<u16>(&device, &config, shared.clone())?,
        _ => bail!("Неподдерживаемый формат аудиоустройства"),
    };
    ensure!(!shared.cancelled.load(Ordering::Acquire), "Проверка отменена до включения устройства");
    let _ = shared.deadline.set(Instant::now() + kind.limit());
    stream.play().context("Не удалось включить аудиоустройство")?;
    shared.active.store(true, Ordering::Release);
    if ready.try_send(Ok(name)).is_err() { drop(stream); shared.complete(Outcome::Stopped); return Ok(()); }
    hold_stream(stream, shared, stop);
    Ok(())
}

fn hold_stream<S>(stream: S, shared: &Shared, stop: &Receiver<()>) {
    let outcome = loop {
        if shared.cancelled.load(Ordering::Acquire) { break Outcome::Stopped; }
        if shared.stream_error.load(Ordering::Acquire) { break Outcome::Failed("Аудиоустройство отключено или недоступно. Запустите проверку заново".into()); }
        let remaining = shared.deadline.get().map_or(Duration::ZERO, |deadline| deadline.saturating_duration_since(Instant::now()));
        if remaining.is_zero() { break Outcome::Completed; }
        match stop.recv_timeout(remaining.min(STOP_CHECK)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break Outcome::Stopped,
            Err(mpsc::RecvTimeoutError::Timeout) => {},
        }
    };
    drop(stream); // RAII release precedes the public finished/idle state.
    shared.complete(outcome);
}

fn accepted(config: &cpal::SupportedStreamConfig) -> bool {
    matches!(config.sample_format(), cpal::SampleFormat::F32 | cpal::SampleFormat::I16 | cpal::SampleFormat::U16)
        && (1..=32).contains(&config.channels()) && (8_000..=384_000).contains(&config.sample_rate().0)
}
fn supported_config(device: &cpal::Device, input: bool) -> Result<cpal::SupportedStreamConfig> {
    if let Ok(config) = if input { device.default_input_config() } else { device.default_output_config() } {
        if accepted(&config) { return Ok(config); }
    }
    let ranges: Vec<_> = if input { device.supported_input_configs().context("Не удалось прочитать форматы микрофона")?.take(64).collect() }
        else { device.supported_output_configs().context("Не удалось прочитать форматы вывода")?.take(64).collect() };
    for range in ranges {
        let min = range.min_sample_rate().0; let max = range.max_sample_rate().0;
        if min > 0 && min <= max {
            let config = range.with_sample_rate(cpal::SampleRate(48_000_u32.clamp(min, max)));
            if accepted(&config) { return Ok(config); }
        }
    }
    bail!("Устройство не поддерживает f32/i16/u16, 8–384 кГц, до 32 каналов")
}

trait CheckSample: cpal::SizedSample + Copy + Send + 'static {
    fn normalized(self) -> f32;
    fn from_level(sample: f32) -> Self;
}
fn finite(sample: f32) -> f32 { if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 } }
impl CheckSample for f32 { fn normalized(self) -> f32 { finite(self) } fn from_level(sample: f32) -> Self { finite(sample) } }
impl CheckSample for i16 {
    fn normalized(self) -> f32 { f32::from(self) / 32_768.0 }
    fn from_level(sample: f32) -> Self { (finite(sample) * 32_768.0).clamp(-32_768.0, 32_767.0) as i16 }
}
impl CheckSample for u16 {
    fn normalized(self) -> f32 { (f32::from(self) - 32_768.0) / 32_768.0 }
    fn from_level(sample: f32) -> Self { (finite(sample) * 32_768.0 + 32_768.0).clamp(0.0, 65_535.0) as u16 }
}
fn measure<T: CheckSample>(data: &[T]) -> Level {
    let count = data.len().min(MAX_METER_SAMPLES);
    if count == 0 { return Level::default(); }
    let mut squares = 0.0_f64; let mut peak = 0.0_f32;
    for sample in data.iter().take(count) { let value = finite(sample.normalized()); squares += f64::from(value) * f64::from(value); peak = peak.max(value.abs()); }
    Level { rms: ((squares / count as f64).sqrt() as f32).clamp(0.0, 1.0), peak, maximum_peak: peak, samples: count as u64 }
}
fn input_stream<T: CheckSample>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream> {
    let errors = shared.clone();
    Ok(device.build_input_stream(config, move |data: &[T], _: &cpal::InputCallbackInfo| {
        if !shared.may_process(Instant::now()) { return; }
        let next = measure(data); // No allocation and no retained sample buffer.
        if let Ok(mut level) = shared.level.try_lock() { *level = Level { maximum_peak: level.maximum_peak.max(next.peak), samples: level.samples.saturating_add(next.samples), ..next }; }
    }, move |_| { errors.stream_error.store(true, Ordering::Release); }, None).context("Не удалось открыть только микрофон")?)
}

struct Tone { phase: f64, step: f64, frame: u64, total: u64, fade: u64 }
impl Tone {
    fn new(rate: u32) -> Self { Self { phase: 0.0, step: std::f64::consts::TAU * 440.0 / f64::from(rate), frame: 0, total: u64::from(rate) * 2, fade: u64::from((rate / 200).max(1)) } }
    fn next(&mut self) -> f32 {
        if self.frame >= self.total { return 0.0; }
        let envelope = (self.frame.min(self.total - self.frame - 1) as f32 / self.fade as f32).min(1.0);
        let sample = self.phase.sin() as f32 * TONE_AMPLITUDE * envelope;
        self.phase = (self.phase + self.step) % std::f64::consts::TAU; self.frame += 1;
        finite(sample)
    }
}
fn output_stream<T: CheckSample>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels); let mut tone = Tone::new(config.sample_rate.0); let errors = shared.clone();
    Ok(device.build_output_stream(config, move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
        let active = shared.may_process(Instant::now());
        for frame in data.chunks_mut(channels) { let sample = if active { tone.next() } else { 0.0 }; for output in frame { *output = T::from_level(sample); } }
    }, move |_| { errors.stream_error.store(true, Ordering::Release); }, None).context("Не удалось открыть только вывод звука")?)
}
fn clean(value: &str, max: usize) -> String { value.chars().filter(|ch| !ch.is_control()).take(max).collect() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_creation_poll_stop_never_starts_workers() {
        let mut check = AudioCheck::new(); let view = check.poll();
        assert!(check.mic.is_none() && check.tone.is_none());
        assert!(!view.mic_running && !view.tone_running);
        assert!(view.input_name.is_none() && view.output_name.is_none());
        check.stop(); assert_eq!(check.poll().rms, 0.0);
    }
    #[test]
    fn levels_are_rms_peak_finite_clamped_and_work_bounded() {
        let level = measure(&[0.5_f32, -0.5]); assert!((level.rms - 0.5).abs() < 1e-6); assert_eq!(level.peak, 0.5);
        let level = measure(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0, -2.0]);
        assert!((level.rms - (0.4_f32).sqrt()).abs() < 1e-6 && level.peak == 1.0);
        let mut data = vec![0.0_f32; MAX_METER_SAMPLES + 100]; data[MAX_METER_SAMPLES] = 1.0;
        assert_eq!(measure(&data).samples, MAX_METER_SAMPLES as u64); assert_eq!(measure(&data).peak, 0.0);
        assert_eq!(measure::<f32>(&[]).rms, 0.0);
    }
    #[test]
    fn tone_is_quiet_faded_and_silent_after_two_seconds_of_frames() {
        let mut tone = Tone::new(8_000); let mut energy = 0.0_f64;
        assert_eq!(tone.next(), 0.0);
        for _ in 1..16_000 { let value = tone.next(); assert!(value.is_finite() && value.abs() <= TONE_AMPLITUDE); energy += f64::from(value * value); }
        assert!(energy > 1.0); for _ in 0..100 { assert_eq!(tone.next(), 0.0); }
        assert_eq!(<u16 as CheckSample>::from_level(0.0), 32_768);
    }
    struct Probe(Arc<AtomicBool>);
    impl Drop for Probe { fn drop(&mut self) { self.0.store(true, Ordering::Release); } }
    #[test]
    fn deadline_releases_resource_without_any_ui_poll() {
        let shared = Shared::default(); let dropped = Arc::new(AtomicBool::new(false));
        shared.active.store(true, Ordering::Release); let _ = shared.deadline.set(Instant::now());
        let (_tx, rx) = mpsc::sync_channel(1); hold_stream(Probe(dropped.clone()), &shared, &rx);
        assert!(dropped.load(Ordering::Acquire) && shared.finished.load(Ordering::Acquire));
        assert!(!shared.active.load(Ordering::Acquire));
        assert!(matches!(shared.outcome.lock().unwrap().as_ref(), Some(Outcome::Completed)));
    }
    #[test]
    fn stop_releases_resource_and_device_error_is_not_a_success() {
        let shared = Shared::default(); let dropped = Arc::new(AtomicBool::new(false));
        let _ = shared.deadline.set(Instant::now() + MIC_LIMIT); let (tx, rx) = mpsc::sync_channel(1); tx.try_send(()).unwrap();
        hold_stream(Probe(dropped.clone()), &shared, &rx); assert!(dropped.load(Ordering::Acquire));
        assert!(matches!(shared.outcome.lock().unwrap().as_ref(), Some(Outcome::Stopped)));
        let shared = Shared::default(); shared.stream_error.store(true, Ordering::Release);
        let (_tx, rx) = mpsc::sync_channel(1); hold_stream(Probe(dropped), &shared, &rx);
        assert!(matches!(shared.outcome.lock().unwrap().as_ref(), Some(Outcome::Failed(_))));
    }
}
