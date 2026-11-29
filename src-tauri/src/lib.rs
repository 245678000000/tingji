mod audio;
mod diarize;
mod live;
mod llm;
pub mod mcp;
mod models;
mod recorder;
mod secrets;
mod settings;
mod store;
mod transcribe;

use settings::Settings;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use store::Transcript;
use tauri::{AppHandle, Emitter, Manager, State};

pub struct AppState {
    base: PathBuf,
    downloads: models::Downloads,
    recorder: recorder::RecorderState,
    live: std::sync::Mutex<Option<live::LiveSession>>,
    whisper: Arc<transcribe::WhisperCache>,
    sense_voice: Arc<transcribe::SenseVoiceCache>,
    /// 同一时间只跑一个转写任务，避免 GPU/内存争用。
    job_lock: tokio::sync::Mutex<()>,
}

type Res<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn now_title(prefix: &str) -> String {
    format!("{prefix} {}", chrono::Local::now().format("%Y-%m-%d %H:%M"))
}

/// 判断是否仍是系统自动生成的时间戳标题（用户尚未手动起名）。
fn is_default_title(title: &str) -> bool {
    let t = title.trim();
    for p in ["录音 ", "文件 "] {
        if let Some(rest) = t.strip_prefix(p) {
            // 形如 "2026-11-29 10:10"
            if rest.len() == 16 && rest.chars().nth(4) == Some('-') && rest.chars().nth(13) == Some(':') {
                return true;
            }
        }
    }
    false
}

fn emit_transcript(app: &AppHandle, t: &Transcript) {
    let _ = app.emit("transcript-updated", t);
}

fn update(app: &AppHandle, base: &PathBuf, t: &Transcript) {
    let _ = store::save(base, t);
    let s = settings::load(base);
    store::sync_export_markdown(&s.export_dir, t);
    emit_transcript(app, t);
}

#[derive(Clone, serde::Serialize)]
struct JobProgress {
    id: String,
    progress: i32,
}

// ---------- 设置 ----------

#[tauri::command]
fn get_settings(state: State<AppState>) -> Settings {
    settings::load(&state.base)
}

#[tauri::command]
fn save_settings(state: State<AppState>, settings: Settings) -> Res<()> {
    settings::save(&state.base, &settings).map_err(err)
}

#[tauri::command]
fn reset_summary_prompt() -> String {
    settings::DEFAULT_SUMMARY_PROMPT.to_string()
}

#[derive(serde::Serialize)]
struct SecretStatus {
    asr: bool,
    llm: bool,
}

#[tauri::command]
fn secret_status(state: State<AppState>) -> SecretStatus {
    SecretStatus {
        asr: secrets::get(&state.base, "asr").is_some(),
        llm: secrets::get(&state.base, "llm").is_some(),
    }
}

#[tauri::command]
fn set_secret(state: State<AppState>, name: String, value: String) -> Res<()> {
    if name != "asr" && name != "llm" {
        return Err("未知的密钥名".into());
    }
    secrets::set(&state.base, &name, value.trim()).map_err(err)
}

#[tauri::command]
async fn test_llm(state: State<'_, AppState>) -> Res<String> {
    let s = settings::load(&state.base);
    llm::chat(&s, secrets::get(&state.base, "llm"), "You are a helpful assistant.", "用一句话回复：连接成功。")
        .await
        .map_err(err)
}

// ---------- 模型 ----------

#[tauri::command]
fn list_models(state: State<AppState>) -> Vec<models::ModelStatus> {
    models::status(&state.base, &state.downloads)
}

#[tauri::command]
fn download_model(app: AppHandle, state: State<AppState>, id: String) -> Res<()> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut d = state.downloads.0.lock().unwrap();
        if d.contains_key(&id) {
            return Ok(());
        }
        d.insert(id.clone(), cancel.clone());
    }
    let base = state.base.clone();
    let mirror = settings::load(&base).download_mirror;
    tauri::async_runtime::spawn(async move {
        let _ = models::download(app.clone(), base, id.clone(), mirror, cancel).await;
        app.state::<AppState>().downloads.0.lock().unwrap().remove(&id);
    });
    Ok(())
}

#[tauri::command]
fn cancel_download(state: State<AppState>, id: String) {
    if let Some(c) = state.downloads.0.lock().unwrap().get(&id) {
        c.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
fn delete_model(state: State<AppState>, id: String) -> Res<()> {
    {
        let mut cache = state.whisper.0.lock().unwrap();
        if cache.as_ref().is_some_and(|(m, _)| *m == id) {
            *cache = None;
        }
    }
    if id == models::SENSE_VOICE_ID {
        *state.sense_voice.0.lock().unwrap() = None;
    }
    models::delete(&state.base, &id).map_err(err)
}

#[tauri::command]
fn open_data_dir(state: State<AppState>) -> String {
    state.base.to_string_lossy().to_string()
}

#[derive(serde::Serialize)]
struct McpInfo {
    config_json: String,
    claude_cmd: String,
}

#[tauri::command]
fn mcp_info() -> McpInfo {
    McpInfo {
        config_json: mcp::client_config_json(),
        claude_cmd: mcp::claude_code_cmd(),
    }
}

// ---------- 录音 ----------

#[tauri::command]
fn list_input_devices() -> Vec<String> {
    recorder::input_devices()
}

#[derive(serde::Serialize)]
struct RecordingStatus {
    paused: bool,
    source: recorder::Source,
    device: Option<String>,
    seconds: f64,
    live: bool,
    live_snapshot: Option<live::LiveSnapshot>,
}

#[tauri::command]
fn recording_status(state: State<AppState>) -> Option<RecordingStatus> {
    let rec_guard = state.recorder.0.lock().unwrap();
    let r = rec_guard.as_ref()?;
    let live_snap = state.live.lock().unwrap().as_ref().map(|l| l.snapshot());
    Some(RecordingStatus {
        paused: r.clock.is_paused(),
        source: r.source,
        device: r.device.clone(),
        seconds: r.clock.active_secs(),
        live: live_snap.is_some(),
        live_snapshot: live_snap,
    })
}

#[tauri::command]
fn start_recording(
    app: AppHandle,
    state: State<AppState>,
    source: recorder::Source,
    device: Option<String>,
    live: Option<bool>,
) -> Res<()> {
    let mut slot = state.recorder.0.lock().unwrap();
    if slot.is_some() {
        return Err("已经在录音了".into());
    }
    let rec = recorder::start(app.clone(), source, device).map_err(err)?;
    let mut live_slot = state.live.lock().unwrap();
    if live.unwrap_or(false) {
        *live_slot = Some(live::start_session(
            app,
            state.base.clone(),
            state.whisper.clone(),
            state.sense_voice.clone(),
            rec.clock.clone(),
            rec.mic_live.clone(),
            rec.sys_live.clone(),
        ));
    } else {
        *live_slot = None;
    }
    *slot = Some(rec);
    Ok(())
}

#[tauri::command]
fn pause_recording(state: State<AppState>, paused: bool) {
    if let Some(r) = state.recorder.0.lock().unwrap().as_ref() {
        r.clock.set_paused(paused);
    }
}

#[tauri::command]
async fn stop_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    discard: bool,
    title: Option<String>,
) -> Res<Option<Transcript>> {
    // 严格在同步块内取出并释放锁，绝不跨 .await 持有 MutexGuard
    let (rec, live_sess) = {
        let rec = state.recorder.0.lock().unwrap().take().ok_or("当前没有在录音")?;
        let live_sess = state.live.lock().unwrap().take();
        (rec, live_sess)
    };
    let captured = tokio::task::spawn_blocking(move || rec.stop())
        .await
        .map_err(err)?
        .map_err(err)?;
    let mut live_segments = match live_sess {
        Some(sess) => sess.finish(discard).await,
        None => vec![],
    };
    if discard {
        return Ok(None);
    }
    let to16 = |t: Option<recorder::Track>| t.map(|(s, r)| audio::resample(&s, r, audio::TARGET_RATE));
    // 对麦克风轨先做高通去低频嗡鸣 + 轻声自适应增强，使回放清晰且双路混音电平平衡
    let mic = to16(captured.mic).map(|m| audio::enhance_speech(&m));
    let system = to16(captured.system);
    let samples = match (&mic, &system) {
        (Some(m), Some(s)) => recorder::mix(m, s),
        (Some(m), None) => m.clone(),
        (None, Some(s)) => s.clone(),
        (None, None) => vec![],
    };
    if samples.len() < audio::TARGET_RATE as usize / 2 {
        return Err("录音太短".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let dir = state.base.join("recordings");
    std::fs::create_dir_all(&dir).map_err(err)?;
    let path = dir.join(format!("{id}.wav"));
    audio::write_wav_16k(&path, &samples).map_err(err)?;
    // 两路都录时分别保存，供以后区分「我」和「对方」及独立分轨导出。
    let mut tracks = vec![];
    if let (Some(m), Some(s)) = (&mic, &system) {
        for (name, data) in [("mic", m), ("system", s)] {
            let p = dir.join(format!("{id}.{name}.wav"));
            audio::write_wav_16k(&p, data).map_err(err)?;
            tracks.push(p.to_string_lossy().to_string());
        }
    }
    let final_title = title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| now_title("录音"));
    let duration = samples.len() as f64 / audio::TARGET_RATE as f64;
    let s = settings::load(&state.base);

    if !live_segments.is_empty() {
        let engine = engine_label(&s);
        let speakers = diarize::finalize(&mut live_segments);
        let has_diarize_model = models::is_downloaded(&state.base, models::DIARIZE_ID);
        let need_refine = s.diarize
            && has_diarize_model
            && (tracks.is_empty() || live_segments.iter().any(|seg| seg.speaker.as_deref() == Some("other")));

        let t = Transcript {
            id,
            title: final_title,
            created_at: chrono::Local::now().to_rfc3339(),
            source: "recording".into(),
            audio_path: path.to_string_lossy().to_string(),
            duration,
            status: "done".into(),
            error: None,
            engine,
            segments: live_segments,
            summary: None,
            tracks,
            speakers,
        };
        update(&app, &state.base, &t);
        if need_refine {
            spawn_job(app, t.id.clone(), JobMode::RefineAndPostProcess);
        } else if s.auto_summary || (s.auto_title && is_default_title(&t.title)) {
            spawn_job(app, t.id.clone(), JobMode::PostProcessOnly);
        }
        return Ok(Some(t));
    }

    let t = Transcript {
        id,
        title: final_title,
        created_at: chrono::Local::now().to_rfc3339(),
        source: "recording".into(),
        audio_path: path.to_string_lossy().to_string(),
        duration,
        status: "queued".into(),
        error: None,
        engine: String::new(),
        segments: vec![],
        summary: None,
        tracks,
        speakers: vec![],
    };
    update(&app, &state.base, &t);
    spawn_job(app, t.id.clone(), JobMode::Full);
    Ok(Some(t))
}

// ---------- 文件 ----------

#[tauri::command]
fn import_files(app: AppHandle, state: State<AppState>, paths: Vec<String>) -> Res<Vec<Transcript>> {
    let mut out = vec![];
    for p in paths {
        let pb = PathBuf::from(&p);
        let title = pb.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| now_title("文件"));
        let t = Transcript {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            created_at: chrono::Local::now().to_rfc3339(),
            source: "file".into(),
            audio_path: p,
            duration: 0.0,
            status: "queued".into(),
            error: None,
            engine: String::new(),
            segments: vec![],
            summary: None,
            tracks: vec![],
            speakers: vec![],
        };
        update(&app, &state.base, &t);
        spawn_job(app.clone(), t.id.clone(), JobMode::Full);
        out.push(t);
    }
    Ok(out)
}

// ---------- 转录记录 ----------

#[tauri::command]
fn list_transcripts(state: State<AppState>) -> Vec<Transcript> {
    store::list(&state.base)
}

#[tauri::command]
fn get_transcript(state: State<AppState>, id: String) -> Res<Transcript> {
    store::load(&state.base, &id).map_err(err)
}

#[tauri::command]
fn delete_transcript(state: State<AppState>, id: String) -> Res<()> {
    store::delete(&state.base, &id).map_err(err)
}

#[tauri::command]
fn rename_transcript(app: AppHandle, state: State<AppState>, id: String, title: String) -> Res<()> {
    let mut t = store::load(&state.base, &id).map_err(err)?;
    t.title = title;
    update(&app, &state.base, &t);
    Ok(())
}

#[tauri::command]
async fn ai_rename_transcript(app: AppHandle, state: State<'_, AppState>, id: String) -> Res<String> {
    let base = state.base.clone();
    let t = store::load(&base, &id).map_err(err)?;
    if t.segments.is_empty() {
        return Err("这条记录还没有转录文字，暂时无法自动命名".into());
    }
    let s = settings::load(&base);
    let new_title = llm::generate_title(&s, secrets::get(&base, "llm"), &t.segments, &t.speakers)
        .await
        .map_err(err)?;
    let mut latest = store::load(&base, &id).map_err(err)?;
    latest.title = new_title.clone();
    update(&app, &base, &latest);
    Ok(new_title)
}

#[tauri::command]
fn update_segment(app: AppHandle, state: State<AppState>, id: String, index: usize, text: String) -> Res<()> {
    let mut t = store::load(&state.base, &id).map_err(err)?;
    let seg = t.segments.get_mut(index).ok_or("段落不存在")?;
    seg.text = text;
    update(&app, &state.base, &t);
    Ok(())
}

#[tauri::command]
fn update_summary(app: AppHandle, state: State<AppState>, id: String, summary: String) -> Res<()> {
    let mut t = store::load(&state.base, &id).map_err(err)?;
    t.summary = Some(summary);
    update(&app, &state.base, &t);
    Ok(())
}

#[tauri::command]
fn rename_speaker(app: AppHandle, state: State<AppState>, id: String, speaker: String, name: String) -> Res<()> {
    let mut t = store::load(&state.base, &id).map_err(err)?;
    let sp = t.speakers.iter_mut().find(|s| s.id == speaker).ok_or("说话人不存在")?;
    sp.name = name.trim().to_string();
    update(&app, &state.base, &t);
    Ok(())
}

/// 把某一句改派给某个说话人；speaker 为 "new" 时新建一个说话人。
#[tauri::command]
fn set_segment_speaker(app: AppHandle, state: State<AppState>, id: String, index: usize, speaker: String) -> Res<()> {
    let mut t = store::load(&state.base, &id).map_err(err)?;
    let target = if speaker == "new" {
        let n = (1..).find(|n| !t.speakers.iter().any(|s| s.id == format!("x{n}"))).unwrap();
        let sp = store::Speaker { id: format!("x{n}"), name: format!("新说话人 {n}") };
        t.speakers.push(sp.clone());
        sp.id
    } else {
        if !t.speakers.iter().any(|s| s.id == speaker) {
            return Err("说话人不存在".into());
        }
        speaker
    };
    t.segments.get_mut(index).ok_or("段落不存在")?.speaker = Some(target);
    // 去掉已经没有段落的说话人
    let used: Vec<String> = t.segments.iter().filter_map(|s| s.speaker.clone()).collect();
    t.speakers.retain(|s| used.contains(&s.id));
    update(&app, &state.base, &t);
    Ok(())
}

#[tauri::command]
fn retranscribe(app: AppHandle, id: String) {
    spawn_job(app, id, JobMode::Full);
}

#[tauri::command]
fn resummarize(app: AppHandle, id: String) {
    spawn_job(app, id, JobMode::ForceSummarize);
}

#[tauri::command]
fn save_text_file(path: String, content: String) -> Res<()> {
    std::fs::write(path, content).map_err(err)
}

#[tauri::command]
fn export_audio(src_path: String, dest_path: String) -> Res<()> {
    let src = PathBuf::from(&src_path);
    if !src.exists() {
        return Err("原始音频文件不存在或已被移动".into());
    }
    if let Some(parent) = PathBuf::from(&dest_path).parent() {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    std::fs::copy(&src, &dest_path).map(|_| ()).map_err(err)
}

// ---------- 处理流水线 ----------

#[derive(Clone, Copy, PartialEq)]
enum JobMode {
    /// 完整离线转写 + 区分说话人 + 自动后处理（总结/命名）
    Full,
    /// 实时转写已有全文：后台补做说话人聚类并回填 + 自动后处理
    RefineAndPostProcess,
    /// 已有全文且无需说话人精修：仅按配置自动总结/命名
    PostProcessOnly,
    /// 用户手动点击「生成/重新生成总结」：无视 auto_summary 开关强制生成总结
    ForceSummarize,
}

fn engine_label(s: &Settings) -> String {
    if s.asr_engine == "api" {
        format!("API · {}", s.asr_api_model)
    } else {
        format!("本地 · {}", s.local_model)
    }
}

fn spawn_job(app: AppHandle, id: String, mode: JobMode) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = run_job(&app, &id, mode).await {
            let state = app.state::<AppState>();
            if let Ok(mut t) = store::load(&state.base, &id) {
                t.status = "error".into();
                t.error = Some(e.to_string());
                update(&app, &state.base, &t);
            }
        }
    });
}

struct TurnPlan {
    turns: Vec<diarize::Turn>,
    mic: Vec<f32>,
    sys: Vec<f32>,
}

/// 规划语音活动分段与说话人归属。
/// 单路单人或关闭说话人区分时，仍保留语音活动区间（speaker 置空），过滤大段静音底噪以防 Whisper 漏识或幻觉。
fn plan_turns(base: &PathBuf, s: &Settings, mixed: &[f32], tracks: &[String], duration: f64) -> anyhow::Result<Option<TurnPlan>> {
    let seg_path = models::file_path(base, models::DIARIZE_SEGMENTATION);
    let emb_path = models::file_path(base, models::DIARIZE_EMBEDDING);
    let m = diarize::Models { segmentation: &seg_path, embedding: &emb_path };
    let has_diarize_model = models::is_downloaded(base, models::DIARIZE_ID);
    let models_opt = (s.diarize && has_diarize_model).then_some(&m);

    if tracks.len() == 2 {
        // 两路录音始终能区分「我 / 对方」；对麦克风与系统轨先做语音增强保证远场轻声也能检出
        let raw_mic = audio::decode_to_16k_mono(std::path::Path::new(&tracks[0]))?;
        let raw_sys = audio::decode_to_16k_mono(std::path::Path::new(&tracks[1]))?;
        let mic = audio::enhance_speech(&raw_mic);
        let sys = audio::enhance_speech(&raw_sys);
        // 即使设置里关闭了多人细分，若已下载 pyannote 模型仍可用于辅助麦克风轻声语音检测
        let dual_model = if s.diarize {
            models_opt
        } else {
            has_diarize_model.then_some(&m)
        };
        let mut turns = diarize::plan(diarize::dual(&mic, &sys, dual_model, if s.diarize { s.num_speakers } else { 1 })?, duration);
        if !s.diarize {
            for t in &mut turns {
                if t.speaker.starts_with("other-") {
                    t.speaker = "other".into();
                }
            }
        }
        return Ok(Some(TurnPlan { turns, mic, sys }));
    }

    // 单路录音 / 导入文件：优先使用已安装的 pyannote 提取语音时段，否则使用内置自适应迟滞 VAD
    let mut turns = if has_diarize_model {
        let raw_turns = diarize::single(mixed, &m, if s.diarize { s.num_speakers } else { 1 })?;
        let distinct: std::collections::BTreeSet<&str> = raw_turns.iter().map(|t| t.speaker.as_str()).collect();
        let show_speaker = s.diarize && distinct.len() >= 2;
        let mut planned = diarize::plan(raw_turns, duration);
        if !show_speaker {
            for t in &mut planned {
                t.speaker.clear();
            }
            // 不区分说话人时再把相邻短停顿（< 2.2s）合并得更连贯，给 Whisper 完整整句上下文
            planned = diarize::plan_with(planned, duration, 2.2, 0.25, 0.45);
        }
        planned
    } else {
        vec![]
    };

    if turns.is_empty() {
        turns = diarize::plan_with(diarize::vad_turns(mixed), duration, 2.2, 0.25, 0.45);
    }

    Ok(Some(TurnPlan { turns, mic: vec![], sys: vec![] }))
}

/// 按发言时段切出音频片段：我→麦克风轨，对方→系统声音轨，单路→混音。
fn build_pieces<'a>(
    turns: &[diarize::Turn],
    mixed: &'a [f32],
    mic: &'a [f32],
    sys: &'a [f32],
) -> Vec<transcribe::Piece<'a>> {
    let n = |sec: f64| (sec * audio::TARGET_RATE as f64) as usize;
    turns
        .iter()
        .filter_map(|t| {
            let src = match t.source {
                diarize::Source::Mic => mic,
                diarize::Source::System => sys,
                diarize::Source::Mixed => mixed,
            };
            let (a, b) = (n(t.start).min(src.len()), n(t.end).min(src.len()));
            let speaker = (!t.speaker.is_empty()).then(|| t.speaker.clone());
            (b > a).then(|| transcribe::Piece { offset: t.start, samples: &src[a..b], speaker })
        })
        .collect()
}

/// 仅对实时转写产出的段落做轻量声纹聚类与说话人标签回填，不重跑语音识别。
fn refine_live_speakers(base: &PathBuf, s: &Settings, t: &mut Transcript) -> anyhow::Result<()> {
    if !s.diarize || !models::is_downloaded(base, models::DIARIZE_ID) || t.segments.is_empty() {
        return Ok(());
    }
    let seg_path = models::file_path(base, models::DIARIZE_SEGMENTATION);
    let emb_path = models::file_path(base, models::DIARIZE_EMBEDDING);
    let m = diarize::Models { segmentation: &seg_path, embedding: &emb_path };

    if t.tracks.len() == 2 {
        let raw_sys = audio::decode_to_16k_mono(std::path::Path::new(&t.tracks[1]))?;
        let sys = audio::enhance_speech(&raw_sys);
        let n_other = if s.num_speakers > 1 { s.num_speakers - 1 } else { -1 };
        let clusters = diarize::cluster(&m, &sys, n_other)?;
        let distinct: std::collections::BTreeSet<i32> = clusters.iter().map(|c| c.2).collect();
        if distinct.len() > 1 {
            let sub_turns: Vec<diarize::Turn> = clusters
                .into_iter()
                .map(|(st, en, k)| diarize::Turn {
                    start: st,
                    end: en,
                    speaker: format!("other-{k}"),
                    source: diarize::Source::System,
                })
                .collect();
            t.speakers = diarize::assign_speakers(&mut t.segments, &sub_turns, Some("other"));
        }
    } else {
        let raw = audio::decode_to_16k_mono(std::path::Path::new(&t.audio_path))?;
        let mixed = audio::enhance_speech(&raw);
        let turns = diarize::single(&mixed, &m, s.num_speakers)?;
        let distinct: std::collections::BTreeSet<&str> = turns.iter().map(|x| x.speaker.as_str()).collect();
        if distinct.len() >= 2 {
            t.speakers = diarize::assign_speakers(&mut t.segments, &turns, None);
        }
    }
    Ok(())
}

async fn run_job(app: &AppHandle, id: &str, mode: JobMode) -> anyhow::Result<()> {
    let state = app.state::<AppState>();
    let base = state.base.clone();
    let s = settings::load(&base);

    match mode {
        JobMode::Full => {
            let _guard = state.job_lock.lock().await;
            let mut t = store::load(&base, id)?;
            t.status = "transcribing".into();
            t.error = None;
            t.engine = engine_label(&s);
            update(app, &base, &t);

            let path = PathBuf::from(&t.audio_path);
            let samples = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<f32>> {
                let raw = audio::decode_to_16k_mono(&path)?;
                Ok(audio::enhance_speech(&raw))
            })
            .await??;
            t.duration = samples.len() as f64 / audio::TARGET_RATE as f64;

            // 1) 区分说话人，得到每个人的发言时段
            t.status = "diarizing".into();
            update(app, &base, &t);
            let samples = Arc::new(samples);
            let (b2, s2, tracks, duration, mixed) = (base.clone(), s.clone(), t.tracks.clone(), t.duration, samples.clone());
            let plan = tokio::task::spawn_blocking(move || plan_turns(&b2, &s2, &mixed, &tracks, duration)).await?;
            let (turns, mic, sys, diar_err) = match plan {
                Ok(Some(p)) => (p.turns, p.mic, p.sys, None),
                Ok(None) => (vec![], vec![], vec![], None),
                Err(e) => {
                    let fallback = diarize::plan_with(diarize::vad_turns(&samples), t.duration, 2.2, 0.25, 0.45);
                    (fallback, vec![], vec![], Some(format!("区分说话人失败，已按不区分处理：{e}")))
                }
            };

            // 2) 按时段切出音频片段（我→麦克风轨，对方→系统声音轨），逐段转写
            t.status = "transcribing".into();
            update(app, &base, &t);
            let progress: transcribe::Progress = {
                let app = app.clone();
                let id = id.to_string();
                Arc::new(move |p: i32| {
                    let _ = app.emit("transcribe-progress", JobProgress { id: id.clone(), progress: p });
                })
            };
            let mut segments = if s.asr_engine == "api" {
                let pieces = build_pieces(&turns, &samples, &mic, &sys);
                transcribe::api(&s, secrets::get(&base, "asr"), &pieces, progress).await?
            } else if s.local_model == models::SENSE_VOICE_ID {
                let cache = state.sense_voice.clone();
                let model_path = models::file_path(&base, models::SENSE_VOICE_MODEL);
                let tokens_path = models::file_path(&base, models::SENSE_VOICE_TOKENS);
                let (s2, turns2, samples2) = (s.clone(), turns.clone(), samples.clone());
                tokio::task::spawn_blocking(move || {
                    let pieces = build_pieces(&turns2, &samples2, &mic, &sys);
                    transcribe::sense_voice(&cache, model_path, tokens_path, &s2, &pieces, progress)
                })
                .await??
            } else {
                let cache = state.whisper.clone();
                let model_path = models::model_path(&base, &s.local_model);
                let (s2, turns2, samples2) = (s.clone(), turns.clone(), samples.clone());
                tokio::task::spawn_blocking(move || {
                    let pieces = build_pieces(&turns2, &samples2, &mic, &sys);
                    transcribe::local(&cache, model_path, &s2.local_model, &s2, &pieces, progress)
                })
                .await??
            };
            t.speakers = if turns.is_empty() { vec![] } else { diarize::finalize(&mut segments) };
            t.segments = segments;
            t.error = diar_err;
            t.status = "done".into();
            update(app, &base, &t);
        }
        JobMode::RefineAndPostProcess => {
            let _guard = state.job_lock.lock().await;
            let mut t = store::load(&base, id)?;
            t.status = "diarizing".into();
            update(app, &base, &t);

            let (b2, s2, mut t2) = (base.clone(), s.clone(), t.clone());
            let refine_res = tokio::task::spawn_blocking(move || -> anyhow::Result<Transcript> {
                refine_live_speakers(&b2, &s2, &mut t2)?;
                Ok(t2)
            })
            .await?;

            match refine_res {
                Ok(refined) => {
                    t.speakers = refined.speakers;
                    t.segments = refined.segments;
                    t.error = None;
                }
                Err(e) => {
                    t.error = Some(format!("说话人区分失败，已保留实时转录结果：{e}"));
                }
            }
            t.status = "done".into();
            update(app, &base, &t);
        }
        JobMode::PostProcessOnly | JobMode::ForceSummarize => {}
    }

    let mut t = store::load(&base, id)?;
    if t.segments.is_empty() {
        return Ok(());
    }
    let force_summary = mode == JobMode::ForceSummarize;
    if !force_summary && !s.auto_summary {
        // 关闭了自动总结但开启了自动命名（且用户未手动命名）时，后台尝试用 AI 起标题；没配模型失败时静默保持原名
        if s.auto_title && is_default_title(&t.title) {
            if let Ok(new_title) = llm::generate_title(&s, secrets::get(&base, "llm"), &t.segments, &t.speakers).await {
                if let Ok(mut cur) = store::load(&base, id) {
                    if is_default_title(&cur.title) {
                        cur.title = new_title;
                        update(app, &base, &cur);
                    }
                }
            }
        }
        return Ok(());
    }

    t.status = "summarizing".into();
    t.error = None;
    update(app, &base, &t);

    let key = secrets::get(&base, "llm");
    let need_title = s.auto_title && is_default_title(&t.title);
    let (sum_res, title_opt) = if need_title {
        let (sr, tr) = tokio::join!(
            llm::summarize(&s, key.clone(), &t.segments, &t.speakers),
            llm::generate_title(&s, key, &t.segments, &t.speakers),
        );
        (sr, tr.ok())
    } else {
        (llm::summarize(&s, key, &t.segments, &t.speakers).await, None)
    };

    // 重新读取一次，防止在总结等待期间用户已经手动编辑了标题或段落
    if let Ok(latest) = store::load(&base, id) {
        t.title = latest.title;
        t.segments = latest.segments;
        t.speakers = latest.speakers;
    }
    if let Some(new_title) = title_opt {
        if is_default_title(&t.title) {
            t.title = new_title;
        }
    }

    match sum_res {
        Ok(sum) => {
            t.summary = Some(sum);
            t.status = "done".into();
            t.error = None;
            update(app, &base, &t);
            Ok(())
        }
        Err(e) => {
            // 转录已完成，总结失败只记录错误，不丢转录。
            t.status = "done".into();
            t.error = Some(format!("总结失败：{e}"));
            update(app, &base, &t);
            Ok(())
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if mcp::try_run_from_args(std::env::args()) {
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let base = app.path().app_data_dir()?;
            std::fs::create_dir_all(&base)?;
            // 上次退出时没跑完的任务标记为中断。
            for mut t in store::list(&base) {
                if matches!(t.status.as_str(), "queued" | "transcribing" | "diarizing" | "summarizing") {
                    t.status = "error".into();
                    t.error = Some("上次处理被中断，可点击「重新转写」".into());
                    let _ = store::save(&base, &t);
                }
            }
            let whisper = Arc::new(transcribe::WhisperCache::default());
            let sense_voice = Arc::new(transcribe::SenseVoiceCache::default());
            // 启动时后台异步预热已下载的本地语音模型，首次点击录音 0 秒冷启动
            live::warmup_models(base.clone(), whisper.clone(), sense_voice.clone());
            app.manage(AppState {
                base,
                downloads: Default::default(),
                recorder: Default::default(),
                live: Default::default(),
                whisper,
                sense_voice,
                job_lock: Default::default(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            reset_summary_prompt,
            secret_status,
            set_secret,
            test_llm,
            list_models,
            download_model,
            cancel_download,
            delete_model,
            open_data_dir,
            mcp_info,
            list_input_devices,
            recording_status,
            start_recording,
            pause_recording,
            stop_recording,
            import_files,
            list_transcripts,
            get_transcript,
            delete_transcript,
            rename_transcript,
            ai_rename_transcript,
            update_segment,
            update_summary,
            rename_speaker,
            set_segment_speaker,
            retranscribe,
            resummarize,
            save_text_file,
            export_audio,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(k: &str) -> String {
        std::env::var(k).unwrap_or_else(|_| panic!("missing env {k}"))
    }

    fn transcribe_all(pieces: &[transcribe::Piece]) -> Vec<store::Segment> {
        let mut s = Settings::default();
        s.language = "zh".into();
        let progress: transcribe::Progress = Arc::new(|_| {});
        if let Ok(sv_dir) = std::env::var("TINGJI_SENSE_VOICE_DIR") {
            let dir = PathBuf::from(sv_dir);
            let cache = transcribe::SenseVoiceCache::default();
            return transcribe::sense_voice(&cache, dir.join("model.int8.onnx"), dir.join("tokens.txt"), &s, pieces, progress)
                .unwrap();
        }
        let cache = transcribe::WhisperCache::default();
        transcribe::local(&cache, env("TINGJI_TEST_MODEL").into(), "test", &s, pieces, progress).unwrap()
    }

    fn print(mut segs: Vec<store::Segment>) {
        let speakers = diarize::finalize(&mut segs);
        println!("{}", llm::format_transcript(&segs, &speakers));
    }

    /// 单路：TINGJI_TEST_MODEL=ggml.bin TINGJI_TEST_AUDIO=a.wav [TINGJI_DIARIZE_DIR=dir]
    /// cargo test --lib local_pipeline -- --ignored --nocapture
    #[test]
    #[ignore]
    fn local_pipeline() {
        let raw = audio::decode_to_16k_mono(std::path::Path::new(&env("TINGJI_TEST_AUDIO"))).unwrap();
        let samples = audio::enhance_speech(&raw);
        let secs = samples.len() as f64 / 16000.0;
        let base_dir = match std::env::var("TINGJI_DIARIZE_DIR") {
            Ok(dir) => PathBuf::from(dir).parent().unwrap().parent().unwrap().to_path_buf(),
            Err(_) => PathBuf::new(),
        };
        let mut s = Settings::default();
        s.diarize = true;
        let plan = plan_turns(&base_dir, &s, &samples, &[], secs).unwrap().unwrap();
        let segs = transcribe_all(&build_pieces(&plan.turns, &samples, &plan.mic, &plan.sys));
        assert!(!segs.is_empty());
        print(segs);
    }

    /// 两路：TINGJI_TEST_MODEL=ggml.bin TINGJI_TEST_MIC=mic.wav TINGJI_TEST_SYS=sys.wav [TINGJI_DIARIZE_DIR=dir]
    #[test]
    #[ignore]
    fn dual_pipeline() {
        let mic = audio::enhance_speech(&audio::decode_to_16k_mono(std::path::Path::new(&env("TINGJI_TEST_MIC"))).unwrap());
        let sys = audio::enhance_speech(&audio::decode_to_16k_mono(std::path::Path::new(&env("TINGJI_TEST_SYS"))).unwrap());
        let mixed = recorder::mix(&mic, &sys);
        let secs = mixed.len() as f64 / 16000.0;
        let seg_path: Option<PathBuf> = std::env::var("TINGJI_DIARIZE_DIR").ok().map(|d| PathBuf::from(d));
        let (sp, ep);
        let models_opt = if let Some(d) = &seg_path {
            sp = d.join("segmentation.onnx");
            ep = d.join("embedding.onnx");
            Some(diarize::Models { segmentation: &sp, embedding: &ep })
        } else {
            None
        };
        let turns = diarize::plan(diarize::dual(&mic, &sys, models_opt.as_ref(), 0).unwrap(), secs);
        for t in &turns {
            println!("turn {:5.2}-{:5.2} {} {:?}", t.start, t.end, t.speaker, t.source);
        }
        let segs = transcribe_all(&build_pieces(&turns, &mixed, &mic, &sys));
        assert!(!segs.is_empty());
        print(segs);
    }
}
