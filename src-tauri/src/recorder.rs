//! 录音：麦克风（cpal 输入设备）+ 系统声音（cpal 0.18 在 macOS 14.6+ 上对输出设备
//! 建立输入流时，会自动创建 Core Audio Process Tap 采集系统播放的声音）。
//! cpal 的 Stream 在 macOS 上不是 Send，所以放在专用线程里持有。
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Mic,
    System,
    Both,
}

impl Source {
    fn mic(self) -> bool {
        matches!(self, Source::Mic | Source::Both)
    }
    fn system(self) -> bool {
        matches!(self, Source::System | Source::Both)
    }
}

/// 一路采集结果：单声道样本 + 采样率。
pub type Track = (Vec<f32>, u32);

pub struct Captured {
    pub mic: Option<Track>,
    pub system: Option<Track>,
}

/// 两路共用的录音时钟（扣除暂停时间）。系统声音的 Process Tap 在没有声音播放时可能不送数据，
/// 所以按这个时钟补静音，保证两路时间轴对齐。
pub struct Clock {
    start: Instant,
    paused: AtomicBool,
    paused_us: AtomicU64,
    paused_at: Mutex<Option<Instant>>,
}

impl Clock {
    fn new() -> Self {
        Self { start: Instant::now(), paused: AtomicBool::new(false), paused_us: AtomicU64::new(0), paused_at: Mutex::new(None) }
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }
    pub fn set_paused(&self, p: bool) {
        let mut at = self.paused_at.lock().unwrap();
        match (p, *at) {
            (true, None) => *at = Some(Instant::now()),
            (false, Some(t)) => {
                self.paused_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                *at = None;
            }
            _ => {}
        }
        self.paused.store(p, Ordering::Relaxed);
    }
    /// 有效录音时长（秒）
    pub fn active_secs(&self) -> f64 {
        let paused_now = self.paused_at.lock().unwrap().map(|t| t.elapsed().as_micros() as u64).unwrap_or(0);
        let total = self.start.elapsed().as_micros() as u64;
        total.saturating_sub(self.paused_us.load(Ordering::Relaxed) + paused_now) as f64 / 1e6
    }
}

/// 只读访问正在采集的音轨缓冲（供按句准实时转写增量读取）。
#[derive(Clone)]
pub struct LiveTrack {
    pub buf: Arc<Mutex<Vec<f32>>>,
    pub rate: u32,
}

pub struct Recording {
    stop_tx: mpsc::Sender<()>,
    handle: JoinHandle<Captured>,
    pub clock: Arc<Clock>,
    pub source: Source,
    pub device: Option<String>,
    pub mic_live: Option<LiveTrack>,
    pub sys_live: Option<LiveTrack>,
}

#[derive(Default)]
pub struct RecorderState(pub Mutex<Option<Recording>>);

#[derive(Clone, serde::Serialize)]
struct Level {
    mic: Option<f32>,
    system: Option<f32>,
    seconds: f64,
}

struct Tap {
    _stream: cpal::Stream,
    buf: Arc<Mutex<Vec<f32>>>,
    level: Arc<AtomicU32>,
    rate: u32,
}

impl Tap {
    fn take_level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Ordering::Relaxed)).min(1.0)
    }
    fn finish(self, total_secs: Option<f64>) -> Track {
        let rate = self.rate;
        drop(self._stream);
        let mut samples = std::mem::take(&mut *self.buf.lock().unwrap());
        // 末尾补静音到统一时长
        if let Some(t) = total_secs {
            let want = (t * rate as f64) as usize;
            if want > samples.len() {
                samples.resize(want, 0.0);
            }
        }
        (samples, rate)
    }
}

fn push_mono<T>(data: &[T], channels: usize, rate: u32, clock: &Clock, buf: &Mutex<Vec<f32>>, level: &AtomicU32)
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let mut peak = 0.0f32;
    let mut out = buf.lock().unwrap();
    // 落后时钟超过 200ms（设备没送数据的空档），先补静音
    let frames = data.len() / channels.max(1);
    let expected = (clock.active_secs() * rate as f64) as usize;
    let have = out.len() + frames;
    if expected > have + rate as usize / 5 {
        let n = expected - have;
        let len = out.len();
        out.resize(len + n, 0.0);
    }
    for frame in data.chunks(channels) {
        let s: f32 = frame
            .iter()
            .map(|&x| <f32 as cpal::FromSample<T>>::from_sample_(x))
            .sum::<f32>()
            / channels as f32;
        peak = peak.max(s.abs());
        out.push(s);
    }
    let prev = f32::from_bits(level.load(Ordering::Relaxed));
    level.store(prev.max(peak).to_bits(), Ordering::Relaxed);
}

fn device_name(d: &cpal::Device) -> Option<String> {
    d.description().ok().map(|x| x.name().to_string())
}

pub fn input_devices() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|it| it.filter(|d| d.supports_input()).filter_map(|d| device_name(&d)).collect())
        .unwrap_or_default()
}

fn open(device: &cpal::Device, loopback: bool, clock: Arc<Clock>) -> anyhow::Result<Tap> {
    let config = if loopback {
        device.default_output_config()?
    } else {
        device.default_input_config()?
    };
    let rate = config.sample_rate();
    let channels = config.channels() as usize;
    let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(rate as usize * 60)));
    let level = Arc::new(AtomicU32::new(0));
    let stream_config: cpal::StreamConfig = config.clone().into();
    let label = if loopback { "系统声音" } else { "麦克风" };
    let err_fn = move |e: cpal::Error| eprintln!("{label}录音流错误：{e}");

    macro_rules! build {
        ($t:ty) => {{
            let (b, l, c) = (buf.clone(), level.clone(), clock.clone());
            device.build_input_stream(
                stream_config.clone(),
                move |data: &[$t], _: &cpal::InputCallbackInfo| {
                    if !c.is_paused() {
                        push_mono(data, channels, rate, &c, &b, &l)
                    }
                },
                err_fn,
                None,
            )?
        }};
    }
    let stream = match config.sample_format() {
        SampleFormat::F32 => build!(f32),
        SampleFormat::I16 => build!(i16),
        SampleFormat::U16 => build!(u16),
        SampleFormat::I32 => build!(i32),
        f => anyhow::bail!("不支持的采样格式：{f:?}"),
    };
    stream.play()?;
    Ok(Tap { _stream: stream, buf, level, rate })
}

fn open_mic(name: &Option<String>, clock: Arc<Clock>) -> anyhow::Result<Tap> {
    let host = cpal::default_host();
    let device = match name {
        Some(n) => host
            .input_devices()?
            .find(|d| device_name(d).as_deref() == Some(n.as_str()))
            .ok_or_else(|| anyhow::anyhow!("找不到麦克风：{n}"))?,
        None => host
            .default_input_device()
            .ok_or_else(|| anyhow::anyhow!("没有可用的麦克风"))?,
    };
    open(&device, false, clock).map_err(|e| anyhow::anyhow!("无法打开麦克风：{e}"))
}

fn open_system(clock: Arc<Clock>) -> anyhow::Result<Tap> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("没有找到声音输出设备"))?;
    open(&device, true, clock).map_err(|e| {
        anyhow::anyhow!(
            "无法采集系统声音（需要 macOS 14.6 或更高版本，并在「系统设置 → 隐私与安全性 → 录屏与系统录音」里允许听记）：{e}"
        )
    })
}

pub fn start(app: AppHandle, source: Source, mic_device: Option<String>) -> anyhow::Result<Recording> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<(Option<LiveTrack>, Option<LiveTrack>)>>();
    let clock = Arc::new(Clock::new());
    let clock_t = clock.clone();

    let dev_saved = mic_device.clone();
    let handle = std::thread::spawn(move || -> Captured {
        let setup = || -> anyhow::Result<(Option<Tap>, Option<Tap>)> {
            // 先开系统声音：它更容易因为权限/系统版本失败，失败时不必再占用麦克风。
            let system = if source.system() { Some(open_system(clock_t.clone())?) } else { None };
            let mic = if source.mic() { Some(open_mic(&mic_device, clock_t.clone())?) } else { None };
            Ok((mic, system))
        };
        let (mic, system) = match setup() {
            Ok((m, s)) => {
                let m_live = m.as_ref().map(|t| LiveTrack { buf: t.buf.clone(), rate: t.rate });
                let s_live = s.as_ref().map(|t| LiveTrack { buf: t.buf.clone(), rate: t.rate });
                let _ = ready_tx.send(Ok((m_live, s_live)));
                (m, s)
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return Captured { mic: None, system: None };
            }
        };

        // 每 100ms 推送一次两路音量，直到收到停止信号。
        loop {
            match stop_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let seconds = clock_t.active_secs();
                    let _ = app.emit(
                        "record-level",
                        Level {
                            mic: mic.as_ref().map(|t| t.take_level()),
                            system: system.as_ref().map(|t| t.take_level()),
                            seconds,
                        },
                    );
                }
            }
        }
        let total = clock_t.active_secs();
        Captured {
            mic: mic.map(|t| t.finish(Some(total))),
            system: system.map(|t| t.finish(Some(total))),
        }
    });

    let (mic_live, sys_live) = ready_rx
        .recv()
        .map_err(|_| anyhow::anyhow!("录音线程意外退出"))??;
    Ok(Recording { stop_tx, handle, clock, source, device: dev_saved, mic_live, sys_live })
}

impl Recording {
    pub fn stop(self) -> anyhow::Result<Captured> {
        let _ = self.stop_tx.send(());
        self.handle.join().map_err(|_| anyhow::anyhow!("录音线程崩溃"))
    }
}

/// 把两路 16kHz 单声道音轨混成一路。以较长的一路为准，短的一路补静音。
pub fn mix(a: &[f32], b: &[f32]) -> Vec<f32> {
    let n = a.len().max(b.len());
    (0..n)
        .map(|i| {
            let x = a.get(i).copied().unwrap_or(0.0) + b.get(i).copied().unwrap_or(0.0);
            // 软削波，避免两路同时大声时爆音
            x.tanh()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一边用 afplay 播放音频一边采集系统声音 12 秒，检查能拿到非静音样本。
    /// TINGJI_TEST_AUDIO=/path/a.aiff cargo test --lib loopback -- --ignored --nocapture
    #[test]
    #[ignore]
    fn loopback_capture() {
        let audio = std::env::var("TINGJI_TEST_AUDIO").unwrap();
        let clock = Arc::new(Clock::new());
        let tap = open_system(clock.clone()).expect("open system tap");
        let mut player = std::process::Command::new("afplay").arg(&audio).spawn().unwrap();
        std::thread::sleep(Duration::from_secs(12));
        let _ = player.kill();
        let (samples, rate) = tap.finish(Some(clock.active_secs()));
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
        println!("rate={rate} samples={} ({:.2}s) peak={peak:.4} rms={rms:.4}", samples.len(), samples.len() as f64 / rate as f64);
        assert!(samples.len() as f64 / rate as f64 > 3.0, "tap delivered too few samples");
        assert!(peak > 0.01, "system audio is silent");
        if let Ok(out) = std::env::var("TINGJI_TEST_OUT") {
            let s16 = crate::audio::resample(&samples, rate, crate::audio::TARGET_RATE);
            crate::audio::write_wav_16k(std::path::Path::new(&out), &s16).unwrap();
        }
    }
}
