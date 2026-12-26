//! 低延迟实时语音转写引擎（流式草稿延迟 ~0.25–0.35s，换气智能断句）。
//!
//! 提速与防吞字核心设计：
//! 1. 80ms 高频增量拉取样本 + 30ms 细粒度能量帧，开口 60ms 内立即进入说话态；
//! 2. 底噪估计设严格上限（<= 0.008），彻底防止「刚点开始就立刻说话/播视频」把前几秒人声当底噪吞掉；
//! 3. 说话途中满 240ms 即输出首次实时草稿（partial），随后每 300ms 刷新一次（本机装有 SenseVoice Small 时，
//!    即使正式引擎选了云端 API 或 Whisper，也自动借用本机 SenseVoice 提供零延迟流式草稿预览）；
//! 4. 动态气口断句：短句停顿 0.36s 定稿；说满 2.4s 后遇到 0.21s 微小换气即顺势在能量波谷断句，不憋长句；
//! 5. 切句检测循环与转写推理完全异步解耦（云端 API 支持最多 4 路并发请求，绝不串行排队积压）；
//! 6. 会话启动即异步预热本地模型，消除首句冷启动卡顿。

use crate::audio::{self, Highpass95, StreamResampler, TARGET_RATE};
use crate::models;
use crate::project;
use crate::recorder::{Clock, LiveTrack};
use crate::secrets;
use crate::settings::{self, Settings};
use crate::store::Segment;
use crate::transcribe::{self, Piece, SenseVoiceCache, WhisperCache};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

const SR: usize = TARGET_RATE as usize;
/// 30ms 细粒度分析帧（480 采样点），比 50ms 帧响应更快
const FRAME: usize = (SR * 3) / 100;
/// 句首向前保留余量（10 帧 = 0.30s）
const LEAD_FRAMES: usize = 10;
/// 短句停顿定稿时长（12 帧 = 0.36s）
const SHORT_PAUSE_FRAMES: usize = 12;
/// 说满 2.4s（80 帧）后的换气微停顿定稿时长（7 帧 = 0.21s），适配视频解说与快语速连贯发言
const BREATH_AFTER_FRAMES: usize = 80;
const BREATH_PAUSE_FRAMES: usize = 7;
/// 极端连续无换气时的硬切上限（150 帧 = 4.5s）
const MAX_UTTERANCE_FRAMES: usize = 150;
/// 首次草稿触发（8 帧 = 0.24s），后续刷新间隔（10 帧 = 0.30s）
const FIRST_PARTIAL_FRAMES: usize = 8;
const NEXT_PARTIAL_FRAMES: usize = 10;
/// 滑动工作窗口保留上限（30 秒）
const MAX_BUFFER_SAMPLES: usize = SR * 30;

#[derive(Debug, Clone, serde::Serialize)]
pub struct LivePartial {
    pub start: f64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LiveSnapshot {
    pub segments: Vec<Segment>,
    pub partials: Vec<LivePartial>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LiveFinishResult {
    pub segments: Vec<Segment>,
    pub timed_out: bool,
    pub had_error: bool,
}

#[derive(Default)]
pub struct LiveShared {
    pub segments: Vec<Segment>,
    pub partials: Vec<LivePartial>,
    pub error: Option<String>,
    /// 只要会话期间任一定稿转写分片失败，即永久标记为 true，避免停录后把残缺实时稿误标为完整转写
    pub had_error: bool,
}

pub struct LiveSession {
    stop_flag: Arc<AtomicBool>,
    discard_flag: Arc<AtomicBool>,
    pub shared: Arc<Mutex<LiveShared>>,
    task: Option<tauri::async_runtime::JoinHandle<()>>,
}

impl LiveSession {
    pub fn snapshot(&self) -> LiveSnapshot {
        let g = self.shared.lock().unwrap();
        LiveSnapshot {
            segments: g.segments.clone(),
            partials: g.partials.clone(),
            error: g.error.clone(),
        }
    }

    /// 停止实时转写：若 discard=false，会先 flush 尚未停顿完的最后一句并等待在途并发转写完成；
    /// 超时则显式中止任务并标记 `timed_out = true`，由调用方回退离线完整转写，绝不把残缺实时稿标为完成。
    pub async fn finish(mut self, discard: bool) -> LiveFinishResult {
        if discard {
            self.discard_flag.store(true, Ordering::SeqCst);
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        let mut timed_out = false;
        let mut task_failed = false;
        if let Some(mut handle) = self.task.take() {
            tokio::select! {
                res = &mut handle => {
                    // P1-R1：主任务 panic 或非预期取消必须计入 had_error，绝不将残缺实时稿标成 done
                    if res.is_err() {
                        task_failed = true;
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(12)) => {
                    timed_out = true;
                    self.discard_flag.store(true, Ordering::SeqCst);
                    handle.abort();
                }
            }
        }
        if discard {
            return LiveFinishResult {
                segments: vec![],
                timed_out,
                had_error: false,
            };
        }
        let g = self.shared.lock().unwrap();
        let mut segs = g.segments.clone();
        let had_error = g.had_error || g.error.is_some() || task_failed;
        drop(g);
        segs.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
        LiveFinishResult {
            segments: segs,
            timed_out,
            had_error,
        }
    }
}

/// 判定实时转写结果是否足够完整以跳过离线转写（必须非空、未超时且全程无分片错误）。
pub fn is_live_result_complete(res: &LiveFinishResult) -> bool {
    !res.segments.is_empty() && !res.timed_out && !res.had_error
}

/// 异步预热加载本地模型到内存缓存（仅在对应模型缓存为空时执行，避免重复推理争抢 CPU/Metal）。
pub fn warmup_models(
    base: PathBuf,
    whisper: Arc<WhisperCache>,
    sense_voice: Arc<SenseVoiceCache>,
) {
    let need_sv = sense_voice.0.lock().unwrap().is_none();
    let need_whisper = whisper.0.lock().unwrap().is_none();
    if !need_sv && !need_whisper {
        return;
    }
    std::thread::spawn(move || {
        let s = settings::load(&base);
        let sv_model = models::file_path(&base, models::SENSE_VOICE_MODEL);
        let sv_tokens = models::file_path(&base, models::SENSE_VOICE_TOKENS);
        let dummy = [0.0f32; 1600];
        let pieces = [Piece { offset: 0.0, samples: &dummy, speaker: None }];
        let noop: transcribe::Progress = Arc::new(|_| {});

        if need_sv && sense_voice.0.lock().unwrap().is_none() && sv_model.exists() && sv_tokens.exists() {
            let _ = transcribe::sense_voice(&sense_voice, sv_model, sv_tokens, &s, &pieces, noop.clone());
        }
        if need_whisper
            && whisper.0.lock().unwrap().is_none()
            && s.asr_engine == "local"
            && s.local_model != models::SENSE_VOICE_ID
        {
            let wm = models::model_path(&base, &s.local_model);
            if wm.exists() {
                let _ = transcribe::local(&whisper, wm, &s.local_model, &s, &pieces, noop);
            }
        }
    });
}

/// 单个音轨的在线语音切句状态机。
struct TrackDetector {
    track: LiveTrack,
    speaker: Option<String>,
    is_system: bool,
    raw_cursor: usize,
    resampler: StreamResampler,
    hp: Highpass95,
    pcm: Vec<f32>,
    base_sample: usize,
    analyzed_frame: usize,
    noise_floor: f32,
    in_speech: bool,
    speech_on_run: usize,
    silence_run: usize,
    utt_start_frame: usize,
    utt_last_voice_frame: usize,
    next_partial_at_frame: usize,
    recent_rms: f32,
}

struct UtteranceChunk {
    offset_secs: f64,
    samples: Vec<f32>,
    speaker: Option<String>,
}

impl TrackDetector {
    fn new(track: LiveTrack, speaker: Option<String>, is_system: bool) -> Self {
        let rate = track.rate;
        Self {
            track,
            speaker,
            is_system,
            raw_cursor: 0,
            resampler: StreamResampler::new(rate, TARGET_RATE),
            hp: Highpass95::new(),
            pcm: Vec::with_capacity(SR * 10),
            base_sample: 0,
            analyzed_frame: 0,
            // 初始底噪设低，绝不因刚点录音立刻开口说话而漏掉开头几秒
            noise_floor: if is_system { 0.001 } else { 0.0024 },
            in_speech: false,
            speech_on_run: 0,
            silence_run: 0,
            utt_start_frame: 0,
            utt_last_voice_frame: 0,
            next_partial_at_frame: 0,
            recent_rms: 0.0,
        }
    }

    fn pull_new_samples(&mut self) {
        let new_raw = {
            let guard = self.track.buf.lock().unwrap();
            if guard.len() <= self.raw_cursor {
                return;
            }
            let slice = guard[self.raw_cursor..].to_vec();
            self.raw_cursor = guard.len();
            slice
        };
        let s16 = self.resampler.push(&new_raw);
        if s16.is_empty() {
            return;
        }
        let filtered = if self.is_system { s16 } else { self.hp.process(&s16) };
        self.pcm.extend_from_slice(&filtered);
    }

    fn slice_frames(&self, start_f: usize, end_f: usize) -> Option<(f64, Vec<f32>)> {
        let s_abs = start_f * FRAME;
        let e_abs = end_f * FRAME;
        if e_abs <= s_abs {
            return None;
        }
        let s_rel = s_abs.saturating_sub(self.base_sample);
        let e_rel = e_abs.saturating_sub(self.base_sample).min(self.pcm.len());
        if e_rel <= s_rel + SR / 8 {
            return None;
        }
        let actual_start = self.base_sample + s_rel;
        Some((actual_start as f64 / SR as f64, self.pcm[s_rel..e_rel].to_vec()))
    }

    /// 在末尾窗口寻找能量最低的帧作为柔和切分点，防止硬切把同一个字劈成两半。
    fn quietest_frame(&self, from_f: usize, to_f: usize) -> usize {
        let mut best_f = to_f;
        let mut best_rms = f32::MAX;
        for f in from_f..=to_f {
            let s_abs = f * FRAME;
            if s_abs < self.base_sample {
                continue;
            }
            let rel = s_abs - self.base_sample;
            if rel + FRAME > self.pcm.len() {
                break;
            }
            let slice = &self.pcm[rel..rel + FRAME];
            let r = (slice.iter().map(|&v| v * v).sum::<f32>() / FRAME as f32).sqrt();
            if r <= best_rms {
                best_rms = r;
                best_f = f;
            }
        }
        best_f
    }

    fn trim_old_buffer(&mut self) {
        let keep_from_abs = if self.in_speech {
            self.utt_start_frame.saturating_sub(LEAD_FRAMES) * FRAME
        } else {
            self.analyzed_frame.saturating_sub(LEAD_FRAMES + 4) * FRAME
        };
        let min_keep_by_cap = (self.base_sample + self.pcm.len()).saturating_sub(MAX_BUFFER_SAMPLES);
        let target_base = keep_from_abs.max(min_keep_by_cap);
        if target_base > self.base_sample + SR * 2 {
            let drop_n = (target_base - self.base_sample).min(self.pcm.len());
            self.pcm.drain(..drop_n);
            self.base_sample += drop_n;
        }
    }

    fn step(&mut self, sys_active_rms: f32, allow_partial: bool) -> (Vec<UtteranceChunk>, Option<UtteranceChunk>) {
        self.pull_new_samples();
        let total_frames = (self.base_sample + self.pcm.len()) / FRAME;
        let mut finals = Vec::new();
        let mut partial_chunk = None;

        while self.analyzed_frame < total_frames {
            let f = self.analyzed_frame;
            let rel = (f * FRAME).saturating_sub(self.base_sample);
            if rel + FRAME > self.pcm.len() {
                break;
            }
            let frame_slice = &self.pcm[rel..rel + FRAME];
            let rms = (frame_slice.iter().map(|&v| v * v).sum::<f32>() / FRAME as f32).sqrt();
            self.recent_rms = rms;
            self.analyzed_frame += 1;

            let (on_thr, keep_thr) = if self.is_system {
                (0.0065f32, 0.0035f32)
            } else {
                // 向下快速收敛、向上严格限幅（<= 0.008），保证绝不把开头说话声误学成底噪
                if rms > 1e-5 {
                    if rms < self.noise_floor {
                        self.noise_floor = self.noise_floor * 0.85 + rms * 0.15;
                    } else if !self.in_speech && rms < (self.noise_floor * 1.8).min(0.008) {
                        self.noise_floor = self.noise_floor * 0.96 + rms * 0.04;
                    }
                }
                let fl = self.noise_floor.clamp(0.0010, 0.0080);
                ((fl * 1.95).max(0.0038), (fl * 1.35).max(0.0025))
            };

            let is_echo = !self.is_system && sys_active_rms > 0.015 && rms < sys_active_rms * 0.35;
            let voiced = !is_echo && if self.in_speech { rms >= keep_thr } else { rms >= on_thr };

            if !self.in_speech {
                if voiced {
                    self.speech_on_run += 1;
                    if self.speech_on_run >= 2 {
                        self.in_speech = true;
                        let speech_first = f + 1 - self.speech_on_run;
                        self.utt_start_frame = speech_first.saturating_sub(LEAD_FRAMES);
                        self.utt_last_voice_frame = f;
                        self.next_partial_at_frame = speech_first + FIRST_PARTIAL_FRAMES;
                        self.silence_run = 0;
                    }
                } else {
                    self.speech_on_run = 0;
                }
            } else {
                if voiced {
                    self.utt_last_voice_frame = f;
                    self.silence_run = 0;
                } else {
                    self.silence_run += 1;
                }

                let spoken_frames = f.saturating_sub(self.utt_start_frame + LEAD_FRAMES);
                let pause_needed = if spoken_frames >= BREATH_AFTER_FRAMES {
                    BREATH_PAUSE_FRAMES
                } else {
                    SHORT_PAUSE_FRAMES
                };
                let hit_pause = self.silence_run >= pause_needed;
                let hit_max = spoken_frames >= MAX_UTTERANCE_FRAMES;

                if hit_pause {
                    let end_f = (self.utt_last_voice_frame + 5).min(total_frames);
                    if let Some((offset_secs, samples)) = self.slice_frames(self.utt_start_frame, end_f) {
                        finals.push(UtteranceChunk { offset_secs, samples, speaker: self.speaker.clone() });
                    }
                    self.in_speech = false;
                    self.speech_on_run = 0;
                    self.silence_run = 0;
                } else if hit_max {
                    // 在最近 0.5 秒（16 帧）里找能量波谷柔和切分
                    let cut_f = self.quietest_frame(f.saturating_sub(16), f);
                    let end_f = (cut_f + 2).min(total_frames);
                    if let Some((offset_secs, samples)) = self.slice_frames(self.utt_start_frame, end_f) {
                        finals.push(UtteranceChunk { offset_secs, samples, speaker: self.speaker.clone() });
                    }
                    self.utt_start_frame = cut_f.saturating_sub(3);
                    self.utt_last_voice_frame = f;
                    self.next_partial_at_frame = f + NEXT_PARTIAL_FRAMES;
                    self.silence_run = 0;
                }
            }
        }

        if allow_partial && self.in_speech && self.analyzed_frame >= self.next_partial_at_frame {
            self.next_partial_at_frame = self.analyzed_frame + NEXT_PARTIAL_FRAMES;
            if let Some((offset_secs, samples)) = self.slice_frames(self.utt_start_frame, self.analyzed_frame) {
                partial_chunk = Some(UtteranceChunk {
                    offset_secs,
                    samples,
                    speaker: self.speaker.clone(),
                });
            }
        }

        self.trim_old_buffer();
        (finals, partial_chunk)
    }

    fn flush(&mut self) -> Option<UtteranceChunk> {
        self.pull_new_samples();
        let total_frames = (self.base_sample + self.pcm.len()) / FRAME;
        if !self.in_speech {
            self.speech_on_run = 0;
            self.silence_run = 0;
            return None;
        }
        self.in_speech = false;
        self.speech_on_run = 0;
        self.silence_run = 0;
        let end_f = (self.utt_last_voice_frame + 6).min(total_frames);
        self.slice_frames(self.utt_start_frame, end_f)
            .map(|(offset_secs, samples)| UtteranceChunk {
                offset_secs,
                samples,
                speaker: self.speaker.clone(),
            })
    }
}

async fn transcribe_final_chunk(
    base: &PathBuf,
    s: &Settings,
    whisper: &Arc<WhisperCache>,
    sense_voice: &Arc<SenseVoiceCache>,
    chunk: UtteranceChunk,
) -> anyhow::Result<Vec<Segment>> {
    let enhanced = audio::enhance_speech(&chunk.samples);
    let progress: transcribe::Progress = Arc::new(|_| {});

    if s.asr_engine == "api" {
        let pieces = [Piece { offset: chunk.offset_secs, samples: &enhanced, speaker: chunk.speaker.clone() }];
        return transcribe::api(s, secrets::get(base, "asr"), &pieces, progress).await;
    }

    let s2 = s.clone();
    let base2 = base.clone();
    if s.local_model == models::SENSE_VOICE_ID {
        let cache = sense_voice.clone();
        tokio::task::spawn_blocking(move || {
            let model_path = models::file_path(&base2, models::SENSE_VOICE_MODEL);
            let tokens_path = models::file_path(&base2, models::SENSE_VOICE_TOKENS);
            let pieces = [Piece { offset: chunk.offset_secs, samples: &enhanced, speaker: chunk.speaker }];
            transcribe::sense_voice(&cache, model_path, tokens_path, &s2, &pieces, progress)
        })
        .await?
    } else {
        let cache = whisper.clone();
        tokio::task::spawn_blocking(move || {
            let model_path = models::model_path(&base2, &s2.local_model);
            let pieces = [Piece { offset: chunk.offset_secs, samples: &enhanced, speaker: chunk.speaker }];
            transcribe::local(&cache, model_path, &s2.local_model, &s2, &pieces, progress)
        })
        .await?
    }
}

/// 用本机已安装的 SenseVoice Small 在毫秒级生成正在说话的流式草稿。
async fn transcribe_partial_fast(
    base: &PathBuf,
    s: &Settings,
    sense_voice: &Arc<SenseVoiceCache>,
    chunk: UtteranceChunk,
) -> Option<LivePartial> {
    let base2 = base.clone();
    let s2 = s.clone();
    let cache = sense_voice.clone();
    let start = chunk.offset_secs;
    let speaker = chunk.speaker;
    let segs = tokio::task::spawn_blocking(move || {
        let enhanced = audio::enhance_speech(&chunk.samples);
        let model_path = models::file_path(&base2, models::SENSE_VOICE_MODEL);
        let tokens_path = models::file_path(&base2, models::SENSE_VOICE_TOKENS);
        let pieces = [Piece { offset: start, samples: &enhanced, speaker: None }];
        let noop: transcribe::Progress = Arc::new(|_| {});
        transcribe::sense_voice(&cache, model_path, tokens_path, &s2, &pieces, noop)
    })
    .await
    .ok()?
    .ok()?;

    let joined: String = segs.into_iter().map(|x| x.text).collect::<Vec<_>>().join("");
    (!joined.trim().is_empty()).then_some(LivePartial { start, text: joined, speaker })
}

fn emit_snapshot(app: &AppHandle, shared: &Arc<Mutex<LiveShared>>) {
    // 严格先释放锁再向前端广播事件，避免持锁回调造成阻塞或死锁
    let snap = {
        let g = shared.lock().unwrap();
        LiveSnapshot {
            segments: g.segments.clone(),
            partials: g.partials.clone(),
            error: g.error.clone(),
        }
    };
    let _ = app.emit("live-transcript", snap);
}

/// 启动低延迟准实时转写后台会话（可选传入归属项目 ID 以继承项目术语词表）。
pub fn start_session(
    app: AppHandle,
    base: PathBuf,
    whisper: Arc<WhisperCache>,
    sense_voice: Arc<SenseVoiceCache>,
    clock: Arc<Clock>,
    mic_live: Option<LiveTrack>,
    sys_live: Option<LiveTrack>,
    project_id: Option<String>,
) -> LiveSession {
    // 立即预热模型，保证开口首句零加载等待
    warmup_models(base.clone(), whisper.clone(), sense_voice.clone());

    let stop_flag = Arc::new(AtomicBool::new(false));
    let discard_flag = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Mutex::new(LiveShared::default()));

    let stop_c = stop_flag.clone();
    let discard_c = discard_flag.clone();
    let shared_c = shared.clone();

    let task = tauri::async_runtime::spawn(async move {
        let base_s = settings::load(&base);
        let proj = project_id
            .as_deref()
            .and_then(|pid| project::load(&base, pid).ok());
        let s = project::effective_asr_settings(&base_s, proj.as_ref());
        // 只要本机下载了 SenseVoice Small，任何引擎配置下都能享受 0.3s 级本地流式草稿预览！
        let has_local_sv = models::is_downloaded(&base, models::SENSE_VOICE_ID);
        let is_dual = mic_live.is_some() && sys_live.is_some();

        let mut sys_det = sys_live.map(|t| TrackDetector::new(t, is_dual.then(|| "other".into()), true));
        let mut mic_det = mic_live.map(|t| TrackDetector::new(t, is_dual.then(|| "me".into()), false));
        let mut was_paused = false;

        // 定稿与草稿任务统一纳入 JoinSet，主任务取消或超时 abort 时自动连带取消全部子任务
        let max_inflight = if s.asr_engine == "api" { 4 } else { 1 };
        let final_sem = Arc::new(Semaphore::new(max_inflight));
        let mut final_tasks: JoinSet<()> = JoinSet::new();
        let mut partial_tasks: JoinSet<()> = JoinSet::new();
        let partial_busy = Arc::new(AtomicBool::new(false));

        emit_snapshot(&app, &shared_c);

        loop {
            // 回收已完成的异步定稿与草稿任务；任何定稿分片 panic/异常退出均必须计入 had_error（P1-R1）
            while let Some(res) = final_tasks.try_join_next() {
                if res.is_err() {
                    shared_c.lock().unwrap().had_error = true;
                }
            }
            while partial_tasks.try_join_next().is_some() {}

            let stopping = stop_c.load(Ordering::SeqCst);
            if discard_c.load(Ordering::SeqCst) {
                final_tasks.abort_all();
                partial_tasks.abort_all();
                break;
            }
            let paused_now = clock.is_paused();
            let just_paused = paused_now && !was_paused;
            was_paused = paused_now;

            let can_partial = has_local_sv && !stopping && !paused_now && !partial_busy.load(Ordering::Relaxed);
            let mut finals = Vec::new();
            let mut partial_reqs = Vec::new();

            if !paused_now || stopping {
                let mut sys_rms = 0.0f32;
                if let Some(d) = sys_det.as_mut() {
                    let (f, p) = d.step(0.0, can_partial);
                    sys_rms = d.recent_rms;
                    finals.extend(f);
                    if let Some(pc) = p {
                        partial_reqs.push(pc);
                    }
                }
                if let Some(d) = mic_det.as_mut() {
                    let (f, p) = d.step(sys_rms, can_partial);
                    finals.extend(f);
                    if let Some(pc) = p {
                        partial_reqs.push(pc);
                    }
                }
            }

            if stopping || just_paused {
                if let Some(d) = sys_det.as_mut() {
                    if let Some(f) = d.flush() {
                        finals.push(f);
                    }
                }
                if let Some(d) = mic_det.as_mut() {
                    if let Some(f) = d.flush() {
                        finals.push(f);
                    }
                }
                let mut g = shared_c.lock().unwrap();
                if !g.partials.is_empty() {
                    g.partials.clear();
                    drop(g);
                    emit_snapshot(&app, &shared_c);
                }
            }

            // 派发定稿任务（不阻塞下一轮 80ms 切句循环！）
            for chunk in finals {
                let sem = final_sem.clone();
                let base_f = base.clone();
                let s_f = s.clone();
                let w_f = whisper.clone();
                let sv_f = sense_voice.clone();
                let shared_f = shared_c.clone();
                let app_f = app.clone();
                let discard_f = discard_c.clone();
                let spk = chunk.speaker.clone();
                let chunk_start = chunk.offset_secs;

                final_tasks.spawn(async move {
                    let Ok(_permit) = sem.acquire_owned().await else { return };
                    if discard_f.load(Ordering::SeqCst) {
                        return;
                    }
                    match transcribe_final_chunk(&base_f, &s_f, &w_f, &sv_f, chunk).await {
                        Ok(segs) => {
                            let mut g = shared_f.lock().unwrap();
                            g.error = None;
                            // 若草稿仍属于已定稿的同一句（start 相近），清除该旧草稿
                            g.partials.retain(|p| !(p.speaker == spk && (p.start - chunk_start).abs() < 1.0));
                            if !segs.is_empty() {
                                g.segments.extend(segs);
                                g.segments
                                    .sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
                            }
                        }
                        Err(e) => {
                            let mut g = shared_f.lock().unwrap();
                            g.error = Some(e.to_string());
                            g.had_error = true;
                        }
                    }
                    if discard_f.load(Ordering::SeqCst) {
                        return;
                    }
                    emit_snapshot(&app_f, &shared_f);
                });
            }

            // 派发轻量无阻塞本地流式草稿任务（纳入 partial_tasks 统一取消，不堆积、不泄漏）
            if can_partial && !partial_reqs.is_empty() {
                partial_busy.store(true, Ordering::Relaxed);
                let busy_flag = partial_busy.clone();
                let base_p = base.clone();
                let s_p = s.clone();
                let sv_p = sense_voice.clone();
                let shared_p = shared_c.clone();
                let app_p = app.clone();
                let stop_p = stop_c.clone();
                let discard_p = discard_c.clone();
                let clock_p = clock.clone();

                partial_tasks.spawn(async move {
                    for chunk in partial_reqs {
                        if stop_p.load(Ordering::SeqCst) || discard_p.load(Ordering::SeqCst) || clock_p.is_paused() {
                            break;
                        }
                        let spk = chunk.speaker.clone();
                        if let Some(partial) = transcribe_partial_fast(&base_p, &s_p, &sv_p, chunk).await {
                            if stop_p.load(Ordering::SeqCst) || discard_p.load(Ordering::SeqCst) || clock_p.is_paused() {
                                break;
                            }
                            let mut g = shared_p.lock().unwrap();
                            // 仅当该片段尚未被更晚的正式定稿覆盖时才展示草稿
                            let covered = g
                                .segments
                                .iter()
                                .any(|seg| seg.speaker == spk && seg.end > partial.start + 0.3);
                            if !covered {
                                g.partials.retain(|p| p.speaker != spk);
                                g.partials.push(partial);
                                drop(g);
                                emit_snapshot(&app_p, &shared_p);
                            }
                        }
                    }
                    busy_flag.store(false, Ordering::Relaxed);
                });
            }

            if stopping {
                // 停止时立即取消在途草稿任务，并等待所有在途定稿转写收尾完毕（检测 JoinError 防止静默丢段）
                partial_tasks.abort_all();
                while let Some(res) = final_tasks.join_next().await {
                    if res.is_err() {
                        shared_c.lock().unwrap().had_error = true;
                    }
                }
                let mut g = shared_c.lock().unwrap();
                g.partials.clear();
                drop(g);
                if !discard_c.load(Ordering::SeqCst) {
                    emit_snapshot(&app, &shared_c);
                }
                break;
            }

            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    });

    LiveSession { stop_flag, discard_flag, shared, task: Some(task) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immediate_speech_at_zero_is_not_swallowed_as_noise() {
        // 关键回归测试：刚点开始录音第 0.0 秒立刻开始说话，绝不能被误学成底噪吞掉！
        let rate = 48_000u32;
        let total = rate as usize * 3;
        let mut raw = Vec::with_capacity(total);
        for i in 0..total {
            let t = i as f32 / rate as f32;
            let voice = if t < 1.8 {
                0.025 * (2.0 * std::f32::consts::PI * 300.0 * t).sin()
            } else {
                0.001 * (2.0 * std::f32::consts::PI * 50.0 * t).sin()
            };
            raw.push(voice);
        }

        let buf = Arc::new(Mutex::new(Vec::<f32>::new()));
        let mut det = TrackDetector::new(LiveTrack { buf: buf.clone(), rate }, Some("me".into()), false);

        let mut finals = Vec::new();
        let mut partials = 0usize;
        for chunk in raw.chunks(rate as usize / 12) {
            buf.lock().unwrap().extend_from_slice(chunk);
            let (f, p) = det.step(0.0, true);
            finals.extend(f);
            if p.is_some() {
                partials += 1;
            }
        }
        assert!(partials >= 2, "should stream partials within ~0.3s, got {partials}");
        assert_eq!(finals.len(), 1, "should finalize immediate speech without swallowing, got {}", finals.len());
        assert!(finals[0].offset_secs < 0.1, "speech at t=0 must start near 0.0s, got {}", finals[0].offset_secs);
    }

    #[test]
    fn stream_resampler_and_detector_cut_quiet_utterance() {
        let rate = 48_000u32;
        let total = rate as usize * 4;
        let mut raw = Vec::with_capacity(total);
        for i in 0..total {
            let t = i as f32 / rate as f32;
            let hum = 0.008 * (2.0 * std::f32::consts::PI * 50.0 * t).sin();
            let voice = if (1.0..3.0).contains(&t) {
                0.015 * (2.0 * std::f32::consts::PI * 320.0 * t).sin()
            } else {
                0.0
            };
            raw.push(hum + voice);
        }

        let buf = Arc::new(Mutex::new(Vec::<f32>::new()));
        let mut det = TrackDetector::new(LiveTrack { buf: buf.clone(), rate }, Some("me".into()), false);

        let mut finals = Vec::new();
        for chunk in raw.chunks(rate as usize / 10) {
            buf.lock().unwrap().extend_from_slice(chunk);
            let (f, _) = det.step(0.0, false);
            finals.extend(f);
        }
        if let Some(f) = det.flush() {
            finals.push(f);
        }
        assert_eq!(finals.len(), 1, "should emit exactly 1 finalized utterance");
        let u = &finals[0];
        assert!(u.offset_secs <= 1.15, "lead padding should preserve utterance start, got {}", u.offset_secs);
        let dur = u.samples.len() as f64 / SR as f64;
        assert!(dur >= 1.8 && dur <= 3.0, "utterance duration should match ~2s speech, got {dur:.2}s");
    }

    #[test]
    fn live_finish_result_completeness_rejects_timeout_and_errors() {
        let seg = Segment::new(0.0, 2.0, "测试句子".into());
        assert!(is_live_result_complete(&LiveFinishResult {
            segments: vec![seg.clone()],
            timed_out: false,
            had_error: false,
        }));
        assert!(!is_live_result_complete(&LiveFinishResult {
            segments: vec![seg.clone()],
            timed_out: true,
            had_error: false,
        }));
        assert!(!is_live_result_complete(&LiveFinishResult {
            segments: vec![seg],
            timed_out: false,
            had_error: true,
        }));
        assert!(!is_live_result_complete(&LiveFinishResult {
            segments: vec![],
            timed_out: false,
            had_error: false,
        }));
    }

    #[tokio::test]
    async fn live_session_finish_marks_had_error_when_task_panics_despite_existing_segments() {
        // 回归测试（P1-R1）：已有成功片段，但主任务异常退出（JoinError）时，finish 必须标记 had_error=true 且不判完整
        let shared = Arc::new(Mutex::new(LiveShared {
            segments: vec![Segment::new(0.0, 2.0, "前面已成功转写的句子".into())],
            partials: vec![],
            error: None,
            had_error: false,
        }));
        let handle = tauri::async_runtime::spawn(async {
            panic!("模拟实时转写任务意外崩溃");
        });
        let session = LiveSession {
            stop_flag: Arc::new(AtomicBool::new(false)),
            discard_flag: Arc::new(AtomicBool::new(false)),
            shared,
            task: Some(handle),
        };
        let res = session.finish(false).await;
        assert!(!res.segments.is_empty());
        assert!(res.had_error, "任务 panic 返回 JoinError 时必须标记 had_error=true");
        assert!(!is_live_result_complete(&res), "异常退出的实时转写绝不能跳过离线全量转写");
    }
}
