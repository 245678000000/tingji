mod audio;
mod diarize;
mod llm;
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
    whisper: Arc<transcribe::WhisperCache>,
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

fn emit_transcript(app: &AppHandle, t: &Transcript) {
    let _ = app.emit("transcript-updated", t);
}

fn update(app: &AppHandle, base: &PathBuf, t: &Transcript) {
    let _ = store::save(base, t);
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
fn secret_status() -> SecretStatus {
    SecretStatus { asr: secrets::get("asr").is_some(), llm: secrets::get("llm").is_some() }
}

#[tauri::command]
fn set_secret(name: String, value: String) -> Res<()> {
    if name != "asr" && name != "llm" {
        return Err("未知的密钥名".into());
    }
    secrets::set(&name, value.trim()).map_err(err)
}

#[tauri::command]
async fn test_llm(state: State<'_, AppState>) -> Res<String> {
    let s = settings::load(&state.base);
    llm::chat(&s, secrets::get("llm"), "You are a helpful assistant.", "用一句话回复：连接成功。")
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
    let mut cache = state.whisper.0.lock().unwrap();
    if cache.as_ref().is_some_and(|(m, _)| *m == id) {
        *cache = None;
    }
    models::delete(&state.base, &id).map_err(err)
}

#[tauri::command]
fn open_data_dir(state: State<AppState>) -> String {
    state.base.to_string_lossy().to_string()
}

// ---------- 录音 ----------

#[tauri::command]
fn list_input_devices() -> Vec<String> {
    recorder::input_devices()
}

#[tauri::command]
fn start_recording(
    app: AppHandle,
    state: State<AppState>,
    source: recorder::Source,
    device: Option<String>,
) -> Res<()> {
    let mut slot = state.recorder.0.lock().unwrap();
    if slot.is_some() {
        return Err("已经在录音了".into());
    }
    *slot = Some(recorder::start(app, source, device).map_err(err)?);
    Ok(())
}

#[tauri::command]
fn pause_recording(state: State<AppState>, paused: bool) {
    if let Some(r) = state.recorder.0.lock().unwrap().as_ref() {
        r.clock.set_paused(paused);
    }
}

#[tauri::command]
fn stop_recording(app: AppHandle, state: State<AppState>, discard: bool) -> Res<Option<Transcript>> {
    let rec = state.recorder.0.lock().unwrap().take().ok_or("当前没有在录音")?;
    let captured = rec.stop().map_err(err)?;
    if discard {
        return Ok(None);
    }
    let to16 = |t: Option<recorder::Track>| t.map(|(s, r)| audio::resample(&s, r, audio::TARGET_RATE));
    let mic = to16(captured.mic);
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
    // 两路都录时分别保存，供以后区分「我」和「对方」。
    let mut tracks = vec![];
    if let (Some(m), Some(s)) = (&mic, &system) {
        for (name, data) in [("mic", m), ("system", s)] {
            let p = dir.join(format!("{id}.{name}.wav"));
            audio::write_wav_16k(&p, data).map_err(err)?;
            tracks.push(p.to_string_lossy().to_string());
        }
    }
    let t = Transcript {
        id,
        title: now_title("录音"),
        created_at: chrono::Local::now().to_rfc3339(),
        source: "recording".into(),
        audio_path: path.to_string_lossy().to_string(),
        duration: samples.len() as f64 / audio::TARGET_RATE as f64,
        status: "queued".into(),
        error: None,
        engine: String::new(),
        segments: vec![],
        summary: None,
        tracks,
        speakers: vec![],
    };
    update(&app, &state.base, &t);
    spawn_job(app, t.id.clone(), false);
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
        spawn_job(app.clone(), t.id.clone(), false);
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
    spawn_job(app, id, false);
}

#[tauri::command]
fn resummarize(app: AppHandle, id: String) {
    spawn_job(app, id, true);
}

#[tauri::command]
fn save_text_file(path: String, content: String) -> Res<()> {
    std::fs::write(path, content).map_err(err)
}

// ---------- 处理流水线 ----------

fn spawn_job(app: AppHandle, id: String, summary_only: bool) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = run_job(&app, &id, summary_only).await {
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

/// None：不区分说话人（关闭了，或单路录音且没有说话人模型）。
fn plan_turns(base: &PathBuf, s: &Settings, mixed: &[f32], tracks: &[String], duration: f64) -> anyhow::Result<Option<TurnPlan>> {
    let seg_path = models::file_path(base, models::DIARIZE_SEGMENTATION);
    let emb_path = models::file_path(base, models::DIARIZE_EMBEDDING);
    let m = diarize::Models { segmentation: &seg_path, embedding: &emb_path };
    let models_opt = (s.diarize && models::is_downloaded(base, models::DIARIZE_ID)).then_some(&m);

    if tracks.len() == 2 {
        // 两路录音始终能区分「我 / 对方」，不需要模型
        let mic = audio::decode_to_16k_mono(std::path::Path::new(&tracks[0]))?;
        let sys = audio::decode_to_16k_mono(std::path::Path::new(&tracks[1]))?;
        let turns = diarize::plan(diarize::dual(&mic, &sys, models_opt, s.num_speakers)?, duration);
        if turns.is_empty() {
            return Ok(None);
        }
        return Ok(Some(TurnPlan { turns, mic, sys }));
    }
    let Some(m) = models_opt else { return Ok(None) };
    let turns = diarize::plan(diarize::single(mixed, m, s.num_speakers)?, duration);
    // 只识别出一个人时，不标说话人
    let distinct: std::collections::BTreeSet<&str> = turns.iter().map(|t| t.speaker.as_str()).collect();
    if distinct.len() < 2 {
        return Ok(None);
    }
    Ok(Some(TurnPlan { turns, mic: vec![], sys: vec![] }))
}

/// 按发言时段切出音频片段：我→麦克风轨，对方→系统声音轨，单路→混音。没有时段时整段转写。
fn build_pieces<'a>(
    turns: &[diarize::Turn],
    mixed: &'a [f32],
    mic: &'a [f32],
    sys: &'a [f32],
) -> Vec<transcribe::Piece<'a>> {
    if turns.is_empty() {
        return vec![transcribe::Piece { offset: 0.0, samples: mixed, speaker: None }];
    }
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
            (b > a).then(|| transcribe::Piece { offset: t.start, samples: &src[a..b], speaker: Some(t.speaker.clone()) })
        })
        .collect()
}

async fn run_job(app: &AppHandle, id: &str, summary_only: bool) -> anyhow::Result<()> {
    let state = app.state::<AppState>();
    let base = state.base.clone();
    let s = settings::load(&base);

    if !summary_only {
        let _guard = state.job_lock.lock().await;
        let mut t = store::load(&base, id)?;
        t.status = "transcribing".into();
        t.error = None;
        t.engine = if s.asr_engine == "api" {
            format!("API · {}", s.asr_api_model)
        } else {
            format!("本地 · {}", s.local_model)
        };
        update(app, &base, &t);

        let path = PathBuf::from(&t.audio_path);
        let samples = tokio::task::spawn_blocking(move || audio::decode_to_16k_mono(&path)).await??;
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
            Err(e) => (vec![], vec![], vec![], Some(format!("区分说话人失败，已按不区分处理：{e}"))),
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
            transcribe::api(&s, secrets::get("asr"), &pieces, progress).await?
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
        if !s.auto_summary || t.segments.is_empty() {
            return Ok(());
        }
    }

    let mut t = store::load(&base, id)?;
    t.status = "summarizing".into();
    t.error = None;
    update(app, &base, &t);
    match llm::summarize(&s, secrets::get("llm"), &t.segments, &t.speakers).await {
        Ok(sum) => {
            t.summary = Some(sum);
            t.status = "done".into();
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
            app.manage(AppState {
                base,
                downloads: Default::default(),
                recorder: Default::default(),
                whisper: Default::default(),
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
            list_input_devices,
            start_recording,
            pause_recording,
            stop_recording,
            import_files,
            list_transcripts,
            get_transcript,
            delete_transcript,
            rename_transcript,
            update_segment,
            update_summary,
            rename_speaker,
            set_segment_speaker,
            retranscribe,
            resummarize,
            save_text_file,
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
        let cache = transcribe::WhisperCache::default();
        let progress: transcribe::Progress = Arc::new(|_| {});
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
        let samples = audio::decode_to_16k_mono(std::path::Path::new(&env("TINGJI_TEST_AUDIO"))).unwrap();
        let secs = samples.len() as f64 / 16000.0;
        let turns = match std::env::var("TINGJI_DIARIZE_DIR") {
            Ok(dir) => {
                let dir = PathBuf::from(dir);
                let (seg, emb) = (dir.join("segmentation.onnx"), dir.join("embedding.onnx"));
                let m = diarize::Models { segmentation: &seg, embedding: &emb };
                diarize::plan(diarize::single(&samples, &m, 0).unwrap(), secs)
            }
            Err(_) => vec![],
        };
        let segs = transcribe_all(&build_pieces(&turns, &samples, &[], &[]));
        assert!(!segs.is_empty());
        print(segs);
    }

    /// 两路：TINGJI_TEST_MODEL=ggml.bin TINGJI_TEST_MIC=mic.wav TINGJI_TEST_SYS=sys.wav
    #[test]
    #[ignore]
    fn dual_pipeline() {
        let mic = audio::decode_to_16k_mono(std::path::Path::new(&env("TINGJI_TEST_MIC"))).unwrap();
        let sys = audio::decode_to_16k_mono(std::path::Path::new(&env("TINGJI_TEST_SYS"))).unwrap();
        let mixed = recorder::mix(&mic, &sys);
        let secs = mixed.len() as f64 / 16000.0;
        let turns = diarize::plan(diarize::dual(&mic, &sys, None, 0).unwrap(), secs);
        for t in &turns {
            println!("turn {:5.2}-{:5.2} {} {:?}", t.start, t.end, t.speaker, t.source);
        }
        let segs = transcribe_all(&build_pieces(&turns, &mixed, &mic, &sys));
        assert!(segs.iter().any(|s| s.speaker.as_deref() == Some("me")));
        assert!(segs.iter().any(|s| s.speaker.as_deref() == Some("other")));
        print(segs);
    }
}
