//! 录音：麦克风（cpal 输入设备）+ 系统声音（cpal 0.18 在 macOS 14.6+ 上对输出设备
//! 建立输入流时，会自动创建 Core Audio Process Tap 采集系统播放的声音）。
//! cpal 的 Stream 在 macOS 上不是 Send，所以放在专用线程里持有。
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// 录音过程中的定期恢复快照文件名（异常退出/崩溃后重启自动恢复）
pub const RECOVERY_WAV_NAME: &str = ".active_recovery.wav";
pub const RECOVERY_META_NAME: &str = ".active_recovery.json";
/// 后台定期快照间隔（秒）
const RECOVERY_SNAPSHOT_INTERVAL_SECS: u64 = 15;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RecoveryMeta {
    pub started_at: String,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

pub fn recovery_wav_path(base: &Path) -> PathBuf {
    base.join("recordings").join(RECOVERY_WAV_NAME)
}

pub fn recovery_meta_path(base: &Path) -> PathBuf {
    base.join("recordings").join(RECOVERY_META_NAME)
}

/// 将当前录音缓冲原子落盘至 `{base}/recordings/.active_recovery.wav` 与元数据文件（无取消检查入口）。
#[allow(dead_code)]
pub fn write_recovery_snapshot(
    base: &Path,
    mic: Option<(Vec<f32>, u32)>,
    system: Option<(Vec<f32>, u32)>,
    meta: &RecoveryMeta,
) -> anyhow::Result<()> {
    let _ = write_recovery_snapshot_cancellable(base, mic, system, meta, None)?;
    Ok(())
}

/// 可取消的录音恢复快照落盘：
/// 在重采样前、混音前与写入 WAV 前核验 `cancelled` 标志：
/// 收到取消信号时仅停止后续写入，绝不删除磁盘上已经提交的上一版有效恢复快照（P0-R3）。
/// 恢复文件的删除严格由「放弃录音」或「正式 WAV + Transcript JSON 均持久化成功」的唯一清理入口负责。
pub fn write_recovery_snapshot_cancellable(
    base: &Path,
    mic: Option<(Vec<f32>, u32)>,
    system: Option<(Vec<f32>, u32)>,
    meta: &RecoveryMeta,
    cancelled: Option<&AtomicBool>,
) -> anyhow::Result<bool> {
    let is_cancelled = || cancelled.is_some_and(|c| c.load(Ordering::SeqCst));
    if is_cancelled() {
        return Ok(false);
    }
    let mic_16 = mic.map(|(s, r)| crate::audio::resample(&s, r, crate::audio::TARGET_RATE));
    if is_cancelled() {
        return Ok(false);
    }
    let sys_16 = system.map(|(s, r)| crate::audio::resample(&s, r, crate::audio::TARGET_RATE));
    if is_cancelled() {
        return Ok(false);
    }
    let mixed = match (&mic_16, &sys_16) {
        (Some(m), Some(s)) => mix(m, s),
        (Some(m), None) => m.clone(),
        (None, Some(s)) => s.clone(),
        (None, None) => return Ok(false),
    };
    if mixed.len() < crate::audio::TARGET_RATE as usize / 2 || is_cancelled() {
        return Ok(false);
    }
    let wav_bytes = crate::audio::wav_bytes_16k(&mixed)?;
    if is_cancelled() {
        return Ok(false);
    }
    crate::store::atomic_write(&recovery_wav_path(base), &wav_bytes)?;
    if let Ok(meta_json) = serde_json::to_vec_pretty(meta) {
        let _ = crate::store::atomic_write(&recovery_meta_path(base), &meta_json);
    }
    Ok(true)
}

/// 正常停录保存成功或主动放弃录音后清理临时恢复文件。
pub fn cleanup_recovery_files(base: &Path) {
    let _ = std::fs::remove_file(recovery_wav_path(base));
    let _ = std::fs::remove_file(recovery_meta_path(base));
}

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
    pub project_id: Option<String>,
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
    let frames = data.len() / channels.max(1);
    // 先计算当前有效时钟再获取音频缓冲锁，避免实时回调中出现嵌套双锁
    let expected = (clock.active_secs() * rate as f64) as usize;
    let mut out = buf.lock().unwrap();
    // 落后时钟超过 200ms（设备没送数据的空档），先补静音；单次上限 30 秒防止休眠唤醒瞬间巨量分配
    let have = out.len() + frames;
    if expected > have + rate as usize / 5 {
        let max_pad = rate as usize * 30;
        let n = (expected - have).min(max_pad);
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

pub fn start(
    app: AppHandle,
    base: PathBuf,
    source: Source,
    mic_device: Option<String>,
    project_id: Option<String>,
) -> anyhow::Result<Recording> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel::<anyhow::Result<(Option<LiveTrack>, Option<LiveTrack>)>>();
    let clock = Arc::new(Clock::new());
    let clock_t = clock.clone();

    let dev_saved = mic_device.clone();
    let proj_saved = project_id.clone();
    let started_at = chrono::Local::now().to_rfc3339();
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

        let mut last_snapshot = Instant::now();
        let mut last_snap_samples = 0usize;
        let snapshot_busy = Arc::new(AtomicBool::new(false));
        let snapshot_cancelled = Arc::new(AtomicBool::new(false));
        let mut snapshot_handle: Option<JoinHandle<()>> = None;
        let recovery_meta = RecoveryMeta {
            started_at,
            source,
            project_id,
        };

        // 每 100ms 推送一次两路音量，并每 15 秒将当前录音缓冲异步原子快照落盘防异常退出丢失。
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

                    if snapshot_handle.as_ref().is_some_and(|h| h.is_finished()) {
                        if let Some(h) = snapshot_handle.take() {
                            let _ = h.join();
                        }
                    }

                    if last_snapshot.elapsed() >= Duration::from_secs(RECOVERY_SNAPSHOT_INTERVAL_SECS)
                        && !snapshot_busy.load(Ordering::SeqCst)
                        && !snapshot_cancelled.load(Ordering::SeqCst)
                    {
                        last_snapshot = Instant::now();
                        let mic_snap = mic.as_ref().map(|t| (t.buf.lock().unwrap().clone(), t.rate));
                        let sys_snap = system.as_ref().map(|t| (t.buf.lock().unwrap().clone(), t.rate));
                        let cur_len = mic_snap.as_ref().map(|(v, _)| v.len()).unwrap_or(0)
                            + sys_snap.as_ref().map(|(v, _)| v.len()).unwrap_or(0);
                        if cur_len > last_snap_samples
                            && snapshot_busy
                                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                                .is_ok()
                        {
                            last_snap_samples = cur_len;
                            let busy_c = snapshot_busy.clone();
                            let cancelled_c = snapshot_cancelled.clone();
                            let base_c = base.clone();
                            let meta_c = recovery_meta.clone();
                            snapshot_handle = Some(std::thread::spawn(move || {
                                let _ = write_recovery_snapshot_cancellable(
                                    &base_c,
                                    mic_snap,
                                    sys_snap,
                                    &meta_c,
                                    Some(&cancelled_c),
                                );
                                busy_c.store(false, Ordering::SeqCst);
                            }));
                        }
                    }
                }
            }
        }
        // 停止录音时立即置位取消标志并等待任何在途快照线程彻底结束，
        // 保证 rec.stop() 返回后再也不会有后台线程重新写出 .active_recovery.wav（P0-4）
        snapshot_cancelled.store(true, Ordering::SeqCst);
        if let Some(h) = snapshot_handle.take() {
            let _ = h.join();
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
    Ok(Recording {
        stop_tx,
        handle,
        clock,
        source,
        device: dev_saved,
        project_id: proj_saved,
        mic_live,
        sys_live,
    })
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

    #[test]
    fn recovery_snapshot_cancelled_before_or_during_stop_never_resurrects_files() {
        // 回归测试（P0-4）：取消标志置位并在停录前 join 快照线程后，绝不会复活 .active_recovery.wav / .json
        let tmp = std::env::temp_dir().join(format!("tingji-snap-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let samples: Vec<f32> = (0..48_000)
            .map(|i| 0.2 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let meta = RecoveryMeta {
            started_at: "2026-12-26T12:00:00+08:00".into(),
            source: Source::Mic,
            project_id: None,
        };

        // 1. 已取消时直接跳过，绝不写出文件
        let cancelled = Arc::new(AtomicBool::new(true));
        let wrote = write_recovery_snapshot_cancellable(
            &tmp,
            Some((samples.clone(), 48_000)),
            None,
            &meta,
            Some(&cancelled),
        )
        .unwrap();
        assert!(!wrote);
        assert!(!recovery_wav_path(&tmp).exists());
        assert!(!recovery_meta_path(&tmp).exists());

        // 2. 模拟在途快照线程在停录时被置位取消并 join，再执行 cleanup_recovery_files，事后文件必不复活
        let in_flight_cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = in_flight_cancel.clone();
        let tmp_worker = tmp.clone();
        let meta_worker = meta.clone();
        let worker = std::thread::spawn(move || {
            // 模拟采样拷贝完成后的重采样耗时窗口
            std::thread::sleep(Duration::from_millis(30));
            let _ = write_recovery_snapshot_cancellable(
                &tmp_worker,
                Some((samples, 48_000)),
                None,
                &meta_worker,
                Some(&cancel_worker),
            );
        });

        // 停录立刻置位取消并等待在途线程退出，再清理恢复文件
        in_flight_cancel.store(true, Ordering::SeqCst);
        worker.join().unwrap();
        cleanup_recovery_files(&tmp);

        assert!(!recovery_wav_path(&tmp).exists(), "停录清理后绝不能残留或复活恢复 WAV");
        assert!(!recovery_meta_path(&tmp).exists(), "停录清理后绝不能残留或复活恢复元数据");

        // 3. 回归测试（P0-R3）：先提交一份有效快照，随后在取消状态下再次调用快照函数绝不能删除已有快照
        let samples2: Vec<f32> = (0..16_000)
            .map(|i| 0.2 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16_000.0).sin())
            .collect();
        assert!(
            write_recovery_snapshot_cancellable(&tmp, Some((samples2.clone(), 16_000)), None, &meta, None).unwrap()
        );
        assert!(recovery_wav_path(&tmp).exists());
        let cancel_only = AtomicBool::new(true);
        assert!(
            !write_recovery_snapshot_cancellable(&tmp, Some((samples2, 16_000)), None, &meta, Some(&cancel_only))
                .unwrap()
        );
        assert!(
            recovery_wav_path(&tmp).exists(),
            "取消新快照只应停止后续写入，绝不能提前删掉已提交的恢复快照"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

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
