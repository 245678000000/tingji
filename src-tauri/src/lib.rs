mod audio;
mod diarize;
mod live;
mod llm;
pub mod mcp;
mod models;
mod project;
mod recorder;
mod secrets;
mod settings;
mod store;
mod transcribe;

use project::{
    Project, ProjectChatMessage, ProjectDecision, ProjectMember, ProjectReport, ProjectTask,
    ProjectWorkflowPatch,
};
use settings::Settings;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use store::{Transcript, TranscriptMeta};
use tauri::{AppHandle, Emitter, Manager, State};

pub struct AppState {
    base: PathBuf,
    downloads: models::Downloads,
    recorder: recorder::RecorderState,
    live: std::sync::Mutex<Option<live::LiveSession>>,
    /// 防止异步 start_recording 在打开音频设备期间被并发重入
    recording_starting: Arc<AtomicBool>,
    /// 标记 stop_recording 正在落盘保存阶段（用于退出保护拦截）
    recording_saving: Arc<AtomicBool>,
    /// 用户已确认强制退出或放弃录音后放行窗口关闭与应用退出
    allow_exit: Arc<AtomicBool>,
    whisper: Arc<transcribe::WhisperCache>,
    sense_voice: Arc<transcribe::SenseVoiceCache>,
    /// 同一时间只跑一个本地重型转写/说话人聚类任务，避免 GPU/内存争用。
    job_lock: tokio::sync::Mutex<()>,
    /// 限制后台批量台账同步的 LLM 并发数，避免压垮本地模型服务。
    ledger_sem: Arc<tokio::sync::Semaphore>,
    /// 串行化项目文件读写，防止多场会议并发提取互相覆盖台账。
    /// 全局锁序约定：同时需要两把锁时，严格先获取 `project_lock`，再获取 `transcript_locks`。
    project_lock: tokio::sync::Mutex<()>,
    /// 按会议 ID 隔离的异步读写锁，保证单条会议 RMW 原子性与不覆盖用户编辑。
    transcript_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// 按会议 ID 的后台任务单飞集合，防止同一会议并发跑重转写/重总结/台账提取。
    active_jobs: Arc<std::sync::Mutex<HashSet<String>>>,
    /// 按项目 ID 记录问答代际号，清空对话后自动丢弃在途 LLM 过期回复。
    chat_generations: std::sync::Mutex<HashMap<String, u64>>,
    /// 按项目 ID 的问答单飞集合，防止同一项目并发提问导致消息配对错乱（P2-4）。
    asking_projects: Arc<std::sync::Mutex<HashSet<String>>>,
    /// 按项目 ID 记录项目总览生成代际号，防并发刷新乱序或覆盖人工编辑（P1-9）。
    overview_generations: std::sync::Mutex<HashMap<String, u64>>,
    /// 记录本进程最近写入文件的 `(mtime, len)`，供外部变更监听器精准识别 MCP 等跨进程修改（P1-10）。
    known_file_stamps: Arc<std::sync::Mutex<HashMap<PathBuf, (std::time::SystemTime, u64)>>>,
}

impl AppState {
    async fn lock_transcript(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let m = {
            let mut map = self.transcript_locks.lock().unwrap();
            map.entry(id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        m.lock_owned().await
    }

    fn try_claim_job(&self, id: &str) -> Option<JobActiveGuard> {
        let mut set = self.active_jobs.lock().unwrap();
        if set.insert(id.to_string()) {
            Some(JobActiveGuard {
                id: id.to_string(),
                set: self.active_jobs.clone(),
            })
        } else {
            None
        }
    }

    fn try_claim_asking(&self, project_id: &str) -> Option<AskingProjectGuard> {
        let mut set = self.asking_projects.lock().unwrap();
        if set.insert(project_id.to_string()) {
            Some(AskingProjectGuard {
                project_id: project_id.to_string(),
                set: self.asking_projects.clone(),
            })
        } else {
            None
        }
    }

    fn chat_generation(&self, project_id: &str) -> u64 {
        self.chat_generations
            .lock()
            .unwrap()
            .get(project_id)
            .copied()
            .unwrap_or(0)
    }

    fn bump_chat_generation(&self, project_id: &str) -> u64 {
        let mut map = self.chat_generations.lock().unwrap();
        let entry = map.entry(project_id.to_string()).or_insert(0);
        *entry += 1;
        *entry
    }

    fn overview_generation(&self, project_id: &str) -> u64 {
        self.overview_generations
            .lock()
            .unwrap()
            .get(project_id)
            .copied()
            .unwrap_or(0)
    }

    fn next_overview_generation(&self, project_id: &str) -> u64 {
        let mut map = self.overview_generations.lock().unwrap();
        let entry = map.entry(project_id.to_string()).or_insert(0);
        *entry += 1;
        *entry
    }

    fn record_written_path(&self, path: &std::path::Path) {
        if let Ok(meta) = std::fs::metadata(path) {
            if let Ok(mtime) = meta.modified() {
                self.known_file_stamps
                    .lock()
                    .unwrap()
                    .insert(path.to_path_buf(), (mtime, meta.len()));
            }
        }
    }
}

/// 跨层任务受理结果契约（前端依据 status 区分入队成功、已在运行或被拒绝）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct JobEnqueueResult {
    /// "queued" | "already_running" | "rejected"
    pub status: String,
    pub message: Option<String>,
}

impl JobEnqueueResult {
    fn queued() -> Self {
        Self {
            status: "queued".into(),
            message: None,
        }
    }
    fn already_running(msg: impl Into<String>) -> Self {
        Self {
            status: "already_running".into(),
            message: Some(msg.into()),
        }
    }
    fn rejected(msg: impl Into<String>) -> Self {
        Self {
            status: "rejected".into(),
            message: Some(msg.into()),
        }
    }
}

/// 跨层批量沉淀结果契约（仅将原子占位成功的任务计入 queued）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchSyncResult {
    pub queued: usize,
    pub skipped_running: usize,
    pub skipped_ineligible: usize,
}

/// 辅助守卫：RAII 自动释放后台任务单飞占位，即便任务异常中止也绝不泄漏。
struct JobActiveGuard {
    id: String,
    set: Arc<std::sync::Mutex<HashSet<String>>>,
}

impl Drop for JobActiveGuard {
    fn drop(&mut self) {
        self.set.lock().unwrap().remove(&self.id);
    }
}

/// 辅助守卫：RAII 自动释放按项目问答单飞占位。
struct AskingProjectGuard {
    project_id: String,
    set: Arc<std::sync::Mutex<HashSet<String>>>,
}

impl Drop for AskingProjectGuard {
    fn drop(&mut self) {
        self.set.lock().unwrap().remove(&self.project_id);
    }
}

/// 辅助守卫：确保异步启动/保存标志在任何返回路径上自动复位。
struct FlagResetGuard(Arc<AtomicBool>);

impl Drop for FlagResetGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 判断当前是否处于需要拦截退出的录音保护期（录音中、暂停中、启动中或保存中）。
fn is_recording_protected(state: &AppState) -> bool {
    state.recorder.0.lock().unwrap().is_some()
        || state.recording_starting.load(Ordering::SeqCst)
        || state.recording_saving.load(Ordering::SeqCst)
}

/// 聚焦主窗口并向前端发送录音退出拦截事件，由前端弹出保存/放弃/取消确认对话框。
fn notify_recording_exit_requested(app: &AppHandle, state: &AppState) {
    if let Some(w) = app
        .get_webview_window("main")
        .or_else(|| app.webview_windows().values().next().cloned())
    {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
    let (paused, seconds) = {
        let g = state.recorder.0.lock().unwrap();
        match g.as_ref() {
            Some(r) => (r.clock.is_paused(), r.clock.active_secs()),
            None => (false, 0.0),
        }
    };
    let saving = state.recording_saving.load(Ordering::SeqCst);
    let _ = app.emit(
        "recording-exit-requested",
        serde_json::json!({
            "paused": paused,
            "saving": saving,
            "seconds": seconds,
        }),
    );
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

fn clean_opt(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn emit_transcript(app: &AppHandle, t: &Transcript) {
    let _ = app.emit("transcript-updated", t);
}

fn emit_project(app: &AppHandle, p: &Project) {
    let _ = app.emit("project-updated", p);
}

#[derive(Clone, serde::Serialize)]
struct ProjectSyncSummaryEvent {
    project_id: String,
    project_name: String,
    transcript_id: String,
    transcript_title: String,
    added_tasks: usize,
    completed_tasks: usize,
    added_decisions: usize,
}

fn project_transcripts(base: &PathBuf, project_id: &str) -> Vec<Transcript> {
    store::list(base)
        .into_iter()
        .filter(|t| t.project_id.as_deref() == Some(project_id))
        .collect()
}

fn project_transcript_metas(base: &PathBuf, project_id: &str) -> Vec<TranscriptMeta> {
    store::list_meta(base)
        .into_iter()
        .filter(|t| t.project_id.as_deref() == Some(project_id))
        .collect()
}

/// 在调用方已同时持有 `project_lock` 与 `project_{pid}` 跨进程锁的前提下，
/// 同步项目总览与报告导出文件，并在托管报告清单/目录 slug 变化时直接写回 `p`。
fn sync_project_export_under_project_lock(
    app: &AppHandle,
    base: &PathBuf,
    p: &mut Project,
) {
    let s = settings::load(base);
    if s.export_dir.trim().is_empty() {
        return;
    }
    let sub = project::export_subdir_name_unique(base, p);
    let metas = project_transcript_metas(base, &p.id);
    if let Ok(true) = project::sync_project_export_markdown_in_subdir(&s.export_dir, &sub, p, &metas) {
        if project::save(base, p).is_ok() {
            app.state::<AppState>()
                .record_written_path(&base.join("projects").join(format!("{}.json", p.id)));
        }
    }
}

/// 在已释放 `transcript_{id}` 跨进程文件锁的路径上，安全获取 `project_{pid}` 跨进程文件锁，
/// 读取最新项目对象同步导出，并仅在 `export_dir_slug` 或 `exported_report_files` 确有变化时才写回 `project.json`
/// （绝不拿旧快照整对象覆写，也避免无变更时的无效落盘）。
fn sync_project_export_patch_manifest(
    app: &AppHandle,
    base: &PathBuf,
    project_id: &str,
) -> Option<Project> {
    let s = settings::load(base);
    if s.export_dir.trim().is_empty() {
        return None;
    }
    let _pflock = store::acquire_file_lock(
        base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .ok()?;
    let mut latest_p = project::load(base, project_id).ok()?;
    let sub = project::export_subdir_name_unique(base, &latest_p);
    let metas = project_transcript_metas(base, project_id);
    if let Ok(true) = project::sync_project_export_markdown_in_subdir(&s.export_dir, &sub, &mut latest_p, &metas) {
        if project::save(base, &latest_p).is_ok() {
            app.state::<AppState>()
                .record_written_path(&base.join("projects").join(format!("{}.json", latest_p.id)));
            return Some(latest_p);
        }
    }
    None
}

/// 保存会议记录、按需同步自动导出目录并通知前端；严格传播持久化错误绝不静默吞错。
/// 严守锁序：在会议保存路径（可能持有 `transcript_{id}` 锁且未持项目锁）内，
/// 仅只读刷新 `_项目总览与台账.md`，绝不无锁写回 `project.json` 或反向获取项目锁！
fn update_with_export_opt(
    app: &AppHandle,
    base: &PathBuf,
    t: &Transcript,
    refresh_project_overview_md: bool,
) -> anyhow::Result<()> {
    store::save(base, t)?;
    app.state::<AppState>()
        .record_written_path(&base.join("transcripts").join(format!("{}.json", t.id)));
    let s = settings::load(base);
    // 仅在启用了自动导出目录且记录已完成时才做磁盘导出，避免未配置导出时全盘扫描会议 JSON
    if !s.export_dir.trim().is_empty() && t.status == "done" {
        if let Some(pid) = t.project_id.as_deref() {
            if let Ok(p) = project::load(base, pid) {
                let sub = project::export_subdir_name_unique(base, &p);
                let _ = store::sync_export_markdown_in_subdir(&s.export_dir, Some(&sub), Some(&p.name), t);
                if refresh_project_overview_md {
                    let metas = project_transcript_metas(base, pid);
                    let _ = project::sync_project_overview_markdown_readonly(&s.export_dir, &sub, &p, &metas);
                }
                emit_transcript(app, t);
                return Ok(());
            }
        }
        let _ = store::sync_export_markdown(&s.export_dir, t);
    }
    emit_transcript(app, t);
    Ok(())
}

fn update(app: &AppHandle, base: &PathBuf, t: &Transcript) -> anyhow::Result<()> {
    update_with_export_opt(app, base, t, true)
}

/// 保存项目并同步导出（调用方必须已同时持有 `project_lock` 与 `project_{p.id}` 跨进程文件锁）。
fn update_project(app: &AppHandle, base: &PathBuf, p: &mut Project) -> anyhow::Result<()> {
    if p.export_dir_slug.trim().is_empty() {
        p.export_dir_slug = project::compute_export_dir_slug(p);
    }
    project::save(base, p)?;
    app.state::<AppState>()
        .record_written_path(&base.join("projects").join(format!("{}.json", p.id)));
    sync_project_export_under_project_lock(app, base, p);
    emit_project(app, p);
    Ok(())
}

/// 判断两个导出子目录是否指向同一物理目录（兼容 macOS/Windows 大小写不敏感文件系统，P2-R3）。
fn is_same_export_dir(export_dir: &str, old_sub: &str, new_sub: &str) -> bool {
    if old_sub.eq_ignore_ascii_case(new_sub) {
        return true;
    }
    let root = std::path::Path::new(export_dir.trim());
    let old_path = root.join(old_sub);
    let new_path = root.join(new_sub);
    if let (Ok(c1), Ok(c2)) = (std::fs::canonicalize(&old_path), std::fs::canonicalize(&new_path)) {
        if c1 == c2 {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(m1), Ok(m2)) = (std::fs::metadata(&old_path), std::fs::metadata(&new_path)) {
            if m1.dev() == m2.dev() && m1.ino() == m2.ino() {
                return true;
            }
        }
    }
    false
}

/// 当项目的导出子目录发生变化时，严格遵循「先写新目录全部文件成功、再清理旧目录受管文件」（P2-1/P0-1/P0-2/P2-R3）。
/// 若新旧路径指向同一物理目录（如 macOS 大小写不敏感文件系统仅改大小写），则只原地刷新内容并跳过旧目录清理。
fn migrate_project_exports(
    base: &PathBuf,
    export_dir: &str,
    old_sub: &str,
    new_sub: &str,
    project: &mut Project,
) {
    if export_dir.trim().is_empty() || old_sub == new_sub {
        return;
    }
    let same_physical_dir = is_same_export_dir(export_dir, old_sub, new_sub);
    let old_managed_reports = project.exported_report_files.clone();
    let ts = project_transcripts(base, &project.id);
    let mut migrated_ok_ids: Vec<String> = Vec::new();

    // 1. 先写入新目录的全部会议 Markdown
    for t in &ts {
        if t.status == "done" {
            if store::sync_export_markdown_in_subdir(export_dir, Some(new_sub), Some(&project.name), t).is_ok() {
                migrated_ok_ids.push(t.id.clone());
            }
        }
    }

    // 2. 先写入新目录的项目总览与全部报告 Markdown
    let metas = project_transcript_metas(base, &project.id);
    let project_write_ok =
        project::sync_project_export_markdown_in_subdir(export_dir, new_sub, project, &metas).is_ok();

    // 3. 若指向同一物理目录（如仅改大小写），绝对禁止执行旧目录清理，否则会误删刚写好的 Markdown（P2-R3）
    if same_physical_dir {
        return;
    }

    // 4. 新目录写入确认成功后，才安全清理旧目录中属于本项目的导出文件（绝不触碰用户自建文档与符号链接）
    for tid in migrated_ok_ids {
        let _ = store::remove_exported_markdown(export_dir, Some(old_sub), &tid);
    }
    if project_write_ok {
        let _ = project::remove_project_export_files(export_dir, old_sub, &project.id, &old_managed_reports);
    }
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
    llm::chat(
        &s,
        secrets::get(&state.base, "llm"),
        "You are a helpful assistant.",
        "用一句话回复：连接成功。",
    )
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
    project_id: Option<String>,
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
        project_id: r.project_id.clone(),
        seconds: r.clock.active_secs(),
        live: live_snap.is_some(),
        live_snapshot: live_snap,
    })
}

/// 用户在录音退出保护弹窗中确认退出后调用：放行退出拦截并立即退出应用（P0-4）。
#[tauri::command]
fn force_exit_app(app: AppHandle, state: State<AppState>) {
    state.allow_exit.store(true, Ordering::SeqCst);
    app.exit(0);
}

/// 异步启动录音：先校验项目存在性并释放状态锁，再在后台阻塞线程池打开音频设备，
/// 彻底避免 macOS 权限弹窗期间阻塞其他录音状态/停止命令（P1-1）。
#[tauri::command]
async fn start_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    source: recorder::Source,
    device: Option<String>,
    live: Option<bool>,
    project_id: Option<String>,
) -> Res<()> {
    let pid = clean_opt(project_id);
    if let Some(ref target_pid) = pid {
        project::load(&state.base, target_pid).map_err(|_| "所选归属项目不存在".to_string())?;
    }

    // 短临界区检查录音状态并原子占位启动防重入标志，随后立刻释放互斥锁
    {
        let slot = state.recorder.0.lock().unwrap();
        if slot.is_some() {
            return Err("已经在录音了".into());
        }
        if state
            .recording_starting
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("正在启动录音设备，请稍候".into());
        }
    }
    let _reset_guard = FlagResetGuard(state.recording_starting.clone());

    let app_for_rec = app.clone();
    let base_for_rec = state.base.clone();
    let pid_for_rec = pid.clone();
    let mut rec = tokio::task::spawn_blocking(move || {
        recorder::start(app_for_rec, base_for_rec, source, device, pid_for_rec)
    })
    .await
    .map_err(err)?
    .map_err(err)?;

    rec.project_id = pid.clone();
    // 严格在独立同步块内完成状态锁写入，杜绝 MutexGuard 跨 .await
    let conflict_rec = {
        let mut slot = state.recorder.0.lock().unwrap();
        if slot.is_some() {
            Some(rec)
        } else {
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
                    pid,
                ));
            } else {
                *live_slot = None;
            }
            *slot = Some(rec);
            None
        }
    };
    if let Some(rec) = conflict_rec {
        let _ = tokio::task::spawn_blocking(move || rec.stop()).await;
        return Err("已经在录音了".into());
    }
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
    project_id: Option<String>,
) -> Res<Option<Transcript>> {
    // 保留前端调用参数契约，但停录归属严格以录音会话启动时锁定的 rec.project_id 为准（P1-1）
    let _ = project_id;
    // 非放弃路径进入保存保护期，防止保存中途应用直接退出丢失录音（P0-4）
    let _saving_guard = if !discard {
        state.recording_saving.store(true, Ordering::SeqCst);
        Some(FlagResetGuard(state.recording_saving.clone()))
    } else {
        None
    };

    // 严格在同步块内取出并释放锁，绝不跨 .await 持有 MutexGuard；锁定录音会话归属项目 ID（P1-1）
    let (rec, rec_project_id, live_sess) = {
        let rec = state.recorder.0.lock().unwrap().take().ok_or("当前没有在录音")?;
        let rec_project_id = rec.project_id.clone();
        let live_sess = state.live.lock().unwrap().take();
        (rec, rec_project_id, live_sess)
    };
    let captured = tokio::task::spawn_blocking(move || rec.stop())
        .await
        .map_err(err)?
        .map_err(err)?;
    let live_res = match live_sess {
        Some(sess) => Some(sess.finish(discard).await),
        None => None,
    };
    if discard {
        recorder::cleanup_recovery_files(&state.base);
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
        recorder::cleanup_recovery_files(&state.base);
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

    // P1-1 & P1-3 & P1-9 & P1-R9：
    // 耗时音频解码/混音/写 WAV 已在锁外完成；写新会议记录前在 project_lock 内复检 rec.project_id 存在性，
    // 彻底消除停录与 delete_project 并发产生的孤儿归属，并在正式 WAV + Transcript 均落盘后再唯一清理恢复快照。
    let (saved_t, next_mode) = {
        let _p_guard = state.project_lock.lock().await;
        let final_project_id = rec_project_id.filter(|pid| project::load(&state.base, pid).is_ok());
        let proj_opt = final_project_id
            .as_deref()
            .and_then(|pid| project::load(&state.base, pid).ok());

        if let Some(lr) = live_res.filter(live::is_live_result_complete) {
            let mut live_segments = lr.segments;
            let engine = engine_label(&s);
            let mut speakers = diarize::finalize(&mut live_segments);
            // 若所属项目已标记本人成员，自动将双路录音「我」替换为成员真名
            project::apply_self_speaker_name(&mut speakers, proj_opt.as_ref());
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
                project_id: final_project_id,
                workflow_status: String::new(),
                workflow_error: None,
                progress_note: None,
                title_rev: 0,
                summary_rev: 0,
            };
            update(&app, &state.base, &t).map_err(err)?;
            let need_project_extract = proj_opt.as_ref().is_some_and(|p| p.workflow.auto_extract);
            let mode = if need_refine {
                Some(JobMode::RefineAndPostProcess)
            } else if s.auto_summary || (s.auto_title && is_default_title(&t.title)) || need_project_extract {
                Some(JobMode::PostProcessOnly)
            } else {
                None
            };
            (t, mode)
        } else {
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
                project_id: final_project_id,
                workflow_status: String::new(),
                workflow_error: None,
                progress_note: None,
                title_rev: 0,
                summary_rev: 0,
            };
            update(&app, &state.base, &t).map_err(err)?;
            (t, Some(JobMode::Full))
        }
    };

    // 确认正式 WAV 与 Transcript 持久化成功后才执行恢复快照唯一清理入口（P0-R3）
    recorder::cleanup_recovery_files(&state.base);
    if let Some(mode) = next_mode {
        let _ = spawn_job(app, saved_t.id.clone(), mode);
    }
    Ok(Some(saved_t))
}

// ---------- 文件 ----------

#[tauri::command]
async fn import_files(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
    project_id: Option<String>,
) -> Res<Vec<Transcript>> {
    let pid = clean_opt(project_id);
    // P1-R9：在 project_lock 内复检目标项目存在性并提交导入记录，杜绝与 delete_project 并发产生孤儿归属
    let out = {
        let _p_guard = state.project_lock.lock().await;
        if let Some(ref target_pid) = pid {
            project::load(&state.base, target_pid).map_err(|_| "目标项目不存在".to_string())?;
        }
        let mut out = vec![];
        for p in paths {
            let pb = PathBuf::from(&p);
            let title = pb
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| now_title("文件"));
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
                project_id: pid.clone(),
                workflow_status: String::new(),
                workflow_error: None,
                progress_note: None,
                title_rev: 0,
                summary_rev: 0,
            };
            update(&app, &state.base, &t).map_err(err)?;
            out.push(t);
        }
        out
    };
    for t in &out {
        let _ = spawn_job(app.clone(), t.id.clone(), JobMode::Full);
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
async fn delete_transcript(app: AppHandle, state: State<'_, AppState>, id: String) -> Res<()> {
    let _p_guard = state.project_lock.lock().await;
    let _t_guard = state.lock_transcript(&id).await;
    let old = {
        let _flock = store::acquire_file_lock(
            &state.base,
            &format!("transcript_{id}"),
            std::time::Duration::from_secs(10),
        )
        .map_err(err)?;
        let old = store::load(&state.base, &id).ok();
        store::delete(&state.base, &id).map_err(err)?;
        old
    };

    // 清理导出目录中的孤儿 Markdown 并通过跨进程锁安全刷新原项目总览与清单（已释放 transcript 文件锁）
    let s = settings::load(&state.base);
    if !s.export_dir.trim().is_empty() {
        if let Some(old_t) = old {
            if let Some(pid) = old_t.project_id.as_deref() {
                if let Ok(p) = project::load(&state.base, pid) {
                    let sub = project::export_subdir_name_unique(&state.base, &p);
                    let _ = store::remove_exported_markdown(&s.export_dir, Some(&sub), &id);
                    let _ = sync_project_export_patch_manifest(&app, &state.base, pid);
                } else {
                    let _ = store::remove_exported_markdown(&s.export_dir, None, &id);
                }
            } else {
                let _ = store::remove_exported_markdown(&s.export_dir, None, &id);
            }
        }
    }
    Ok(())
}

#[tauri::command]
async fn rename_transcript(app: AppHandle, state: State<'_, AppState>, id: String, title: String) -> Res<()> {
    let _t_guard = state.lock_transcript(&id).await;
    let _flock = store::acquire_file_lock(
        &state.base,
        &format!("transcript_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut t = store::load(&state.base, &id).map_err(err)?;
    t.title = title;
    t.title_rev = t.title_rev.saturating_add(1);
    update(&app, &state.base, &t).map_err(err)?;
    Ok(())
}

#[tauri::command]
async fn assign_transcript_project(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    project_id: Option<String>,
) -> Res<Transcript> {
    // 严格遵守锁序：先 project_lock，再 transcript_lock
    let _p_guard = state.project_lock.lock().await;
    let _t_guard = state.lock_transcript(&id).await;
    let pid = clean_opt(project_id);
    if let Some(ref target_pid) = pid {
        project::load(&state.base, target_pid).map_err(|_| "目标项目不存在".to_string())?;
    }
    let (t, old_pid, old_sub, changed) = {
        let _flock = store::acquire_file_lock(
            &state.base,
            &format!("transcript_{id}"),
            std::time::Duration::from_secs(10),
        )
        .map_err(err)?;
        let mut t = store::load(&state.base, &id).map_err(err)?;
        let old_pid = t.project_id.clone();

        if old_pid != pid {
            let old_sub = old_pid
                .as_deref()
                .and_then(|opid| project::load(&state.base, opid).ok())
                .map(|old_p| project::export_subdir_name_unique(&state.base, &old_p));

            t.project_id = pid;
            // 切换项目后重置台账同步状态与旧项目进展备注，允许用户一键提取到新项目
            t.workflow_status.clear();
            t.workflow_error = None;
            t.progress_note = None;
            // P2-1：先将新归属写入磁盘并导出到新位置成功，再释放 transcript 文件锁去清理旧项目导出
            update(&app, &state.base, &t).map_err(err)?;
            (t, old_pid, old_sub, true)
        } else {
            (t, old_pid, None, false)
        }
    };

    if changed {
        let s = settings::load(&state.base);
        if !s.export_dir.trim().is_empty() {
            if let Some(ref opid) = old_pid {
                if let Some(ref sub) = old_sub {
                    let _ = store::remove_exported_markdown(&s.export_dir, Some(sub), &id);
                }
                let _ = sync_project_export_patch_manifest(&app, &state.base, opid);
            } else {
                let _ = store::remove_exported_markdown(&s.export_dir, None, &id);
            }
        }
    }
    Ok(t)
}

#[tauri::command]
async fn ai_rename_transcript(app: AppHandle, state: State<'_, AppState>, id: String) -> Res<String> {
    let base = state.base.clone();
    let (t, expected_title, expected_title_rev) = {
        let _t_guard = state.lock_transcript(&id).await;
        let t = store::load(&base, &id).map_err(err)?;
        let expected_title = t.title.clone();
        let expected_title_rev = t.title_rev;
        (t, expected_title, expected_title_rev)
    };
    if t.segments.is_empty() {
        return Err("这条记录还没有转录文字，暂时无法自动命名".into());
    }
    let s = settings::load(&base);
    let new_title = llm::generate_title(&s, secrets::get(&base, "llm"), &t.segments, &t.speakers)
        .await
        .map_err(err)?;
    let _t_guard = state.lock_transcript(&id).await;
    let _flock = store::acquire_file_lock(
        &base,
        &format!("transcript_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut latest = store::load(&base, &id).map_err(err)?;
    // P1-9：乐观并发保护，检测等待 LLM 期间标题是否被人工修改，避免覆盖用户手写标题
    if latest.title_rev != expected_title_rev || latest.title != expected_title {
        return Err("标题在 AI 生成期间已被手动修改，已保留您的最新标题".into());
    }
    latest.title = new_title.clone();
    latest.title_rev = latest.title_rev.saturating_add(1);
    update(&app, &base, &latest).map_err(err)?;
    Ok(new_title)
}

#[tauri::command]
async fn update_segment(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    index: usize,
    text: String,
) -> Res<()> {
    let _t_guard = state.lock_transcript(&id).await;
    let _flock = store::acquire_file_lock(
        &state.base,
        &format!("transcript_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut t = store::load(&state.base, &id).map_err(err)?;
    let seg = t.segments.get_mut(index).ok_or("段落不存在")?;
    seg.text = text;
    // 修改单句文本不影响项目时间线元数据，跳过全项目总览 Markdown 重写
    update_with_export_opt(&app, &state.base, &t, false).map_err(err)?;
    Ok(())
}

#[tauri::command]
async fn update_summary(app: AppHandle, state: State<'_, AppState>, id: String, summary: String) -> Res<()> {
    let _t_guard = state.lock_transcript(&id).await;
    let _flock = store::acquire_file_lock(
        &state.base,
        &format!("transcript_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut t = store::load(&state.base, &id).map_err(err)?;
    t.summary = Some(summary);
    t.summary_rev = t.summary_rev.saturating_add(1);
    update_with_export_opt(&app, &state.base, &t, false).map_err(err)?;
    Ok(())
}

/// 纯函数：将指定项目中源自本场会议且负责人为旧说话人名的待办同步改名为新姓名，返回更新条数。
fn sync_speaker_rename_to_project_tasks(
    project: &mut Project,
    transcript_id: &str,
    old_name: &str,
    new_name: &str,
) -> usize {
    let old_trim = old_name.trim();
    let new_trim = new_name.trim();
    if old_trim.is_empty() || new_trim.is_empty() || old_trim == new_trim {
        return 0;
    }
    let now = chrono::Local::now().to_rfc3339();
    let mut count = 0usize;
    for task in &mut project.tasks {
        if task.source_transcript_id.as_deref() == Some(transcript_id)
            && task.assignee.as_deref().map(str::trim) == Some(old_trim)
        {
            task.assignee = Some(new_trim.to_string());
            task.updated_at = now.clone();
            count += 1;
        }
    }
    if count > 0 {
        project.updated_at = now;
    }
    count
}

/// 重命名会议说话人；若会议属于某项目，自动联动更新该项目中源自本场会议且负责人为旧名字的待办，返回联动更新待办数。
#[tauri::command]
async fn rename_speaker(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    speaker: String,
    name: String,
) -> Res<usize> {
    let new_name = name.trim().to_string();
    if new_name.is_empty() {
        return Err("说话人名称不能为空".into());
    }
    let _p_guard = state.project_lock.lock().await;
    let _t_guard = state.lock_transcript(&id).await;
    let (t, old_name) = {
        let _flock = store::acquire_file_lock(
            &state.base,
            &format!("transcript_{id}"),
            std::time::Duration::from_secs(10),
        )
        .map_err(err)?;
        let mut t = store::load(&state.base, &id).map_err(err)?;
        let sp = t.speakers.iter_mut().find(|s| s.id == speaker).ok_or("说话人不存在")?;
        let old_name = sp.name.clone();
        sp.name = new_name.clone();
        update_with_export_opt(&app, &state.base, &t, false).map_err(err)?;
        (t, old_name)
    };

    let mut linked_tasks = 0usize;
    if let Some(pid) = t.project_id.as_deref() {
        let _pflock = store::acquire_file_lock(
            &state.base,
            &format!("project_{pid}"),
            std::time::Duration::from_secs(10),
        )
        .map_err(err)?;
        if let Ok(mut p) = project::load(&state.base, pid) {
            linked_tasks = sync_speaker_rename_to_project_tasks(&mut p, &id, &old_name, &new_name);
            if linked_tasks > 0 {
                update_project(&app, &state.base, &mut p).map_err(err)?;
            }
        }
    }
    Ok(linked_tasks)
}

/// 把某一句改派给某个说话人；speaker 为 "new" 时新建一个说话人。
#[tauri::command]
async fn set_segment_speaker(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    index: usize,
    speaker: String,
) -> Res<()> {
    let _t_guard = state.lock_transcript(&id).await;
    let _flock = store::acquire_file_lock(
        &state.base,
        &format!("transcript_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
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
    update_with_export_opt(&app, &state.base, &t, false).map_err(err)?;
    Ok(())
}

#[tauri::command]
fn retranscribe(app: AppHandle, state: State<AppState>, id: String) -> Res<JobEnqueueResult> {
    let Ok(t) = store::load(&state.base, &id) else {
        return Ok(JobEnqueueResult::rejected("会议记录不存在"));
    };
    if t.audio_path.trim().is_empty() || !std::path::Path::new(&t.audio_path).exists() {
        return Ok(JobEnqueueResult::rejected("原始音频文件不存在，无法重新转写"));
    }
    Ok(spawn_job(app, id, JobMode::Full))
}

#[tauri::command]
fn resummarize(app: AppHandle, state: State<AppState>, id: String) -> Res<JobEnqueueResult> {
    let Ok(t) = store::load(&state.base, &id) else {
        return Ok(JobEnqueueResult::rejected("会议记录不存在"));
    };
    if matches!(
        t.status.as_str(),
        "queued" | "diarizing" | "transcribing" | "summarizing"
    ) {
        return Ok(JobEnqueueResult::already_running("该会议正在处理中，请稍候"));
    }
    if t.segments.is_empty() {
        return Ok(JobEnqueueResult::rejected("该会议暂无转录文本，无法生成总结"));
    }
    Ok(spawn_job(app, id, JobMode::ForceSummarize))
}

#[tauri::command]
fn sync_transcript_to_project(app: AppHandle, state: State<AppState>, id: String) -> Res<JobEnqueueResult> {
    let Ok(t) = store::load(&state.base, &id) else {
        return Ok(JobEnqueueResult::rejected("会议记录不存在"));
    };
    let Some(pid) = t.project_id.clone() else {
        return Ok(JobEnqueueResult::rejected("该会议尚未归属任何项目"));
    };
    if project::load(&state.base, &pid).is_err() {
        return Ok(JobEnqueueResult::rejected("所属项目不存在"));
    }
    if matches!(
        t.status.as_str(),
        "queued" | "diarizing" | "transcribing" | "summarizing"
    ) || t.workflow_status == "extracting"
    {
        return Ok(JobEnqueueResult::already_running("该会议正在转写、总结或沉淀中，请稍候"));
    }
    let has_content = !t.segments.is_empty()
        || t.summary
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
    if !has_content {
        return Ok(JobEnqueueResult::rejected("该会议暂无可提取的转写或纪要内容"));
    }
    Ok(spawn_job(
        app,
        id,
        JobMode::SyncProjectOnly {
            expected_project_id: Some(pid),
        },
    ))
}

/// 批量同步指定项目下所有符合条件的未沉淀会议：
/// 仅把真正原子占位成功（queued）的会议计入 `BatchSyncResult.queued`，并绑定 `expected_project_id`（P1-4/P1-5）。
#[tauri::command]
async fn sync_all_project_transcripts(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
) -> Res<BatchSyncResult> {
    let base = state.base.clone();
    let pid = project_id.clone();
    project::load(&base, &pid).map_err(|_| "目标项目不存在".to_string())?;
    let ts = tokio::task::spawn_blocking(move || project_transcripts(&base, &pid))
        .await
        .map_err(err)?;

    let mut queued = 0usize;
    let mut skipped_running = 0usize;
    let mut skipped_ineligible = 0usize;

    for t in ts {
        let is_busy_status = matches!(
            t.status.as_str(),
            "queued" | "diarizing" | "transcribing" | "summarizing"
        ) || t.workflow_status == "extracting";
        if is_busy_status {
            skipped_running += 1;
            continue;
        }
        let has_content = !t.segments.is_empty()
            || t.summary
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
        if !has_content || t.status != "done" || t.workflow_status == "synced" {
            skipped_ineligible += 1;
            continue;
        }
        let res = spawn_job(
            app.clone(),
            t.id,
            JobMode::SyncProjectOnly {
                expected_project_id: Some(project_id.clone()),
            },
        );
        match res.status.as_str() {
            "queued" => queued += 1,
            "already_running" => skipped_running += 1,
            _ => skipped_ineligible += 1,
        }
    }
    Ok(BatchSyncResult {
        queued,
        skipped_running,
        skipped_ineligible,
    })
}

/// 双边事务撤销单场会议最近一次台账沉淀（P1-6 & P1-7）：
/// 先持跨进程锁更新项目文件，再恢复会议工作流状态；若会议写盘失败立即回滚项目文件并返回错误。
fn undo_project_sync_tx(
    base: &PathBuf,
    project_id: &str,
    transcript_id: &str,
) -> anyhow::Result<(Project, Option<Transcript>)> {
    let _pflock = store::acquire_file_lock(
        base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )?;
    let _tflock = store::acquire_file_lock(
        base,
        &format!("transcript_{transcript_id}"),
        std::time::Duration::from_secs(10),
    )?;

    let mut p = project::load(base, project_id)?;
    let proj_before = p.clone();
    let outcome = project::undo_sync_batch_with_result(&mut p, transcript_id);
    if outcome.changed {
        project::save(base, &p)?;
    }

    let updated_t = match store::load(base, transcript_id) {
        Ok(mut t) if t.project_id.as_deref() == Some(project_id) => {
            t.workflow_status = outcome.restore_workflow_status;
            t.workflow_error = None;
            t.progress_note = outcome.restore_progress_note;
            if let Err(e) = store::save(base, &t) {
                // 会议写盘失败，立刻回滚项目台账撤销，保证两侧状态一致
                if outcome.changed {
                    let _ = project::save(base, &proj_before);
                }
                anyhow::bail!("恢复会议同步状态写盘失败，已回滚台账撤销：{e}");
            }
            Some(t)
        }
        Ok(_) => None,
        Err(e) => {
            // 仅当会议记录已被彻底删除（NotFound）时允许仅撤销项目侧台账；其他 IO 错误回滚
            let not_found = e
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io_e| io_e.kind() == std::io::ErrorKind::NotFound);
            if !not_found {
                if outcome.changed {
                    let _ = project::save(base, &proj_before);
                }
                anyhow::bail!("读取关联会议失败，已回滚台账撤销：{e}");
            }
            None
        }
    };

    Ok((p, updated_t))
}

/// 撤销指定会议最近一次台账沉淀：确认项目与会议两侧均持久化成功后才广播更新（P1-6 & P1-7）。
#[tauri::command]
async fn undo_project_sync(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    transcript_id: String,
) -> Res<Project> {
    let _p_guard = state.project_lock.lock().await;
    let _t_guard = state.lock_transcript(&transcript_id).await;

    let (mut p, updated_t) = undo_project_sync_tx(&state.base, &project_id, &transcript_id).map_err(err)?;
    state.record_written_path(&state.base.join("projects").join(format!("{}.json", p.id)));
    if let Some(ref t) = updated_t {
        state.record_written_path(&state.base.join("transcripts").join(format!("{}.json", t.id)));
        let s = settings::load(&state.base);
        if !s.export_dir.trim().is_empty() && t.status == "done" {
            let sub = project::export_subdir_name_unique(&state.base, &p);
            let _ = store::sync_export_markdown_in_subdir(&s.export_dir, Some(&sub), Some(&p.name), t);
        }
        emit_transcript(&app, t);
    }
    if let Some(patched_p) = sync_project_export_patch_manifest(&app, &state.base, &p.id) {
        p = patched_p;
    }
    emit_project(&app, &p);
    Ok(p)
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

// ---------- 项目工作流 ----------

#[tauri::command]
fn list_projects(state: State<AppState>) -> Vec<Project> {
    project::list(&state.base)
}

#[tauri::command]
fn get_project(state: State<AppState>, id: String) -> Res<Project> {
    project::load(&state.base, &id).map_err(err)
}

#[tauri::command]
async fn create_project(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    color: Option<String>,
    description: Option<String>,
) -> Res<Project> {
    let clean_name = name.trim().to_string();
    if clean_name.is_empty() {
        return Err("项目名称不能为空".into());
    }
    let _guard = state.project_lock.lock().await;
    let mut p = project::new_project(clean_name, color, description);
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{}", p.id),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[derive(Debug, serde::Deserialize)]
struct ProjectMetaPatch {
    name: Option<String>,
    color: Option<String>,
    description: Option<String>,
    glossary: Option<Vec<String>>,
    members: Option<Vec<ProjectMember>>,
    /// 局部工作流配置补丁：仅更新传入的 Some 字段，兼容完整对象也防并发覆盖
    workflow: Option<ProjectWorkflowPatch>,
    archived: Option<bool>,
}

#[tauri::command]
async fn update_project_meta(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    patch: ProjectMetaPatch,
) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &id).map_err(err)?;
    let old_sub = project::export_subdir_name_unique(&state.base, &p);
    let old_name = p.name.clone();
    let old_custom_sub = p.workflow.export_subdir.clone();

    if let Some(name) = patch.name {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err("项目名称不能为空".into());
        }
        p.name = trimmed;
    }
    if let Some(color) = patch.color {
        let trimmed = color.trim().to_string();
        if !trimmed.is_empty() {
            p.color = trimmed;
        }
    }
    if let Some(desc) = patch.description {
        p.description = desc.trim().to_string();
    }
    if let Some(glossary) = patch.glossary {
        p.glossary = glossary
            .into_iter()
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
    }
    if let Some(members) = patch.members {
        let mut seen_self = false;
        p.members = members
            .into_iter()
            .filter_map(|mut m| {
                m.name = m.name.trim().to_string();
                m.role = m.role.trim().to_string();
                if m.name.is_empty() {
                    return None;
                }
                if m.id.trim().is_empty() {
                    m.id = uuid::Uuid::new_v4().to_string();
                }
                // 确保至多只有一位成员被标记为「本人」
                if m.is_self {
                    if seen_self {
                        m.is_self = false;
                    } else {
                        seen_self = true;
                    }
                }
                let mut alias_seen = HashSet::new();
                m.aliases = m
                    .aliases
                    .into_iter()
                    .map(|a| a.trim().to_string())
                    .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case(&m.name) && alias_seen.insert(a.to_lowercase()))
                    .collect();
                Some(m)
            })
            .collect();
    }
    if let Some(workflow_patch) = patch.workflow {
        p.workflow.apply_patch(workflow_patch);
    }
    // P1-1：归档项目不清空正在录音的 Recording.project_id
    if let Some(archived) = patch.archived {
        p.archived = archived;
    }

    // P1-13：仅当首次补全、显式修改名称或显式修改自定义子目录时才重新计算稳定的 export_dir_slug
    let name_changed = p.name != old_name && p.workflow.export_subdir.trim().is_empty();
    let custom_sub_changed = p.workflow.export_subdir.trim() != old_custom_sub.trim();
    if p.export_dir_slug.trim().is_empty() || name_changed || custom_sub_changed {
        p.export_dir_slug = project::compute_export_dir_slug(&p);
    }
    p.updated_at = chrono::Local::now().to_rfc3339();

    let new_sub = project::export_subdir_name_unique(&state.base, &p);
    let s = settings::load(&state.base);
    if !s.export_dir.trim().is_empty() && old_sub != new_sub {
        migrate_project_exports(&state.base, &s.export_dir, &old_sub, &new_sub, &mut p);
    }
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn delete_project(app: AppHandle, state: State<'_, AppState>, id: String) -> Res<()> {
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;

    let old_proj = project::load(&state.base, &id).map_err(err)?;
    let old_sub = project::export_subdir_name_unique(&state.base, &old_proj);
    let old_managed_reports = old_proj.exported_report_files.clone();
    let s = settings::load(&state.base);

    // 1. 严格先解除全部关联会议的项目归属并确认持久化成功（P1-6）；
    //    若存在任意会议写盘失败，收集失败会议名直接返回 Err 中止删项目！
    let base = state.base.clone();
    let id_c = id.clone();
    let affected = tokio::task::spawn_blocking(move || project_transcripts(&base, &id_c))
        .await
        .map_err(err)?;

    let mut failed_meetings: Vec<String> = Vec::new();
    let mut detached_ids: Vec<String> = Vec::new();
    for t_snap in affected {
        let _t_guard = state.lock_transcript(&t_snap.id).await;
        let flock_res = store::acquire_file_lock(
            &state.base,
            &format!("transcript_{}", t_snap.id),
            std::time::Duration::from_secs(10),
        );
        let Ok(_tflock) = flock_res else {
            failed_meetings.push(format!("{}（获取文件锁超时）", t_snap.title));
            continue;
        };
        match store::load(&state.base, &t_snap.id) {
            Ok(mut t) => {
                if t.project_id.as_deref() == Some(id.as_str()) {
                    t.project_id = None;
                    t.workflow_status.clear();
                    t.workflow_error = None;
                    t.progress_note = None;
                    match update(&app, &state.base, &t) {
                        Ok(()) => detached_ids.push(t.id.clone()),
                        Err(e) => failed_meetings.push(format!("{}（{e}）", t.title)),
                    }
                }
            }
            Err(e) => {
                let not_found = e
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io_e| io_e.kind() == std::io::ErrorKind::NotFound);
                if !not_found {
                    failed_meetings.push(format!("{}（{e}）", t_snap.title));
                }
            }
        }
    }

    if !failed_meetings.is_empty() {
        return Err(format!(
            "以下关联会议解除项目归属失败，已中止删除项目：{}",
            failed_meetings.join("、")
        ));
    }

    // 2. 全部关联会议解除成功后，若当前正在录音且指向该项目，置空 Recording.project_id 防止悬空引用
    {
        let mut rec_guard = state.recorder.0.lock().unwrap();
        if let Some(rec) = rec_guard.as_mut() {
            if rec.project_id.as_deref() == Some(id.as_str()) {
                rec.project_id = None;
            }
        }
    }

    // 3. 安全清理旧项目导出目录（先删已迁移出的会议副本，再按受管清单清理总览与托管报告，绝不动用户自建 .md 与符号链接）
    if !s.export_dir.trim().is_empty() {
        for tid in &detached_ids {
            let _ = store::remove_exported_markdown(&s.export_dir, Some(&old_sub), tid);
        }
        let _ = project::remove_project_export_files(&s.export_dir, &old_sub, &id, &old_managed_reports);
    }

    project::delete(&state.base, &id).map_err(err)?;
    let _ = app.emit("project-deleted", id);
    Ok(())
}

#[tauri::command]
async fn refresh_project_overview(app: AppHandle, state: State<'_, AppState>, id: String) -> Res<Project> {
    let req_gen = state.next_overview_generation(&id);
    let base = state.base.clone();
    let id_c = id.clone();
    let (p_snap, ts, s) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let p = project::load(&base, &id_c)?;
        let ts = project_transcripts(&base, &id_c);
        let s = settings::load(&base);
        Ok((p, ts, s))
    })
    .await
    .map_err(err)?
    .map_err(err)?;

    let expected_overview = p_snap.overview.clone();
    let expected_overview_rev = p_snap.overview_rev;

    let overview = llm::generate_project_overview(&s, secrets::get(&state.base, "llm"), &p_snap, &ts)
        .await
        .map_err(err)?;

    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut latest = project::load(&state.base, &id).map_err(err)?;
    // P1-9：乐观并发保护，检查期间是否被人工编辑或有更新的总览刷新请求
    if latest.overview_rev != expected_overview_rev || latest.overview != expected_overview {
        return Err("项目总览在生成期间已被修改，已保留最新内容".into());
    }
    if state.overview_generation(&id) != req_gen {
        return Ok(latest);
    }
    let now = chrono::Local::now().to_rfc3339();
    latest.overview = Some(overview);
    latest.overview_updated_at = Some(now.clone());
    latest.overview_rev = latest.overview_rev.saturating_add(1);
    latest.updated_at = now;
    update_project(&app, &state.base, &mut latest).map_err(err)?;
    Ok(latest)
}

#[tauri::command]
async fn update_project_overview(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    overview: String,
) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    // 递增总览代际号与修订号，阻止在途自动刷新覆盖人工编辑（P1-9）
    state.next_overview_generation(&id);
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &id).map_err(err)?;
    let now = chrono::Local::now().to_rfc3339();
    p.overview = Some(overview);
    p.overview_updated_at = Some(now.clone());
    p.overview_rev = p.overview_rev.saturating_add(1);
    p.updated_at = now;
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn add_project_task(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    title: String,
    assignee: Option<String>,
    due: Option<String>,
) -> Res<Project> {
    let clean_title = title.trim().to_string();
    if clean_title.is_empty() {
        return Err("待办内容不能为空".into());
    }
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    let now = chrono::Local::now().to_rfc3339();
    let norm_assignee = project::normalize_assignee(&p, assignee);
    p.tasks.insert(
        0,
        ProjectTask {
            id: uuid::Uuid::new_v4().to_string(),
            title: clean_title,
            assignee: norm_assignee,
            due: clean_opt(due),
            status: "todo".into(),
            source_transcript_id: None,
            source_title: None,
            source_timestamp: None,
            completed_by_transcript_id: None,
            completed_by_title: None,
            created_at: now.clone(),
            updated_at: now.clone(),
        },
    );
    p.updated_at = now;
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn update_project_task(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    task_id: String,
    title: Option<String>,
    assignee: Option<String>,
    due: Option<String>,
    status: Option<String>,
) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    let now = chrono::Local::now().to_rfc3339();
    let task = p.tasks.iter_mut().find(|t| t.id == task_id).ok_or("待办不存在")?;
    if let Some(t) = title {
        let trimmed = t.trim().to_string();
        if !trimmed.is_empty() {
            task.title = trimmed;
        }
    }
    if let Some(a) = assignee {
        task.assignee = clean_opt(Some(a));
    }
    if let Some(d) = due {
        task.due = clean_opt(Some(d));
    }
    if let Some(st) = status {
        if st == "todo" || st == "done" {
            if st == "todo" {
                task.completed_by_transcript_id = None;
                task.completed_by_title = None;
            }
            task.status = st;
        }
    }
    task.updated_at = now.clone();
    p.updated_at = now;
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn delete_project_task(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    task_id: String,
) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    p.tasks.retain(|t| t.id != task_id);
    p.updated_at = chrono::Local::now().to_rfc3339();
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn add_project_decision(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    content: String,
    rationale: Option<String>,
) -> Res<Project> {
    let clean_content = content.trim().to_string();
    if clean_content.is_empty() {
        return Err("决策内容不能为空".into());
    }
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    let now = chrono::Local::now().to_rfc3339();
    p.decisions.insert(
        0,
        ProjectDecision {
            id: uuid::Uuid::new_v4().to_string(),
            content: clean_content,
            rationale: clean_opt(rationale),
            source_transcript_id: None,
            source_title: None,
            source_timestamp: None,
            created_at: now.clone(),
        },
    );
    p.updated_at = now;
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn update_project_decision(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    decision_id: String,
    content: Option<String>,
    rationale: Option<String>,
) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    let dec = p.decisions.iter_mut().find(|d| d.id == decision_id).ok_or("决策不存在")?;
    if let Some(c) = content {
        let trimmed = c.trim().to_string();
        if !trimmed.is_empty() {
            dec.content = trimmed;
        }
    }
    if let Some(r) = rationale {
        dec.rationale = clean_opt(Some(r));
    }
    p.updated_at = chrono::Local::now().to_rfc3339();
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn delete_project_decision(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    decision_id: String,
) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    p.decisions.retain(|d| d.id != decision_id);
    p.updated_at = chrono::Local::now().to_rfc3339();
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

/// 项目跨会议多轮 AI 问答：
/// - 按项目单飞锁 `asking_projects` 防止同一项目并发提问导致消息配对错乱（P2-4）；
/// - 失败时自动在 project_lock 内回滚刚刚落盘的 user 消息，避免残留孤儿 user 引发后续 Anthropic 400 死锁；
/// - 通过 chat_generations 代际号防 clear_project_chat 并发后写回孤立 assistant；
/// - 持久化检索到的原话证据引用 `citations` 供前端一键回放。
#[tauri::command]
async fn ask_project(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    question: String,
) -> Res<Project> {
    let q = question.trim().to_string();
    if q.is_empty() {
        return Err("提问内容不能为空".into());
    }
    // P2-4：按项目单飞锁，并发提问直接返回明确中文提示
    let _asking_guard = state
        .try_claim_asking(&project_id)
        .ok_or_else(|| "该项目正在回答上一个问题，请等待当前回答完成后再提问".to_string())?;

    let base = state.base.clone();
    let user_msg_id = uuid::Uuid::new_v4().to_string();

    // 1. 在 project_lock 内读取历史快照并写入当前用户提问，同时记录当前对话代际号
    let (snap, chat_gen) = {
        let _guard = state.project_lock.lock().await;
        let _pflock = store::acquire_file_lock(
            &base,
            &format!("project_{project_id}"),
            std::time::Duration::from_secs(10),
        )
        .map_err(err)?;
        let mut p = project::load(&base, &project_id).map_err(err)?;
        let snap = p.clone();
        let current_gen = state.chat_generation(&project_id);
        let now = chrono::Local::now().to_rfc3339();
        p.chat_history.push(ProjectChatMessage {
            id: user_msg_id.clone(),
            role: "user".into(),
            content: q.clone(),
            citations: vec![],
            created_at: now.clone(),
        });
        p.updated_at = now;
        update_project(&app, &base, &mut p).map_err(err)?;
        (snap, current_gen)
    };

    // 2. 在阻塞线程池读取关联会议逐字稿并调用 LLM
    let base_io = base.clone();
    let pid_io = project_id.clone();
    let (ts, s) = tokio::task::spawn_blocking(move || (project_transcripts(&base_io, &pid_io), settings::load(&base_io)))
        .await
        .map_err(err)?;

    let llm_res = llm::ask_project(&s, secrets::get(&base, "llm"), &snap, &ts, &q).await;
    match llm_res {
        Ok((answer, citations)) => {
            let _guard = state.project_lock.lock().await;
            let _pflock = store::acquire_file_lock(
                &base,
                &format!("project_{project_id}"),
                std::time::Duration::from_secs(10),
            )
            .map_err(err)?;
            let mut latest = project::load(&base, &project_id).map_err(err)?;
            // 若期间触发了 clear_project_chat 或原用户提问已不存在，丢弃过期在途回复防止孤立 assistant
            let still_valid = state.chat_generation(&project_id) == chat_gen
                && latest.chat_history.iter().any(|m| m.id == user_msg_id);
            if !still_valid {
                return Ok(latest);
            }
            let now = chrono::Local::now().to_rfc3339();
            latest.chat_history.push(ProjectChatMessage {
                id: uuid::Uuid::new_v4().to_string(),
                role: "assistant".into(),
                content: answer,
                citations,
                created_at: now.clone(),
            });
            latest.updated_at = now;
            update_project(&app, &base, &mut latest).map_err(err)?;
            Ok(latest)
        }
        Err(e) => {
            // 调用 LLM 失败时立刻回滚该条 user 消息并推送更新，彻底杜绝孤儿 user 污染对话协议
            let _guard = state.project_lock.lock().await;
            if state.chat_generation(&project_id) == chat_gen {
                if let Ok(_pflock) = store::acquire_file_lock(
                    &base,
                    &format!("project_{project_id}"),
                    std::time::Duration::from_secs(10),
                ) {
                    if let Ok(mut latest) = project::load(&base, &project_id) {
                        let before = latest.chat_history.len();
                        latest.chat_history.retain(|m| m.id != user_msg_id);
                        if latest.chat_history.len() != before {
                            latest.updated_at = chrono::Local::now().to_rfc3339();
                            let _ = update_project(&app, &base, &mut latest);
                        }
                    }
                }
            }
            Err(err(e))
        }
    }
}

#[tauri::command]
async fn clear_project_chat(app: AppHandle, state: State<'_, AppState>, project_id: String) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    state.bump_chat_generation(&project_id);
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    p.chat_history.clear();
    p.updated_at = chrono::Local::now().to_rfc3339();
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
async fn generate_project_report(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    kind: String,
    custom_instruction: Option<String>,
) -> Res<Project> {
    let base = state.base.clone();
    let pid_c = project_id.clone();
    let (snap, ts, s) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let snap = project::load(&base, &pid_c)?;
        let ts = project_transcripts(&base, &pid_c);
        let s = settings::load(&base);
        Ok((snap, ts, s))
    })
    .await
    .map_err(err)?
    .map_err(err)?;

    let (title, content) = llm::generate_project_report(
        &s,
        secrets::get(&state.base, "llm"),
        &snap,
        &ts,
        &kind,
        custom_instruction.as_deref(),
    )
    .await
    .map_err(err)?;

    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut latest = project::load(&state.base, &project_id).map_err(err)?;
    let now = chrono::Local::now().to_rfc3339();
    latest.reports.insert(
        0,
        ProjectReport {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            title,
            content,
            created_at: now.clone(),
        },
    );
    latest.updated_at = now;
    update_project(&app, &state.base, &mut latest).map_err(err)?;
    Ok(latest)
}

#[tauri::command]
async fn delete_project_report(
    app: AppHandle,
    state: State<'_, AppState>,
    project_id: String,
    report_id: String,
) -> Res<Project> {
    let _guard = state.project_lock.lock().await;
    let _pflock = store::acquire_file_lock(
        &state.base,
        &format!("project_{project_id}"),
        std::time::Duration::from_secs(10),
    )
    .map_err(err)?;
    let mut p = project::load(&state.base, &project_id).map_err(err)?;
    p.reports.retain(|r| r.id != report_id);
    p.updated_at = chrono::Local::now().to_rfc3339();
    update_project(&app, &state.base, &mut p).map_err(err)?;
    Ok(p)
}

#[tauri::command]
fn export_project_markdown(state: State<AppState>, project_id: String) -> Res<String> {
    let p = project::load(&state.base, &project_id).map_err(err)?;
    let metas = project_transcript_metas(&state.base, &project_id);
    Ok(project::format_project_markdown_with_meta(&p, &metas))
}

// ---------- 处理流水线 ----------

#[derive(Clone, PartialEq)]
enum JobMode {
    /// 完整离线转写 + 区分说话人 + 自动后处理（总结/命名/项目沉淀）
    Full,
    /// 实时转写已有全文：后台补做说话人聚类并回填 + 自动后处理
    RefineAndPostProcess,
    /// 已有全文且无需说话人精修：仅按配置自动总结/命名/项目沉淀
    PostProcessOnly,
    /// 用户手动点击「生成/重新生成总结」：无视 auto_summary 开关强制生成总结
    ForceSummarize,
    /// 仅把已有记录同步提取到所属项目台账（携带预期归属项目 ID 防排队改派串写）
    SyncProjectOnly { expected_project_id: Option<String> },
}

fn engine_label(s: &Settings) -> String {
    if s.asr_engine == "api" {
        format!("API · {}", s.asr_api_model)
    } else {
        format!("本地 · {}", s.local_model)
    }
}

/// 原子占位并派发后台处理任务：具备 per-transcript 单飞保护，明确返回受理状态（P1-5）。
fn spawn_job(app: AppHandle, id: String, mode: JobMode) -> JobEnqueueResult {
    let state = app.state::<AppState>();
    let Some(active_guard) = state.try_claim_job(&id) else {
        return JobEnqueueResult::already_running("该会议已有后台处理任务正在运行，请稍候");
    };
    tauri::async_runtime::spawn(async move {
        let _guard = active_guard;
        let is_sync_only = matches!(mode, JobMode::SyncProjectOnly { .. });
        let res = run_job(&app, &id, mode).await;
        let state = app.state::<AppState>();
        if let Err(e) = res {
            let _t_guard = state.lock_transcript(&id).await;
            if let Ok(_flock) = store::acquire_file_lock(
                &state.base,
                &format!("transcript_{id}"),
                std::time::Duration::from_secs(10),
            ) {
                if let Ok(mut t) = store::load(&state.base, &id) {
                    if is_sync_only {
                        t.workflow_status = "error".into();
                        t.workflow_error = Some(e.to_string());
                    } else {
                        t.status = "error".into();
                        t.error = Some(e.to_string());
                    }
                    let _ = update(&app, &state.base, &t);
                }
            }
        }
    });
    JobEnqueueResult::queued()
}

struct TurnPlan {
    turns: Vec<diarize::Turn>,
    mic: Vec<f32>,
    sys: Vec<f32>,
}

/// 规划语音活动分段与说话人归属。
/// 单路单人或关闭说话人区分时，仍保留语音活动区间（speaker 置空），过滤大段静音底噪以防 Whisper 漏识或幻觉。
fn plan_turns(
    base: &PathBuf,
    s: &Settings,
    mixed: &[f32],
    tracks: &[String],
    duration: f64,
) -> anyhow::Result<Option<TurnPlan>> {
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
        let mut turns = diarize::plan(
            diarize::dual(&mic, &sys, dual_model, if s.diarize { s.num_speakers } else { 1 })?,
            duration,
        );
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

/// 在锁内安全更新单条会议的局部字段（含跨进程文件锁）：若记录已被用户删除直接返回 `Ok(false)` 绝不复活。
async fn patch_transcript_if_exists<F>(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    refresh_project_md: bool,
    f: F,
) -> anyhow::Result<bool>
where
    F: FnOnce(&mut Transcript),
{
    let _t_guard = state.lock_transcript(id).await;
    let _flock = store::acquire_file_lock(
        &state.base,
        &format!("transcript_{id}"),
        std::time::Duration::from_secs(10),
    )?;
    let Ok(mut latest) = store::load(&state.base, id) else {
        return Ok(false);
    };
    f(&mut latest);
    update_with_export_opt(app, &state.base, &latest, refresh_project_md)?;
    Ok(true)
}

/// 双边事务提交台账沉淀结果（P1-4 & P1-6 & P1-7）：
/// - 按全局锁序获取跨进程文件锁（先 project 后 transcript）；
/// - 严格校验 `latest_t.project_id == Some(expected_pid)`，不符返回 `Ok(None)` 立即取消；
/// - 先写项目再写会议；若会议写盘失败，立刻回滚项目文件并返回 `Err`，绝不造成单边不一致或发送虚假成功事件。
fn commit_project_sync_tx(
    base: &PathBuf,
    transcript_id: &str,
    expected_pid: &str,
    extracted: project::ExtractedProjectUpdate,
    prev_workflow_status: &str,
    prev_progress_note: Option<String>,
) -> anyhow::Result<Option<(Project, Transcript, (usize, usize, usize))>> {
    let _pflock = store::acquire_file_lock(
        base,
        &format!("project_{expected_pid}"),
        std::time::Duration::from_secs(10),
    )?;
    let _tflock = store::acquire_file_lock(
        base,
        &format!("transcript_{transcript_id}"),
        std::time::Duration::from_secs(10),
    )?;

    // 会议已被用户删除 -> 立即取消，绝不复活也不污染项目台账
    let Ok(mut latest_t) = store::load(base, transcript_id) else {
        return Ok(None);
    };
    // P1-4：落盘前再次校验归属项目严格匹配预期，防改派后串写旧项目
    if latest_t.project_id.as_deref() != Some(expected_pid) {
        return Ok(None);
    }
    let Ok(mut proj) = project::load(base, expected_pid) else {
        return Ok(None);
    };

    let progress_note = extracted
        .progress_note
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(|x| x.to_string());

    let proj_before = proj.clone();
    let counts = project::apply_extracted_updates_with_context(
        &mut proj,
        &latest_t.id,
        &latest_t.title,
        &latest_t.segments,
        extracted,
        prev_workflow_status,
        prev_progress_note,
    );

    // 第一阶段：写入项目台账
    project::save(base, &proj)?;

    // 第二阶段：写入会议同步状态；若失败立即回滚项目文件并返回错误
    if progress_note.is_some() {
        latest_t.progress_note = progress_note;
    }
    latest_t.workflow_status = "synced".into();
    latest_t.workflow_error = None;
    if let Err(e) = store::save(base, &latest_t) {
        let _ = project::save(base, &proj_before);
        anyhow::bail!("写入会议同步状态失败，已回滚项目台账变更：{e}");
    }

    Ok(Some((proj, latest_t, counts)))
}

/// 将单场会议的结构化进展、待办与决策提取并沉淀到所属项目台账：
/// - P1-4：在拿到 `ledger_sem` 许可后、LLM 返回后、以及最终落盘前均严格校验 `latest_t.project_id == expected_project_id`；
/// - P1-6：通过 `commit_project_sync_tx` 确保项目与会议两侧均写盘成功后再广播更新与 `"project-sync-summary"`；
/// - P1-9：自动滚动刷新项目总览前领取 `overview_gen` 并校验 `overview_rev`，绝不覆盖用户手动编辑或更新的刷新结果。
async fn sync_to_project_ledger(
    app: &AppHandle,
    base: &PathBuf,
    transcript_id: &str,
    expected_project_id: Option<String>,
    allow_auto_overview: bool,
) {
    let state = app.state::<AppState>();
    let Ok(_sem_permit) = state.ledger_sem.clone().acquire_owned().await else {
        return;
    };

    // 1. 拿到信号量许可后，锁内校验 expected_project_id、记录旧工作流状态并标记 extracting
    let (t_snap, pid, proj_snap, prev_workflow_status, prev_progress_note) = {
        let _t_guard = state.lock_transcript(transcript_id).await;
        let Ok(_flock) = store::acquire_file_lock(
            base,
            &format!("transcript_{transcript_id}"),
            std::time::Duration::from_secs(10),
        ) else {
            return;
        };
        let Ok(mut t) = store::load(base, transcript_id) else {
            return;
        };
        // P1-4：若调用方指定了预期项目 ID，拿到执行许可后发现已改派立即取消
        if let Some(ref expected) = expected_project_id {
            if t.project_id.as_deref() != Some(expected.as_str()) {
                return;
            }
        }
        let Some(pid) = t.project_id.clone() else {
            return;
        };
        let Ok(proj_snap) = project::load(base, &pid) else {
            return;
        };
        let prev_ws = if t.workflow_status == "extracting" {
            String::new()
        } else {
            t.workflow_status.clone()
        };
        let prev_pn = t.progress_note.clone();
        t.workflow_status = "extracting".into();
        t.workflow_error = None;
        if update_with_export_opt(app, base, &t, false).is_err() {
            return;
        }
        (t, pid, proj_snap, prev_ws, prev_pn)
    };

    let s = settings::load(base);
    let key = secrets::get(base, "llm");
    match llm::extract_project_updates(&s, key.clone(), &proj_snap, &t_snap).await {
        Ok(extracted) => {
            // 2. LLM 返回后先快速检查一次归属是否已变更
            if let Ok(check_t) = store::load(base, transcript_id) {
                if check_t.project_id.as_deref() != Some(pid.as_str()) {
                    return;
                }
            } else {
                return;
            }

            // 3. 按严格锁序（先 project_lock 再 transcript_lock）执行双边事务落盘
            let tx_res = {
                let _p_guard = state.project_lock.lock().await;
                let _t_guard = state.lock_transcript(transcript_id).await;
                commit_project_sync_tx(
                    base,
                    transcript_id,
                    &pid,
                    extracted,
                    &prev_workflow_status,
                    prev_progress_note,
                )
            };

            let (mut proj, latest_t, (added_tasks, completed_tasks, added_decisions)) = match tx_res {
                Ok(Some(v)) => v,
                Ok(None) => return, // 期间会议被删除或改派，已安全取消
                Err(e) => {
                    let _t_guard = state.lock_transcript(transcript_id).await;
                    if let Ok(_flock) = store::acquire_file_lock(
                        base,
                        &format!("transcript_{transcript_id}"),
                        std::time::Duration::from_secs(10),
                    ) {
                        if let Ok(mut cur_t) = store::load(base, transcript_id) {
                            if cur_t.project_id.as_deref() == Some(pid.as_str()) {
                                cur_t.workflow_status = "error".into();
                                cur_t.workflow_error = Some(format!("写入项目台账失败：{e}"));
                                let _ = update_with_export_opt(app, base, &cur_t, false);
                            }
                        }
                    }
                    return;
                }
            };

            // 4. 两侧均落盘成功后，记录文件签名、在 project_lock + project_{pid} 锁内安全同步导出与清单，再广播状态
            state.record_written_path(&base.join("projects").join(format!("{}.json", proj.id)));
            state.record_written_path(&base.join("transcripts").join(format!("{}.json", latest_t.id)));
            if !s.export_dir.trim().is_empty() {
                if latest_t.status == "done" {
                    let sub = project::export_subdir_name_unique(base, &proj);
                    let _ = store::sync_export_markdown_in_subdir(&s.export_dir, Some(&sub), Some(&proj.name), &latest_t);
                }
                let _p_guard = state.project_lock.lock().await;
                if let Some(patched_p) = sync_project_export_patch_manifest(app, base, &proj.id) {
                    proj = patched_p;
                }
            }
            emit_project(app, &proj);
            emit_transcript(app, &latest_t);

            let summary_event = ProjectSyncSummaryEvent {
                project_id: proj.id.clone(),
                project_name: proj.name.clone(),
                transcript_id: latest_t.id.clone(),
                transcript_title: latest_t.title.clone(),
                added_tasks,
                completed_tasks,
                added_decisions,
            };
            let should_refresh_overview = allow_auto_overview && proj.workflow.auto_update_overview;
            let _ = app.emit("project-sync-summary", summary_event);

            if should_refresh_overview {
                let req_gen = state.next_overview_generation(&pid);
                let base_io = base.clone();
                let pid_io = pid.clone();
                if let Ok(Ok((p_for_ov, ts))) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                    Ok((project::load(&base_io, &pid_io)?, project_transcripts(&base_io, &pid_io)))
                })
                .await
                {
                    let expected_ov = p_for_ov.overview.clone();
                    let expected_ov_rev = p_for_ov.overview_rev;
                    if let Ok(ov) = llm::generate_project_overview(&s, key, &p_for_ov, &ts).await {
                        let _guard = state.project_lock.lock().await;
                        if state.overview_generation(&pid) == req_gen {
                            if let Ok(_pflock) = store::acquire_file_lock(
                                base,
                                &format!("project_{pid}"),
                                std::time::Duration::from_secs(10),
                            ) {
                                if let Ok(mut latest_p) = project::load(base, &pid) {
                                    // P1-9：仅当总览未被人工编辑且没有更新的请求时才写回
                                    if latest_p.overview_rev == expected_ov_rev && latest_p.overview == expected_ov {
                                        let now = chrono::Local::now().to_rfc3339();
                                        latest_p.overview = Some(ov);
                                        latest_p.overview_updated_at = Some(now.clone());
                                        latest_p.overview_rev = latest_p.overview_rev.saturating_add(1);
                                        latest_p.updated_at = now;
                                        let _ = update_project(app, base, &mut latest_p);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Err(e) => {
            let _t_guard = state.lock_transcript(transcript_id).await;
            if let Ok(_flock) = store::acquire_file_lock(
                base,
                &format!("transcript_{transcript_id}"),
                std::time::Duration::from_secs(10),
            ) {
                if let Ok(mut latest_t) = store::load(base, transcript_id) {
                    // 仅当会议仍属于原项目时记录失败，避免覆盖新项目状态
                    if latest_t.project_id.as_deref() == Some(pid.as_str()) {
                        latest_t.workflow_status = "error".into();
                        latest_t.workflow_error = Some(format!("项目台账提取失败：{e}"));
                        let _ = update_with_export_opt(app, base, &latest_t, false);
                    }
                }
            }
        }
    }
}

async fn run_job(app: &AppHandle, id: &str, mode: JobMode) -> anyhow::Result<()> {
    let state = app.state::<AppState>();
    let base = state.base.clone();
    let s = settings::load(&base);

    if let JobMode::SyncProjectOnly { expected_project_id } = mode {
        sync_to_project_ledger(app, &base, id, expected_project_id, true).await;
        return Ok(());
    }

    match mode {
        JobMode::Full => {
            let _guard = state.job_lock.lock().await;
            let (audio_path, tracks, proj_id_opt) = {
                let _t_guard = state.lock_transcript(id).await;
                let Ok(t) = store::load(&base, id) else {
                    return Ok(());
                };
                (t.audio_path.clone(), t.tracks.clone(), t.project_id.clone())
            };
            let proj = proj_id_opt.as_deref().and_then(|pid| project::load(&base, pid).ok());
            // 继承项目术语词表与常驻成员姓名，提升转写专有名词准确率
            let asr_s = project::effective_asr_settings(&s, proj.as_ref());
            let eng = engine_label(&asr_s);

            if !patch_transcript_if_exists(app, &state, id, false, |t| {
                t.status = "transcribing".into();
                t.error = None;
                t.engine = eng.clone();
            })
            .await?
            {
                return Ok(());
            }

            let path = PathBuf::from(&audio_path);
            let samples = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<f32>> {
                let raw = audio::decode_to_16k_mono(&path)?;
                Ok(audio::enhance_speech(&raw))
            })
            .await??;
            let duration = samples.len() as f64 / audio::TARGET_RATE as f64;

            // 1) 区分说话人，得到每个人的发言时段
            if !patch_transcript_if_exists(app, &state, id, false, |t| {
                t.duration = duration;
                t.status = "diarizing".into();
            })
            .await?
            {
                return Ok(());
            }

            let samples = Arc::new(samples);
            let (b2, s2, tracks2, mixed) = (base.clone(), asr_s.clone(), tracks.clone(), samples.clone());
            let plan = tokio::task::spawn_blocking(move || plan_turns(&b2, &s2, &mixed, &tracks2, duration)).await?;
            let (turns, mic, sys, diar_err) = match plan {
                Ok(Some(p)) => (p.turns, p.mic, p.sys, None),
                Ok(None) => (vec![], vec![], vec![], None),
                Err(e) => {
                    let fallback = diarize::plan_with(diarize::vad_turns(&samples), duration, 2.2, 0.25, 0.45);
                    (fallback, vec![], vec![], Some(format!("区分说话人失败，已按不区分处理：{e}")))
                }
            };

            // 2) 按时段切出音频片段（我→麦克风轨，对方→系统声音轨），逐段转写
            if !patch_transcript_if_exists(app, &state, id, false, |t| {
                t.status = "transcribing".into();
            })
            .await?
            {
                return Ok(());
            }

            let progress: transcribe::Progress = {
                let app = app.clone();
                let id = id.to_string();
                Arc::new(move |p: i32| {
                    let _ = app.emit("transcribe-progress", JobProgress { id: id.clone(), progress: p });
                })
            };
            let mut segments = if asr_s.asr_engine == "api" {
                let pieces = build_pieces(&turns, &samples, &mic, &sys);
                transcribe::api(&asr_s, secrets::get(&base, "asr"), &pieces, progress).await?
            } else if asr_s.local_model == models::SENSE_VOICE_ID {
                let cache = state.sense_voice.clone();
                let model_path = models::file_path(&base, models::SENSE_VOICE_MODEL);
                let tokens_path = models::file_path(&base, models::SENSE_VOICE_TOKENS);
                let (s2, turns2, samples2) = (asr_s.clone(), turns.clone(), samples.clone());
                tokio::task::spawn_blocking(move || {
                    let pieces = build_pieces(&turns2, &samples2, &mic, &sys);
                    transcribe::sense_voice(&cache, model_path, tokens_path, &s2, &pieces, progress)
                })
                .await??
            } else {
                let cache = state.whisper.clone();
                let model_path = models::model_path(&base, &asr_s.local_model);
                let (s2, turns2, samples2) = (asr_s.clone(), turns.clone(), samples.clone());
                tokio::task::spawn_blocking(move || {
                    let pieces = build_pieces(&turns2, &samples2, &mic, &sys);
                    transcribe::local(&cache, model_path, &s2.local_model, &s2, &pieces, progress)
                })
                .await??
            };
            let mut speakers = if turns.is_empty() {
                vec![]
            } else {
                diarize::finalize(&mut segments)
            };

            // 锁内重读最新记录：若期间已被删除则直接退出不复活；若存在只回填转写产出字段，保留用户期间修改的标题与项目
            let wrote = patch_transcript_if_exists(app, &state, id, true, |latest| {
                let latest_proj = latest
                    .project_id
                    .as_deref()
                    .and_then(|pid| project::load(&base, pid).ok());
                project::apply_self_speaker_name(&mut speakers, latest_proj.as_ref());
                latest.duration = duration;
                latest.speakers = speakers;
                latest.segments = segments;
                latest.error = diar_err;
                latest.status = "done".into();
            })
            .await?;
            if !wrote {
                return Ok(());
            }
        }
        JobMode::RefineAndPostProcess => {
            let _guard = state.job_lock.lock().await;
            let snap = {
                let _t_guard = state.lock_transcript(id).await;
                let _flock = store::acquire_file_lock(
                    &base,
                    &format!("transcript_{id}"),
                    std::time::Duration::from_secs(10),
                )?;
                let Ok(mut t) = store::load(&base, id) else {
                    return Ok(());
                };
                t.status = "diarizing".into();
                update_with_export_opt(app, &base, &t, false)?;
                t
            };

            let (b2, s2, mut t2) = (base.clone(), s.clone(), snap);
            let refine_res = tokio::task::spawn_blocking(move || -> anyhow::Result<Transcript> {
                refine_live_speakers(&b2, &s2, &mut t2)?;
                Ok(t2)
            })
            .await?;

            let wrote = patch_transcript_if_exists(app, &state, id, true, |latest| {
                match refine_res {
                    Ok(mut refined) => {
                        let latest_proj = latest
                            .project_id
                            .as_deref()
                            .and_then(|pid| project::load(&base, pid).ok());
                        project::apply_self_speaker_name(&mut refined.speakers, latest_proj.as_ref());
                        // 若用户期间没有手动增删段落，仅回填每段的说话人标签与说话人列表，保留用户编辑过的文字
                        if latest.segments.len() == refined.segments.len() {
                            for (dst, src) in latest.segments.iter_mut().zip(refined.segments.iter()) {
                                dst.speaker = src.speaker.clone();
                            }
                            latest.speakers = refined.speakers;
                        } else {
                            latest.speakers = refined.speakers;
                            latest.segments = refined.segments;
                        }
                        latest.error = None;
                    }
                    Err(e) => {
                        latest.error = Some(format!("说话人区分失败，已保留实时转录结果：{e}"));
                    }
                }
                latest.status = "done".into();
            })
            .await?;
            if !wrote {
                return Ok(());
            }
        }
        JobMode::PostProcessOnly | JobMode::ForceSummarize | JobMode::SyncProjectOnly { .. } => {}
    }

    // 3) 后处理阶段（自动总结 / 自动命名 / 项目台账沉淀，全程带 P1-9 乐观并发保护）
    let t_snap = {
        let _t_guard = state.lock_transcript(id).await;
        match store::load(&base, id) {
            Ok(t) => t,
            Err(_) => return Ok(()), // 记录已被用户删除，直接中止
        }
    };
    if t_snap.segments.is_empty() {
        return Ok(());
    }
    let expected_title = t_snap.title.clone();
    let expected_title_rev = t_snap.title_rev;
    let expected_summary = t_snap.summary.clone();
    let expected_summary_rev = t_snap.summary_rev;

    let proj = t_snap
        .project_id
        .as_deref()
        .and_then(|pid| project::load(&base, pid).ok());
    let force_summary = mode == JobMode::ForceSummarize;

    if !force_summary && !s.auto_summary {
        // 关闭了自动总结但开启了自动命名（且用户未手动命名）时，后台尝试用 AI 起标题
        if s.auto_title && is_default_title(&t_snap.title) {
            if let Ok(new_title) =
                llm::generate_title(&s, secrets::get(&base, "llm"), &t_snap.segments, &t_snap.speakers).await
            {
                let _ = patch_transcript_if_exists(app, &state, id, true, |cur| {
                    if is_default_title(&cur.title)
                        && cur.title_rev == expected_title_rev
                        && cur.title == expected_title
                    {
                        cur.title = new_title;
                        cur.title_rev = cur.title_rev.saturating_add(1);
                    }
                })
                .await;
            }
        }
        // 即使关闭全局自动总结，若所属项目开启了自动提取台账，仍可根据逐字稿沉淀项目台账
        if proj.as_ref().is_some_and(|p| p.workflow.auto_extract) {
            sync_to_project_ledger(app, &base, id, t_snap.project_id.clone(), true).await;
        }
        return Ok(());
    }

    if !patch_transcript_if_exists(app, &state, id, false, |latest| {
        latest.status = "summarizing".into();
        latest.error = None;
    })
    .await?
    {
        return Ok(());
    }

    let key = secrets::get(&base, "llm");
    let need_title = s.auto_title && is_default_title(&t_snap.title);
    let (sum_res, title_opt) = if need_title {
        let (sr, tr) = tokio::join!(
            llm::summarize_with_project(&s, key.clone(), &t_snap.segments, &t_snap.speakers, proj.as_ref()),
            llm::generate_title(&s, key, &t_snap.segments, &t_snap.speakers),
        );
        (sr, tr.ok())
    } else {
        (
            llm::summarize_with_project(&s, key, &t_snap.segments, &t_snap.speakers, proj.as_ref()).await,
            None,
        )
    };

    // 锁内重读最新记录：若已被用户删除立即返回不复活；若期间用户手动改过标题或总结则放弃覆盖（P1-9）
    let mut latest_project_id: Option<String> = None;
    let mut sum_succeeded = false;
    let wrote = patch_transcript_if_exists(app, &state, id, true, |latest| {
        if let Some(new_title) = title_opt {
            if is_default_title(&latest.title)
                && latest.title_rev == expected_title_rev
                && latest.title == expected_title
            {
                latest.title = new_title;
                latest.title_rev = latest.title_rev.saturating_add(1);
            }
        }
        match sum_res {
            Ok(sum) => {
                let manually_edited =
                    latest.summary_rev != expected_summary_rev || latest.summary != expected_summary;
                if manually_edited {
                    // 发现用户在 LLM 等待期间手动编辑了总结，绝不覆盖手写内容
                    latest.status = "done".into();
                    latest.error = Some("总结在 AI 生成期间已被手动修改，已保留您的最新内容".into());
                } else {
                    latest.summary = Some(sum);
                    latest.summary_rev = latest.summary_rev.saturating_add(1);
                    latest.status = "done".into();
                    latest.error = None;
                    sum_succeeded = true;
                }
            }
            Err(e) => {
                // 转录已完成，总结失败只记录错误，不丢转录。
                latest.status = "done".into();
                latest.error = Some(format!("总结失败：{e}"));
            }
        }
        latest_project_id = latest.project_id.clone();
    })
    .await?;

    if !wrote {
        return Ok(());
    }

    if sum_succeeded {
        // 总结成功后，若属于某项目且开启了自动提取，串联执行「提取待办与决策 → 沉淀项目台账（→ 可选滚动总览）」
        let latest_proj = latest_project_id
            .as_deref()
            .and_then(|pid| project::load(&base, pid).ok());
        if latest_proj.as_ref().is_some_and(|p| p.workflow.auto_extract) {
            sync_to_project_ledger(app, &base, id, latest_project_id, true).await;
        }
    }
    Ok(())
}

/// 将损坏或无法解码的恢复快照重命名隔离为 `.corrupt_recovery_*`（绝不直接销毁用户唯一音频副本，P0-R4）。
fn quarantine_corrupt_recovery_files(base: &PathBuf) {
    let rec_wav = recorder::recovery_wav_path(base);
    let rec_meta = recorder::recovery_meta_path(base);
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let dir = base.join("recordings");
    if rec_wav.exists() {
        let _ = std::fs::rename(&rec_wav, dir.join(format!(".corrupt_recovery_{stamp}.wav")));
    }
    if rec_meta.exists() {
        let _ = std::fs::rename(&rec_meta, dir.join(format!(".corrupt_recovery_{stamp}.json")));
    }
}

/// 启动时检测并恢复上次异常退出/崩溃遗留的 `.active_recovery.wav`（P0-4 & P0-R4）：
/// - 解码失败或异常音频改为重命名隔离为 `.corrupt_recovery_*`，不直接删除；
/// - 严格先复制正式音频文件并确认 `store::save` 成功后，才清理原始恢复快照；
///   若写盘失败则保留原始恢复快照并清理孤儿副本，确保下次启动可再次恢复。
fn recover_interrupted_recording(base: &PathBuf) -> Option<Transcript> {
    let rec_wav = recorder::recovery_wav_path(base);
    if !rec_wav.exists() {
        return None;
    }
    let meta_opt: Option<recorder::RecoveryMeta> = std::fs::read_to_string(recorder::recovery_meta_path(base))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let samples = match audio::decode_to_16k_mono(&rec_wav) {
        Ok(s) if s.len() >= audio::TARGET_RATE as usize / 2 => s,
        _ => {
            quarantine_corrupt_recovery_files(base);
            return None;
        }
    };
    let duration = samples.len() as f64 / audio::TARGET_RATE as f64;
    let id = uuid::Uuid::new_v4().to_string();
    let dest = base.join("recordings").join(format!("{id}.wav"));

    // 先复制正式音频（保留原始恢复快照直到记录写盘成功）
    if std::fs::copy(&rec_wav, &dest).is_err() {
        let _ = std::fs::remove_file(&dest);
        return None;
    }

    let created_at = meta_opt
        .as_ref()
        .map(|m| m.started_at.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| chrono::Local::now().to_rfc3339());
    let project_id = meta_opt
        .and_then(|m| m.project_id)
        .filter(|pid| project::load(base, pid).is_ok());
    let time_tag = chrono::Local::now().format("%Y-%m-%d %H:%M");
    let t = Transcript {
        id,
        title: format!("已恢复的未完成录音 {time_tag}"),
        created_at,
        source: "recording".into(),
        audio_path: dest.to_string_lossy().to_string(),
        duration,
        status: "error".into(),
        error: Some("上次录音意外中断，已自动恢复音频，可试听或点击「重新转写」".into()),
        engine: String::new(),
        segments: vec![],
        summary: None,
        tracks: vec![],
        speakers: vec![],
        project_id,
        workflow_status: String::new(),
        workflow_error: None,
        progress_note: None,
        title_rev: 0,
        summary_rev: 0,
    };
    if store::save(base, &t).is_ok() {
        // 正式音频复制与 Transcript JSON 落盘均确认成功后才清理原始恢复快照
        recorder::cleanup_recovery_files(base);
        Some(t)
    } else {
        // 写盘失败：移除孤儿副本并完整保留 .active_recovery.wav/.json 供下次启动继续恢复
        let _ = std::fs::remove_file(&dest);
        None
    }
}

/// 扫描指定数据目录下的全部 `.json` 文件时间戳快照，用于启动初始化与外部变更检测（P1-10）。
fn collect_json_stamps(dir: &std::path::Path) -> HashMap<PathBuf, (std::time::SystemTime, u64)> {
    let mut map = HashMap::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "json") {
                if let Ok(meta) = entry.metadata() {
                    if let Ok(mtime) = meta.modified() {
                        map.insert(p, (mtime, meta.len()));
                    }
                }
            }
        }
    }
    map
}

/// 桌面端轻量后台监听（每 3 秒检查 transcripts/ 与 projects/ 文件 mtime 变化）：
/// 发现外部进程（如 MCP）写入更新时增量重载并向前端推送 `transcript-updated` / `project-updated`（P1-10）。
fn spawn_external_change_watcher(
    app: AppHandle,
    base: PathBuf,
    known_stamps: Arc<std::sync::Mutex<HashMap<PathBuf, (std::time::SystemTime, u64)>>>,
) {
    let t_dir = base.join("transcripts");
    let p_dir = base.join("projects");
    // 建立初始基线，避免启动首次扫描重复广播全量记录
    {
        let mut g = known_stamps.lock().unwrap();
        g.extend(collect_json_stamps(&t_dir));
        g.extend(collect_json_stamps(&p_dir));
    }

    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await; // 跳过立即触发的第 0 拍
        loop {
            interval.tick().await;
            let t_dir_c = t_dir.clone();
            let p_dir_c = p_dir.clone();
            let stamps_c = known_stamps.clone();
            let changes = tokio::task::spawn_blocking(move || {
                let cur_t = collect_json_stamps(&t_dir_c);
                let cur_p = collect_json_stamps(&p_dir_c);
                let mut updated_t: Vec<Transcript> = Vec::new();
                let mut updated_p: Vec<Project> = Vec::new();

                let mut guard = stamps_c.lock().unwrap();
                for (path, stamp) in &cur_t {
                    if guard.get(path) != Some(stamp) {
                        if let Ok(raw) = std::fs::read_to_string(path) {
                            if let Ok(t) = serde_json::from_str::<Transcript>(&raw) {
                                updated_t.push(t);
                            }
                        }
                        guard.insert(path.clone(), *stamp);
                    }
                }
                for (path, stamp) in &cur_p {
                    if guard.get(path) != Some(stamp) {
                        if let Ok(raw) = std::fs::read_to_string(path) {
                            if let Ok(p) = serde_json::from_str::<Project>(&raw) {
                                updated_p.push(p);
                            }
                        }
                        guard.insert(path.clone(), *stamp);
                    }
                }
                (updated_t, updated_p)
            })
            .await;

            if let Ok((ts, ps)) = changes {
                for t in ts {
                    emit_transcript(&app, &t);
                }
                for p in ps {
                    emit_project(&app, &p);
                }
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if mcp::try_run_from_args(std::env::args()) {
        return;
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.app_handle().state::<AppState>();
                if !state.allow_exit.load(Ordering::SeqCst) && is_recording_protected(&state) {
                    api.prevent_close();
                    notify_recording_exit_requested(window.app_handle(), &state);
                }
            }
        })
        .setup(|app| {
            let base = app.path().app_data_dir()?;
            std::fs::create_dir_all(&base)?;
            // 上次退出时没跑完的任务标记为中断。
            for mut t in store::list(&base) {
                let mut changed = false;
                if matches!(t.status.as_str(), "queued" | "transcribing" | "diarizing" | "summarizing") {
                    t.status = "error".into();
                    t.error = Some("上次处理被中断，可点击「重新转写」".into());
                    changed = true;
                }
                if t.workflow_status == "extracting" {
                    t.workflow_status = "error".into();
                    t.workflow_error = Some("上次项目台账提取被中断，可重新同步".into());
                    changed = true;
                }
                if changed {
                    let _ = store::save(&base, &t);
                }
            }
            // P0-4：若检测到未清理的录音恢复快照 WAV，自动恢复为「已恢复的未完成录音」记录
            let _ = recover_interrupted_recording(&base);

            let whisper = Arc::new(transcribe::WhisperCache::default());
            let sense_voice = Arc::new(transcribe::SenseVoiceCache::default());
            // 启动时后台异步预热已下载的本地语音模型，首次点击录音 0 秒冷启动
            live::warmup_models(base.clone(), whisper.clone(), sense_voice.clone());
            let known_file_stamps = Arc::new(std::sync::Mutex::new(HashMap::new()));
            spawn_external_change_watcher(app.handle().clone(), base.clone(), known_file_stamps.clone());

            app.manage(AppState {
                base,
                downloads: Default::default(),
                recorder: Default::default(),
                live: Default::default(),
                recording_starting: Arc::new(AtomicBool::new(false)),
                recording_saving: Arc::new(AtomicBool::new(false)),
                allow_exit: Arc::new(AtomicBool::new(false)),
                whisper,
                sense_voice,
                job_lock: Default::default(),
                ledger_sem: Arc::new(tokio::sync::Semaphore::new(2)),
                project_lock: Default::default(),
                transcript_locks: Default::default(),
                active_jobs: Default::default(),
                chat_generations: Default::default(),
                asking_projects: Default::default(),
                overview_generations: Default::default(),
                known_file_stamps,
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
            force_exit_app,
            import_files,
            list_transcripts,
            get_transcript,
            delete_transcript,
            rename_transcript,
            assign_transcript_project,
            ai_rename_transcript,
            update_segment,
            update_summary,
            rename_speaker,
            set_segment_speaker,
            retranscribe,
            resummarize,
            sync_transcript_to_project,
            sync_all_project_transcripts,
            undo_project_sync,
            save_text_file,
            export_audio,
            list_projects,
            get_project,
            create_project,
            update_project_meta,
            delete_project,
            refresh_project_overview,
            update_project_overview,
            add_project_task,
            update_project_task,
            delete_project_task,
            add_project_decision,
            update_project_decision,
            delete_project_decision,
            ask_project,
            clear_project_chat,
            generate_project_report,
            delete_project_report,
            export_project_markdown,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            let state = app_handle.state::<AppState>();
            if !state.allow_exit.load(Ordering::SeqCst) && is_recording_protected(&state) {
                api.prevent_exit();
                notify_recording_exit_requested(app_handle, &state);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_patch_applies_only_specified_fields() {
        let mut cfg = project::ProjectWorkflowConfig {
            auto_extract: true,
            auto_update_overview: false,
            summary_prompt: "自定义模板".into(),
            export_subdir: "alpha".into(),
        };
        let patch: ProjectWorkflowPatch = serde_json::from_str(r#"{"auto_update_overview": true}"#).unwrap();
        cfg.apply_patch(patch);
        assert!(cfg.auto_extract);
        assert!(cfg.auto_update_overview);
        assert_eq!(cfg.summary_prompt, "自定义模板");
        assert_eq!(cfg.export_subdir, "alpha");
    }

    #[test]
    fn rename_speaker_syncs_only_matching_transcript_tasks() {
        let mut p = project::new_project("测试项目".into(), None, None);
        let now = chrono::Local::now().to_rfc3339();
        p.tasks = vec![
            ProjectTask {
                id: "t1".into(),
                title: "任务1".into(),
                assignee: Some("对方 1".into()),
                due: None,
                status: "todo".into(),
                source_transcript_id: Some("tr-1".into()),
                source_title: Some("第1次会议".into()),
                source_timestamp: None,
                completed_by_transcript_id: None,
                completed_by_title: None,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            ProjectTask {
                id: "t2".into(),
                title: "另一场会议的任务".into(),
                assignee: Some("对方 1".into()),
                due: None,
                status: "todo".into(),
                source_transcript_id: Some("tr-2".into()),
                source_title: Some("第2次会议".into()),
                source_timestamp: None,
                completed_by_transcript_id: None,
                completed_by_title: None,
                created_at: now.clone(),
                updated_at: now,
            },
        ];
        let updated = sync_speaker_rename_to_project_tasks(&mut p, "tr-1", "对方 1", "张老师");
        assert_eq!(updated, 1);
        assert_eq!(p.tasks[0].assignee.as_deref(), Some("张老师"));
        assert_eq!(p.tasks[1].assignee.as_deref(), Some("对方 1"));
    }

    #[test]
    fn apply_self_speaker_name_replaces_default_me() {
        let mut p = project::new_project("自研项目".into(), None, None);
        p.members.push(ProjectMember {
            id: "m1".into(),
            name: "李华".into(),
            role: "负责人".into(),
            is_self: true,
            aliases: vec!["小李".into()],
        });
        let mut speakers = vec![
            store::Speaker { id: "me".into(), name: "我".into() },
            store::Speaker { id: "other".into(), name: "对方".into() },
        ];
        project::apply_self_speaker_name(&mut speakers, Some(&p));
        assert_eq!(speakers[0].name, "李华");
        assert_eq!(speakers[1].name, "对方");
    }

    #[test]
    fn recover_interrupted_recording_restores_wav_and_cleans_temp_files() {
        // 回归测试（P0-4）：检测未清理的 .active_recovery.wav 时自动生成「已恢复的未完成录音」记录
        let tmp = std::env::temp_dir().join(format!("tingji-rec-recover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let p = project::new_project("恢复归属项目".into(), None, None);
        project::save(&tmp, &p).unwrap();

        // 构造 1 秒 16kHz 正弦波快照
        let samples: Vec<f32> = (0..16_000)
            .map(|i| 0.2 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16_000.0).sin())
            .collect();
        let meta = recorder::RecoveryMeta {
            started_at: "2026-12-26T11:00:00+08:00".into(),
            source: recorder::Source::Mic,
            project_id: Some(p.id.clone()),
        };
        recorder::write_recovery_snapshot(&tmp, Some((samples, 16_000)), None, &meta).unwrap();
        assert!(recorder::recovery_wav_path(&tmp).exists());

        let recovered = recover_interrupted_recording(&tmp).expect("应成功恢复未完成录音");
        assert!(recovered.title.starts_with("已恢复的未完成录音"));
        assert_eq!(recovered.project_id.as_deref(), Some(p.id.as_str()));
        assert!(recovered.duration >= 0.9);
        assert!(std::path::Path::new(&recovered.audio_path).exists());
        assert!(!recorder::recovery_wav_path(&tmp).exists());
        assert!(!recorder::recovery_meta_path(&tmp).exists());

        let loaded = store::load(&tmp, &recovered.id).unwrap();
        assert_eq!(loaded.title, recovered.title);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn recover_interrupted_recording_preserves_snapshot_on_save_failure_and_quarantines_corrupt_wav() {
        // 回归测试（P0-R4）：
        // 1. store::save 失败时完整保留原始恢复快照，恢复写权限后二次启动能成功恢复；
        // 2. 损坏的恢复 WAV 重命名隔离为 .corrupt_recovery_* 而非直接销毁。
        let tmp = std::env::temp_dir().join(format!("tingji-rec-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let samples: Vec<f32> = (0..16_000)
                .map(|i| 0.2 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16_000.0).sin())
                .collect();
            let meta = recorder::RecoveryMeta {
                started_at: "2026-12-26T11:30:00+08:00".into(),
                source: recorder::Source::Mic,
                project_id: None,
            };
            recorder::write_recovery_snapshot(&tmp, Some((samples, 16_000)), None, &meta).unwrap();

            // 模拟 transcripts 目录只读导致首次启动 store::save 失败
            let t_dir = tmp.join("transcripts");
            std::fs::create_dir_all(&t_dir).unwrap();
            let orig_perm = std::fs::metadata(&t_dir).unwrap().permissions();
            let mut ro_perm = orig_perm.clone();
            ro_perm.set_mode(0o555);
            std::fs::set_permissions(&t_dir, ro_perm).unwrap();

            let first_try = recover_interrupted_recording(&tmp);
            std::fs::set_permissions(&t_dir, orig_perm).unwrap();

            assert!(first_try.is_none());
            assert!(
                recorder::recovery_wav_path(&tmp).exists(),
                "首次恢复写盘失败后必须保留原始 .active_recovery.wav 供下次重试"
            );
            assert!(recorder::recovery_meta_path(&tmp).exists());

            // 权限恢复后二次启动应顺利恢复并清理快照
            let second_try = recover_interrupted_recording(&tmp);
            assert!(second_try.is_some());
            assert!(!recorder::recovery_wav_path(&tmp).exists());
        }

        // 损坏的 WAV 文件必须隔离重命名为 .corrupt_recovery_*.wav 而非直接删除
        let rec_dir = tmp.join("recordings");
        std::fs::create_dir_all(&rec_dir).unwrap();
        std::fs::write(recorder::recovery_wav_path(&tmp), b"not-a-valid-wav").unwrap();
        assert!(recover_interrupted_recording(&tmp).is_none());
        assert!(!recorder::recovery_wav_path(&tmp).exists());
        let quarantined = std::fs::read_dir(&rec_dir)
            .unwrap()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with(".corrupt_recovery_") && n.ends_with(".wav"))
            });
        assert!(quarantined, "损坏的恢复文件应隔离保存而不是直接删除");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn migrate_project_exports_case_only_rename_preserves_exported_files() {
        // 回归测试（P2-R3）：仅改变大小写改名目录（如 Alpha -> alpha）时跳过旧目录清理，绝不误删刚写好的 Markdown
        let tmp = std::env::temp_dir().join(format!("tingji-case-mig-{}", uuid::Uuid::new_v4()));
        let export_dir = tmp.join("exports");
        std::fs::create_dir_all(&export_dir).unwrap();

        let mut p = project::new_project("Alpha".into(), None, Some("大小写改名测试".into()));
        let old_sub = project::export_subdir_name(&p);
        project::save(&tmp, &p).unwrap();

        let t = Transcript {
            id: "abcd1234-5678-90ef-1111-222222222222".into(),
            title: "项目评审会".into(),
            created_at: "2026-12-26T10:00:00+08:00".into(),
            source: "recording".into(),
            audio_path: String::new(),
            duration: 60.0,
            status: "done".into(),
            error: None,
            engine: "local".into(),
            segments: vec![store::Segment::new(0.0, 5.0, "讨论内容".into())],
            summary: Some("纪要".into()),
            tracks: vec![],
            speakers: vec![],
            project_id: Some(p.id.clone()),
            workflow_status: "synced".into(),
            workflow_error: None,
            progress_note: None,
            title_rev: 0,
            summary_rev: 0,
        };
        store::save(&tmp, &t).unwrap();
        store::sync_export_markdown_in_subdir(export_dir.to_str().unwrap(), Some(&old_sub), Some(&p.name), &t)
            .unwrap();

        // 仅改大小写：Alpha -> alpha
        p.name = "alpha".into();
        p.export_dir_slug = project::compute_export_dir_slug(&p);
        let new_sub = project::export_subdir_name(&p);
        assert_ne!(old_sub, new_sub);
        assert!(is_same_export_dir(export_dir.to_str().unwrap(), &old_sub, &new_sub));

        migrate_project_exports(&tmp, export_dir.to_str().unwrap(), &old_sub, &new_sub, &mut p);

        let target_dir = export_dir.join(&new_sub);
        assert!(target_dir.join("_项目总览与台账.md").exists());
        let meeting_md_exists = std::fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.ends_with("_abcd1234.md"))
            });
        assert!(meeting_md_exists, "仅大小写改名迁移后绝不能误删刚写入的会议 Markdown");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn commit_project_sync_tx_cancels_when_reassigned_and_rolls_back_on_transcript_write_failure() {
        // 回归测试（P1-4 & P1-6）：
        // 1. 会议在排队或等待期间改派到另一项目时，事务提交直接取消且不污染原项目；
        // 2. 会议写盘失败时，自动回滚刚刚写入的项目台账，绝不出现单边成功。
        let tmp = std::env::temp_dir().join(format!("tingji-sync-tx-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let p_a = project::new_project("项目A".into(), None, None);
        let p_b = project::new_project("项目B".into(), None, None);
        project::save(&tmp, &p_a).unwrap();
        project::save(&tmp, &p_b).unwrap();

        let mut t = Transcript {
            id: "tr-reassign-01".into(),
            title: "跨项目测试会议".into(),
            created_at: "2026-12-26T12:00:00+08:00".into(),
            source: "recording".into(),
            audio_path: String::new(),
            duration: 20.0,
            status: "done".into(),
            error: None,
            engine: "local".into(),
            segments: vec![],
            summary: Some("纪要内容".into()),
            tracks: vec![],
            speakers: vec![],
            project_id: Some(p_b.id.clone()), // 已被改派给项目 B
            workflow_status: String::new(),
            workflow_error: None,
            progress_note: None,
            title_rev: 0,
            summary_rev: 0,
        };
        store::save(&tmp, &t).unwrap();

        let extracted = project::ExtractedProjectUpdate {
            progress_note: Some("项目A阶段推进".into()),
            new_tasks: vec![project::ExtractedTaskInput {
                title: "项目A新待办".into(),
                ..Default::default()
            }],
            completed_task_ids: vec![],
            new_decisions: vec![],
        };

        // 1. 预期归属为项目 A，但会议已改派到项目 B -> 必须直接取消（返回 Ok(None)）且不污染项目 A/B
        let res = commit_project_sync_tx(&tmp, &t.id, &p_a.id, extracted.clone(), "", None).unwrap();
        assert!(res.is_none());
        assert!(project::load(&tmp, &p_a.id).unwrap().tasks.is_empty());
        assert!(project::load(&tmp, &p_b.id).unwrap().tasks.is_empty());

        // 2. 模拟会议写盘失败（仅在 Unix 下用只读目录阻断原子写临时文件创建）-> 必须报错并回滚项目 A
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            t.project_id = Some(p_a.id.clone());
            store::save(&tmp, &t).unwrap();

            let t_dir = tmp.join("transcripts");
            let orig_perm = std::fs::metadata(&t_dir).unwrap().permissions();
            let mut ro_perm = orig_perm.clone();
            ro_perm.set_mode(0o555);
            std::fs::set_permissions(&t_dir, ro_perm).unwrap();

            let err_res = commit_project_sync_tx(&tmp, &t.id, &p_a.id, extracted, "", None);
            // 立即恢复权限以便断言和清理
            std::fs::set_permissions(&t_dir, orig_perm).unwrap();

            assert!(err_res.is_err(), "会议写盘失败时必须返回错误");
            let p_after = project::load(&tmp, &p_a.id).unwrap();
            assert!(p_after.tasks.is_empty(), "会议写盘失败后项目台账必须完整回滚");
            assert!(p_after.sync_batches.is_empty(), "会议写盘失败后项目批次记录必须完整回滚");
            let t_after = store::load(&tmp, &t.id).unwrap();
            assert_ne!(t_after.workflow_status, "synced");
        }

        // 3. 正常沉淀后模拟撤销阶段会议写盘失败 -> 必须回滚项目撤销操作，保留原台账与批次
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let ok_extracted = project::ExtractedProjectUpdate {
                progress_note: Some("正常沉淀成功".into()),
                new_tasks: vec![project::ExtractedTaskInput {
                    title: "可回滚测试待办".into(),
                    ..Default::default()
                }],
                completed_task_ids: vec![],
                new_decisions: vec![],
            };
            let committed = commit_project_sync_tx(&tmp, &t.id, &p_a.id, ok_extracted, "", None).unwrap();
            assert!(committed.is_some());
            assert_eq!(project::load(&tmp, &p_a.id).unwrap().tasks.len(), 1);
            assert_eq!(store::load(&tmp, &t.id).unwrap().workflow_status, "synced");

            let t_dir = tmp.join("transcripts");
            let orig_perm = std::fs::metadata(&t_dir).unwrap().permissions();
            let mut ro_perm = orig_perm.clone();
            ro_perm.set_mode(0o555);
            std::fs::set_permissions(&t_dir, ro_perm).unwrap();

            let undo_err = undo_project_sync_tx(&tmp, &p_a.id, &t.id);
            std::fs::set_permissions(&t_dir, orig_perm).unwrap();

            assert!(undo_err.is_err(), "撤销时会议写盘失败必须返回错误");
            assert_eq!(project::load(&tmp, &p_a.id).unwrap().tasks.len(), 1, "撤销失败时项目待办必须回滚保持不变");
            assert_eq!(store::load(&tmp, &t.id).unwrap().workflow_status, "synced");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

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
            return transcribe::sense_voice(
                &cache,
                dir.join("model.int8.onnx"),
                dir.join("tokens.txt"),
                &s,
                pieces,
                progress,
            )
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
