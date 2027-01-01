//! Voice input: records the microphone and turns speech into text on this computer. It uses the
//! same Whisper model as the Hark app, which is downloaded only when the user asks for it.

use crate::{Reply, blocking};
use cpal::{
    FromSample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{Emitter, State};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

const FILE: &str = "models/ggml-small-q5_1.bin";
const BYTES: u64 = 190_085_487;
const SHA256: &str = "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb";
const SOURCE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small-q5_1.bin";

/// What Whisper listens to.
const RATE: usize = 16_000;
const MAX_SECONDS: usize = 600;
/// The loaded model takes about half a gigabyte, so it does not stay for long.
const IDLE: Duration = Duration::from_secs(20);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Voice {
    /// Levity's own copy, then the one of Hark, which is the same file.
    models: Vec<PathBuf>,
    download: Mutex<Download>,
    recording: Mutex<Option<Recording>>,
    recordings: AtomicU64,
    engine: Arc<Engine>,
}

#[derive(Default)]
struct Download {
    running: Option<CancellationToken>,
    percent: u64,
    problem: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Status {
    installed: bool,
    /// Set while the model is downloading.
    percent: Option<u64>,
    problem: Option<String>,
}

impl Voice {
    #[cfg(all(target_os = "macos", feature = "memory-probe"))]
    pub fn in_use(&self) -> bool {
        self.recording.try_lock().map_or(true, |r| r.is_some())
            || self.engine.context.try_lock().map_or(true, |c| c.is_some())
    }

    pub fn new(data_dir: &Path) -> Self {
        let mut models = vec![data_dir.join(FILE)];
        if cfg!(target_os = "macos")
            && let Some(home) = std::env::var_os("HOME")
        {
            let hark = Path::new(&home).join("Library/Application Support/Hark");
            models.push(hark.join(FILE));
        }
        Self {
            models,
            download: Mutex::default(),
            recording: Mutex::default(),
            recordings: AtomicU64::new(0),
            engine: Arc::default(),
        }
    }

    fn model(&self) -> Option<&PathBuf> {
        self.models
            .iter()
            .find(|path| path.metadata().is_ok_and(|m| m.len() == BYTES))
    }

    fn status(&self) -> Status {
        let download = lock(&self.download);
        Status {
            installed: self.model().is_some(),
            percent: download.running.as_ref().map(|_| download.percent),
            problem: download.problem.clone(),
        }
    }

    /// Lets go of the microphone, for a window that is gone.
    pub fn window_closed(&self, window: &str) {
        lock(&self.recording).take_if(|r| r.window == window);
    }

    /// Metal aborts the process when it exits with a model still loaded.
    pub fn shutdown(&self) {
        lock(&self.recording).take();
        lock(&self.engine.context).take();
    }
}

#[tauri::command]
pub fn voice_status(voice: State<'_, Voice>) -> Status {
    voice.status()
}

/// Starts the download. How it goes is told with `voice-status` events.
#[tauri::command]
pub fn voice_download(app: tauri::AppHandle, voice: State<'_, Voice>) {
    let cancel = CancellationToken::new();
    {
        let mut download = lock(&voice.download);
        if download.running.is_some() || voice.model().is_some() {
            return;
        }
        *download = Download {
            running: Some(cancel.clone()),
            ..Default::default()
        };
    }
    let _ = app.emit("voice-status", voice.status());
    tauri::async_runtime::spawn(async move {
        use tauri::Manager;
        let voice = app.state::<Voice>();
        let progress = |received: u64| {
            let percent = (received * 100 / BYTES).min(100);
            if std::mem::replace(&mut lock(&voice.download).percent, percent) != percent {
                let _ = app.emit("voice-status", voice.status());
            }
        };
        let done = tokio::select! {
            done = fetch(SOURCE, SHA256, &voice.models[0], progress) => done,
            _ = cancel.cancelled() => Ok(()),
        };
        // Also after cancelling, which stops the download anywhere.
        let _ = tokio::fs::remove_file(part(&voice.models[0])).await;
        *lock(&voice.download) = Download {
            problem: done.err(),
            ..Default::default()
        };
        let _ = app.emit("voice-status", voice.status());
    });
}

#[tauri::command]
pub fn voice_download_cancel(voice: State<'_, Voice>) {
    if let Some(cancel) = &lock(&voice.download).running {
        cancel.cancel();
    }
}

fn part(file: &Path) -> PathBuf {
    file.with_extension("part")
}

/// Downloads `url` to `file`, which only appears once it is complete and has the right checksum.
async fn fetch(url: &str, sha256: &str, file: &Path, progress: impl Fn(u64)) -> Reply<()> {
    let offline = |e: reqwest::Error| format!("The download stopped: {}", e.without_url());
    let disk = |e: std::io::Error| format!("The model cannot be saved: {e}");
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(offline)?;
    let response = client.get(url).send().await.map_err(offline)?;
    let mut response = response.error_for_status().map_err(offline)?;
    if let Some(folder) = file.parent() {
        tokio::fs::create_dir_all(folder).await.map_err(disk)?;
    }
    let mut out = tokio::fs::File::create(part(file)).await.map_err(disk)?;
    let (mut hash, mut received) = (Sha256::new(), 0);
    while let Some(chunk) = response.chunk().await.map_err(offline)? {
        hash.update(&chunk);
        out.write_all(&chunk).await.map_err(disk)?;
        received += chunk.len() as u64;
        progress(received);
    }
    out.sync_all().await.map_err(disk)?;
    if format!("{:x}", hash.finalize()) != sha256 {
        return Err("The download is damaged. Try again.".into());
    }
    tokio::fs::rename(part(file), file).await.map_err(disk)
}

struct Recording {
    id: u64,
    window: String,
    rate: usize,
    heard: Arc<Mutex<Heard>>,
    /// Recording ends when this is dropped.
    _stream: cpal::Stream,
}

#[derive(Default)]
struct Heard {
    samples: Vec<f32>,
    problem: Option<String>,
}

/// Starts to record and returns the number of the recording. An earlier one is thrown away.
#[tauri::command]
pub async fn voice_start(window: tauri::Window, app: tauri::AppHandle) -> Reply<u64> {
    blocking(move || {
        use tauri::Manager;
        let voice = app.state::<Voice>();
        let model = voice.model().ok_or("Download the voice model first.")?;
        #[cfg(target_os = "macos")]
        mac::ask_permission()?;
        lock(&voice.recording).take();
        let id = voice.recordings.fetch_add(1, Ordering::Relaxed) + 1;
        let recording = record(id, window.label().to_owned())?;
        *lock(&voice.engine.microphone) = Arc::downgrade(&recording.heard);
        *lock(&voice.recording) = Some(recording);
        // Load the model while the user is speaking.
        let (engine, model) = (voice.engine.clone(), model.clone());
        std::thread::spawn(move || {
            let _ = engine.with(&model, |_| Ok(()));
            engine.unload_later();
        });
        Ok(id)
    })
    .await
}

/// How loud it is right now, from 0 to 1. Fails when the microphone is gone.
#[tauri::command]
pub fn voice_level(voice: State<'_, Voice>, id: u64) -> Reply<f32> {
    let recording = lock(&voice.recording);
    let recording = recording
        .as_ref()
        .filter(|r| r.id == id)
        .ok_or("The recording was stopped by another one.")?;
    let heard = lock(&recording.heard);
    if let Some(problem) = &heard.problem {
        return Err(problem.clone());
    }
    let latest = heard.samples.len().saturating_sub(recording.rate / 10);
    Ok(((decibels(&heard.samples[latest..]) + 60.0) / 50.0).clamp(0.0, 1.0))
}

#[derive(Serialize)]
pub struct Phrase {
    text: String,
    end: usize,
    complete: bool,
}

/// Prefer a pause between words. Bound the work even for uninterrupted speech.
fn phrase_end(samples: &[f32], rate: usize) -> Option<usize> {
    let frame = rate / 20;
    let mut quiet = 0;
    let mut softest = (f32::INFINITY, 0);
    for (i, chunk) in samples.chunks_exact(frame).enumerate() {
        let level = decibels(chunk);
        quiet = if level < -48.0 { quiet + 1 } else { 0 };
        let end = (i + 1) * frame;
        if end >= rate && quiet >= 8 {
            return Some(end);
        }
        if end >= 7 * rate && level < softest.0 {
            softest = (level, end - frame / 2);
        }
        if end >= 9 * rate {
            return Some(softest.1);
        }
    }
    None
}

// Only the caller advances the offset. A preview that races Stop or an edit can
// safely be ignored without consuming any of the next phrase.
#[tauri::command]
pub async fn voice_transcribe(
    app: tauri::AppHandle,
    id: u64,
    offset: usize,
    finish: bool,
) -> Reply<Phrase> {
    blocking(move || {
        use tauri::Manager;
        let voice = app.state::<Voice>();
        let (mut samples, rate, silent) = {
            let mut active = lock(&voice.recording);
            let recording = active
                .as_ref()
                .filter(|r| r.id == id)
                .ok_or("The recording was stopped by another one.")?;
            let rate = recording.rate;
            let (samples, silent) = {
                let heard = lock(&recording.heard);
                let tail = heard.samples.get(offset..).ok_or("Invalid audio offset.")?;
                if finish {
                    (tail.to_vec(), heard.samples.iter().all(|s| *s == 0.0))
                } else {
                    (tail[..tail.len().min(9 * rate)].to_vec(), false)
                }
            };
            if finish {
                active.take();
            }
            (samples, rate, silent)
        };
        if silent {
            return Err("The microphone is silent. Check the input in your sound settings.".into());
        }
        let boundary = if finish {
            None
        } else {
            phrase_end(&samples, rate)
        };
        if let Some(end) = boundary {
            samples.truncate(end);
        }
        let audio = resample(&samples, rate);
        let text = if has_speech(&audio) {
            let model = voice.model().ok_or("Download the voice model first.")?;
            let result = voice
                .engine
                .with(model, |context| transcribe(context, audio));
            voice.engine.clone().unload_later();
            result?
        } else {
            String::new()
        };
        Ok(Phrase {
            text,
            end: offset + samples.len(),
            complete: finish || boundary.is_some(),
        })
    })
    .await
}

#[tauri::command]
pub fn voice_cancel(voice: State<'_, Voice>, id: u64) {
    lock(&voice.recording).take_if(|r| r.id == id);
}

fn microphone() -> Reply<cpal::Device> {
    let host = cpal::default_host();
    #[cfg(target_os = "macos")]
    if mac::prefers_built_in()
        && let Ok(mut devices) = host.input_devices()
        && let Some(built_in) =
            devices.find(|d| d.id().is_ok_and(|id| id.id() == "BuiltInMicrophoneDevice"))
    {
        return Ok(built_in);
    }
    host.default_input_device()
        .ok_or_else(|| "No microphone was found.".into())
}

fn record(id: u64, window: String) -> Reply<Recording> {
    let problem = |e: cpal::Error| format!("The microphone cannot be used: {e}");
    let device = microphone()?;
    let config = device.default_input_config().map_err(problem)?;
    let heard = Arc::new(Mutex::new(Heard::default()));
    let stream = match config.sample_format() {
        SampleFormat::F32 => listen::<f32>(&device, config.into(), &heard),
        SampleFormat::I16 => listen::<i16>(&device, config.into(), &heard),
        SampleFormat::I32 => listen::<i32>(&device, config.into(), &heard),
        SampleFormat::U8 => listen::<u8>(&device, config.into(), &heard),
        other => return Err(format!("The microphone uses an unknown format: {other}")),
    }
    .map_err(problem)?;
    stream.play().map_err(problem)?;
    Ok(Recording {
        id,
        window,
        rate: config.sample_rate() as usize,
        heard,
        _stream: stream,
    })
}

fn listen<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    heard: &Arc<Mutex<Heard>>,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let limit = config.sample_rate as usize * MAX_SECONDS;
    let (heard, failed) = (heard.clone(), heard.clone());
    device.build_input_stream(
        config,
        move |data: &[T], _: &_| {
            let samples = &mut lock(&heard).samples;
            if samples.len() < limit {
                samples.extend(data.chunks_exact(channels).map(|frame| {
                    let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                    sum / channels as f32
                }));
            }
        },
        move |e| {
            use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
            // Recording goes on after these.
            if !matches!(e.kind(), DeviceChanged | RealtimeDenied | Xrun) {
                lock(&failed).problem = Some(format!("The microphone stopped: {e}"));
            }
        },
        None,
    )
}

/// Changes the sample rate to 16 kHz. Leaves out what the new rate cannot hold, which would
/// otherwise come back as noise.
fn resample(input: &[f32], rate: usize) -> Vec<f32> {
    if rate == RATE {
        return input.to_vec();
    }
    let (mut a, mut b) = (rate, RATE);
    while b > 0 {
        (a, b) = (b, a % b);
    }
    let (step, phases) = (rate / a, RATE / a);
    let cutoff = (RATE as f64 / rate as f64).min(1.0) * 0.95;
    let half = (16.0 / cutoff).ceil() as isize;
    // The weights repeat after `phases` outputs.
    let tables: Vec<Vec<f32>> = (0..phases)
        .map(|phase| {
            let offset = (phase * step % phases) as f64 / phases as f64;
            let weight = |tap: isize| {
                let x = tap as f64 - offset;
                let y = std::f64::consts::PI * x * cutoff;
                let sinc = if y == 0.0 { 1.0 } else { y.sin() / y };
                let window = (std::f64::consts::FRAC_PI_2 * x / (half + 1) as f64).cos();
                sinc * window * window
            };
            let weights: Vec<f64> = (-half..=half).map(weight).collect();
            let sum: f64 = weights.iter().sum();
            weights.iter().map(|w| (w / sum) as f32).collect()
        })
        .collect();
    (0..input.len() * phases / step)
        .map(|n| {
            let first = (n * step / phases) as isize - half;
            let weights = tables[n % phases].iter().enumerate();
            weights
                .filter_map(|(i, w)| {
                    let at = usize::try_from(first + i as isize).ok()?;
                    Some(input.get(at)? * w)
                })
                .sum()
        })
        .collect()
}

fn decibels(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
    10.0 * power.max(1e-10).log10()
}

/// Whether anything was clearly louder than the room. Whisper invents words for silence.
fn has_speech(audio: &[f32]) -> bool {
    let (mut floor, mut voiced) = (-60f32, 0);
    for frame in audio.chunks(RATE / 20) {
        let level = decibels(frame);
        floor = level.min(floor + 0.03).min(-30.0);
        if level > (floor + 12.0).clamp(-55.0, -34.0) {
            voiced += 1;
        }
    }
    voiced >= 4
}

#[derive(Default)]
struct Engine {
    context: Mutex<Option<WhisperContext>>,
    // Keep the model warm during long recordings without retaining the audio.
    microphone: Mutex<std::sync::Weak<Mutex<Heard>>>,
    uses: AtomicU64,
}

impl Engine {
    /// Runs `work` with the model, which is loaded first if needed.
    fn with<T>(&self, model: &Path, work: impl FnOnce(&WhisperContext) -> Reply<T>) -> Reply<T> {
        self.uses.fetch_add(1, Ordering::Relaxed);
        let mut context = lock(&self.context);
        if context.is_none() {
            whisper_rs::install_logging_hooks();
            let mut options = WhisperContextParameters::default();
            // Metal is made for Apple's own chips. The graphics of Intel Macs are not reliable.
            options.use_gpu(cfg!(all(target_os = "macos", target_arch = "aarch64")));
            options.flash_attn(true);
            let loaded = WhisperContext::new_with_params(model, options).map_err(|e| {
                format!(
                    "The voice model cannot be loaded ({e}). Delete {} to download it again.",
                    model.display()
                )
            })?;
            *context = Some(loaded);
        }
        work(context.as_ref().expect("the model was just loaded"))
    }

    /// Gives the memory back unless the model is used again soon.
    fn unload_later(self: Arc<Self>) {
        let used = self.uses.load(Ordering::Relaxed);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(IDLE).await;
                if self.uses.load(Ordering::Relaxed) != used {
                    return;
                }
                if lock(&self.microphone).strong_count() != 0 {
                    continue;
                }
                if let Ok(mut context) = self.context.try_lock() {
                    context.take();
                }
                return;
            }
        });
    }
}

fn transcribe(context: &WhisperContext, mut audio: Vec<f32>) -> Reply<String> {
    let failed = |e| format!("The recording cannot be turned into text: {e}");
    // Whisper skips anything shorter than a second.
    audio.resize(audio.len().max(RATE * 11 / 10), 0.0);
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 5 });
    params.set_language(Some("auto"));
    params.set_no_context(true);
    params.set_suppress_nst(true);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    let mut state = context.create_state().map_err(failed)?;
    state.full(params, &audio).map_err(failed)?;
    let mut text = String::new();
    for segment in state.as_iter() {
        text.push_str(&segment.to_str_lossy().map_err(failed)?);
    }
    let text = text.trim();
    // Noise turns into a lone digit or dot.
    let noise = text.chars().count() <= 2 && !text.chars().any(char::is_alphabetic);
    Ok(if noise { String::new() } else { text.into() })
}

#[cfg(target_os = "macos")]
mod mac {
    use crate::Reply;
    use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

    /// Asks once; macOS remembers the answer.
    pub fn ask_permission() -> Reply<()> {
        // SAFETY: a constant of the framework.
        let audio = unsafe { AVMediaTypeAudio }.ok_or("This Mac cannot record sound.")?;
        // SAFETY: `audio` is one of the two media types this accepts.
        let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) };
        let allowed = match status {
            AVAuthorizationStatus::Authorized => true,
            AVAuthorizationStatus::NotDetermined => {
                let (tell, answer) = std::sync::mpsc::channel();
                let block = block2::RcBlock::new(move |allowed: objc2::runtime::Bool| {
                    let _ = tell.send(allowed.as_bool());
                });
                // SAFETY: as above. The block may run on any thread and only uses the channel.
                unsafe {
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &block)
                };
                answer.recv().unwrap_or(false)
            }
            _ => false,
        };
        if allowed {
            Ok(())
        } else {
            Err("Levity may not use the microphone. Allow it in System Settings → Privacy & Security → Microphone.".into())
        }
    }

    /// Recording from a Bluetooth headset makes its music sound like a phone call, so the Mac
    /// listens itself, unless its lid is closed.
    pub fn prefers_built_in() -> bool {
        let bluetooth = [*b"blue", *b"blea"].map(i32::from_be_bytes);
        // SAFETY: plain property reads.
        let headset = unsafe {
            AVMediaTypeAudio
                .and_then(|audio| AVCaptureDevice::defaultDeviceWithMediaType(audio))
                .is_some_and(|device| bluetooth.contains(&device.transportType()))
        };
        headset
            && std::process::Command::new("/usr/sbin/ioreg")
                .args(["-r", "-d1", "-k", "AppleClamshellState"])
                .output()
                .is_ok_and(|out| {
                    !String::from_utf8_lossy(&out.stdout).contains("\"AppleClamshellState\" = Yes")
                })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncReadExt, net::TcpListener};

    fn tone(rate: usize, hertz: f32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|n| (n as f32 * hertz * std::f32::consts::TAU / rate as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn live_phrase_ends_at_a_pause_or_a_quiet_word_boundary() {
        let mut speech = vec![0.2; RATE * 8];
        assert_eq!(phrase_end(&speech, RATE), None);
        speech.extend(vec![0.; RATE / 2]);
        assert_eq!(phrase_end(&speech, RATE), Some(RATE * 8 + RATE * 2 / 5));
        let mut continuous = vec![0.2; RATE * 9];
        continuous[RATE * 8..RATE * 8 + RATE / 20].fill(0.01);
        assert_eq!(phrase_end(&continuous, RATE), Some(RATE * 8 + RATE / 40));
    }

    #[test]
    fn resampling_keeps_speech_and_drops_what_does_not_fit() {
        for rate in [44_100, 48_000, 8_000, 16_000] {
            let out = resample(&tone(rate, 440.0, 1.0), rate);
            assert!(out.len().abs_diff(RATE) <= 1, "{rate}: {}", out.len());
            let expected = tone(RATE, 440.0, 1.0);
            let error = (1000..15_000).map(|i| (out[i] - expected[i]).abs());
            assert!(error.fold(0.0, f32::max) < 0.01, "{rate}");
        }
        let too_high = resample(&tone(48_000, 11_000.0, 1.0), 48_000);
        assert!(decibels(&too_high[1000..15_000]) < -50.0);
    }

    #[test]
    fn silence_and_a_steady_hum_are_not_speech() {
        assert!(!has_speech(&[]));
        assert!(!has_speech(&vec![0.0; RATE * 2]));
        let hum: Vec<f32> = tone(RATE, 100.0, 3.0).iter().map(|s| s * 0.005).collect();
        assert!(!has_speech(&hum));
        let mut spoken = hum;
        spoken[RATE..RATE * 3 / 2].copy_from_slice(&tone(RATE, 200.0, 0.5));
        assert!(has_speech(&spoken));
    }

    #[tokio::test]
    async fn only_a_complete_download_becomes_the_model() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/model", server.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut client, _) = server.accept().await.unwrap();
                let _ = client.read(&mut [0; 4096]).await;
                let reply =
                    b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 5\r\n\r\nhello";
                let _ = client.write_all(reply).await;
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models/m.bin");
        let damaged = fetch(&url, SHA256, &file, |_| {}).await;
        assert!(damaged.unwrap_err().contains("damaged"));
        assert!(!file.exists());

        let received = AtomicU64::new(0);
        let hello = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        fetch(&url, hello, &file, |n| received.store(n, Ordering::Relaxed))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        assert_eq!(received.into_inner(), 5);
        assert!(!part(&file).exists());
    }

    /// `LEVITY_TEST_AUDIO=speech.wav cargo test real_model -- --nocapture` with a mono 16-bit
    /// WAV file of any sample rate. Needs a downloaded model.
    #[test]
    fn real_model() {
        let Some(wav) = std::env::var_os("LEVITY_TEST_AUDIO") else {
            return;
        };
        let bytes = std::fs::read(wav).unwrap();
        let chunk = |name| bytes.windows(4).position(|w| w == name).unwrap() + 8;
        let (format, data) = (chunk(b"fmt "), chunk(b"data"));
        let rate = u32::from_le_bytes(bytes[format + 4..format + 8].try_into().unwrap()) as usize;
        let samples: Vec<f32> = bytes[data..]
            .chunks_exact(2)
            .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0)
            .collect();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let voice = Voice::new(&home.join("Library/Application Support/dev.levity.desktop"));
        let model = voice.model().expect("no model is downloaded");
        let audio = resample(&samples, rate);
        assert!(has_speech(&audio));
        for _ in 0..2 {
            let start = std::time::Instant::now();
            let text = voice.engine.with(model, |c| transcribe(c, audio.clone()));
            println!("{:?} {:?}", start.elapsed(), text.unwrap());
        }
        voice.shutdown();
    }
}
