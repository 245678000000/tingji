use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    /// 秒
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// 说话人 id，对应 Transcript.speakers
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

impl Segment {
    pub fn new(start: f64, end: f64, text: String) -> Self {
        Self { start, end, text, speaker: None }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Speaker {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transcript {
    pub id: String,
    pub title: String,
    pub created_at: String,
    /// "recording" | "file"
    pub source: String,
    pub audio_path: String,
    pub duration: f64,
    /// "queued" | "diarizing" | "transcribing" | "summarizing" | "done" | "error"
    pub status: String,
    pub error: Option<String>,
    pub engine: String,
    pub segments: Vec<Segment>,
    pub summary: Option<String>,
    /// 分轨音频（麦克风 / 系统声音），仅当两路同时录制时存在
    #[serde(default)]
    pub tracks: Vec<String>,
    #[serde(default)]
    pub speakers: Vec<Speaker>,
    /// 归属项目 ID（None 表示未归类/收件箱）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// 项目工作流台账提取状态："" | "extracting" | "synced" | "error"
    #[serde(default)]
    pub workflow_status: String,
    /// 项目工作流台账提取错误信息（不影响转写和纪要本体）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_error: Option<String>,
    /// 本场会议对项目的一句话阶段进展（供项目时间线展示）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    /// 标题乐观并发修订号（防异步 AI 命名覆盖人工修改）
    #[serde(default)]
    pub title_rev: u64,
    /// 总结乐观并发修订号（防异步 AI 总结覆盖人工修改）
    #[serde(default)]
    pub summary_rev: u64,
}

/// 轻量会议元数据（跳过庞大 segments 数组反序列化，供项目时间线与导出汇总高频调用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptMeta {
    pub id: String,
    pub title: String,
    pub created_at: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub progress_note: Option<String>,
}

/// 严格校验记录/项目 ID：仅允许 `[A-Za-z0-9_-]` 且非空，彻底杜绝路径穿越。
pub(crate) fn validate_id(id: &str) -> anyhow::Result<()> {
    if id.is_empty() || id.len() > 128 {
        anyhow::bail!("非法的标识 ID");
    }
    if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        anyhow::bail!("标识 ID 包含非法字符");
    }
    Ok(())
}

/// 唯一临时文件原子写入：使用 `{name}.{pid}.{uuid}.tmp` 落盘并执行 `sync_all()` 后再 rename，
/// 并在支持的平台同步父目录，确保崩溃/断电不丢提交且避免并发截断损毁。
pub(crate) fn atomic_write(target: &Path, data: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;

    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("目标路径缺少父目录"))?;
    std::fs::create_dir_all(parent)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));

    let write_res = (|| -> anyhow::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    if let Err(e) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }

    // 在类 Unix 平台上同步父目录项，确保目录元数据持久落盘
    #[cfg(unix)]
    if let Ok(dir_file) = std::fs::File::open(parent) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

/// 零外部依赖跨进程 OS 原生文件锁守卫：基于标准库 `File::try_lock()` 实现内核级独占锁。
/// - 进程正常退出或崩溃（含 SIGKILL）均由操作系统内核自动释放，彻底杜绝 60s 陈旧锁误接管与旧守卫误删新锁；
/// - 锁文件持久保留在 `{base}/.locks/{key}.lock` 不删除，确保跨进程始终锁在同一 inode 上。
pub(crate) struct CrossProcessLock {
    file: std::fs::File,
}

impl Drop for CrossProcessLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// 获取指定资源键的跨进程 OS 原生独占文件锁（受 `timeout` 严格限制）。
pub(crate) fn acquire_file_lock(
    base: &Path,
    key: &str,
    timeout: std::time::Duration,
) -> anyhow::Result<CrossProcessLock> {
    let safe_key: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(128)
        .collect();
    if safe_key.is_empty() {
        anyhow::bail!("非法的跨进程锁键名");
    }
    let lock_dir = base.join(".locks");
    std::fs::create_dir_all(&lock_dir)?;
    let lock_path = lock_dir.join(format!("{safe_key}.lock"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(&lock_path)?;
    let deadline = std::time::Instant::now() + timeout;

    loop {
        match file.try_lock() {
            Ok(()) => return Ok(CrossProcessLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    anyhow::bail!("等待跨进程文件锁超时（{safe_key}）");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

/// 在跨进程文件锁内读取最新会议记录、执行局部字段补丁并原子写回，防止 MCP 与桌面端互相覆盖。
pub(crate) fn update_transcript_locked<F, R>(base: &PathBuf, id: &str, patch: F) -> anyhow::Result<(Transcript, R)>
where
    F: FnOnce(&mut Transcript) -> anyhow::Result<R>,
{
    validate_id(id)?;
    let _lock = acquire_file_lock(base, &format!("transcript_{id}"), std::time::Duration::from_secs(10))?;
    let mut t = load(base, id)?;
    let out = patch(&mut t)?;
    save(base, &t)?;
    Ok((t, out))
}

/// 安全校验受管理目录（绝不跟随符号链接，严格限制在 canonicalize(root) 内部）。
/// - 当 `create_missing == true` 时，按组件逐级安全创建不存在的子目录并校验；
/// - 当 `create_missing == false` 时，不创建新目录，仅对已存在的每一级路径执行符号链接与越界校验。
pub(crate) fn ensure_safe_managed_dir(root: &Path, target: &Path) -> anyhow::Result<PathBuf> {
    ensure_safe_managed_dir_inner(root, target, false)
}

/// 创建并安全校验受管理目录（用于写入前准备目标导出目录与 reports 子目录）。
pub(crate) fn ensure_safe_managed_dir_create(root: &Path, target: &Path) -> anyhow::Result<PathBuf> {
    ensure_safe_managed_dir_inner(root, target, true)
}

fn ensure_safe_managed_dir_inner(root: &Path, target: &Path, create_missing: bool) -> anyhow::Result<PathBuf> {
    // 1. 校验导出根目录本身存在性及符号链接检查
    match std::fs::symlink_metadata(root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                anyhow::bail!("受管理根目录为符号链接，已拒绝访问：{}", root.display());
            }
            if !meta.file_type().is_dir() {
                anyhow::bail!("受管理根目录不是有效目录：{}", root.display());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if create_missing {
                std::fs::create_dir_all(root)?;
            } else {
                anyhow::bail!("受管理根目录不存在：{}", root.display());
            }
        }
        Err(e) => return Err(e.into()),
    }

    let canon_root = std::fs::canonicalize(root)?;

    // 2. 强制要求 target 严格位于 root 之下，禁止 .. 或绝对路径逃逸
    let rel = target
        .strip_prefix(root)
        .map_err(|_| anyhow::anyhow!("目标目录不在受管理根目录内：{}", target.display()))?;

    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(part) => {
                cur.push(part);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            anyhow::bail!("受管理子目录为符号链接，已拒绝访问：{}", cur.display());
                        }
                        if !meta.file_type().is_dir() {
                            anyhow::bail!("受管理路径不是目录：{}", cur.display());
                        }
                        let canon_cur = std::fs::canonicalize(&cur)?;
                        if !canon_cur.starts_with(&canon_root) {
                            anyhow::bail!("受管理目录越出根目录边界：{}", cur.display());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if create_missing {
                            std::fs::create_dir(&cur)?;
                            // 创建后再次验证元数据与规范路径，防竞态替换
                            let meta = std::fs::symlink_metadata(&cur)?;
                            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                                anyhow::bail!("创建受管理目录后检测到非法路径类型：{}", cur.display());
                            }
                            let canon_cur = std::fs::canonicalize(&cur)?;
                            if !canon_cur.starts_with(&canon_root) {
                                anyhow::bail!("新建受管理目录越出根目录边界：{}", cur.display());
                            }
                        } else {
                            // 目录尚未存在，后续不再有文件需要访问
                            return Ok(cur);
                        }
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            std::path::Component::CurDir => {}
            _ => anyhow::bail!("受管理目录包含非法路径组件：{}", target.display()),
        }
    }

    if cur.exists() {
        let canon_target = std::fs::canonicalize(&cur)?;
        if !canon_target.starts_with(&canon_root) {
            anyhow::bail!("受管理目标目录越出根目录边界：{}", cur.display());
        }
    }
    Ok(cur)
}

/// 校验受管理目录下的单个文件：拒绝符号链接并验证父目录仍在受管理根目录之内。
pub(crate) fn ensure_safe_managed_file(root: &Path, file_path: &Path) -> anyhow::Result<()> {
    let parent = file_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("文件路径缺少父目录"))?;
    ensure_safe_managed_dir(root, parent)?;
    if let Ok(meta) = std::fs::symlink_metadata(file_path) {
        if meta.file_type().is_symlink() {
            anyhow::bail!("目标文件为符号链接，已拒绝操作：{}", file_path.display());
        }
        if !meta.file_type().is_file() {
            anyhow::bail!("目标路径不是普通文件：{}", file_path.display());
        }
    }
    Ok(())
}

fn dir(base: &Path) -> PathBuf {
    base.join("transcripts")
}

fn record_path(base: &Path, id: &str) -> anyhow::Result<PathBuf> {
    validate_id(id)?;
    let d = dir(base);
    let p = d.join(format!("{id}.json"));
    if p.parent() != Some(d.as_path()) {
        anyhow::bail!("非法的记录存储路径");
    }
    Ok(p)
}

pub fn save(base: &PathBuf, t: &Transcript) -> anyhow::Result<()> {
    let target = record_path(base, &t.id)?;
    let json = serde_json::to_string_pretty(t)?;
    atomic_write(&target, json.as_bytes())
}

pub fn load(base: &PathBuf, id: &str) -> anyhow::Result<Transcript> {
    let target = record_path(base, id)?;
    let s = std::fs::read_to_string(target)?;
    Ok(serde_json::from_str(&s)?)
}

pub fn list(base: &PathBuf) -> Vec<Transcript> {
    let mut out: Vec<Transcript> = std::fs::read_dir(dir(base))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

/// 轻量扫描全部会议元数据（避免反复反序列化大段逐字稿文本）。
pub fn list_meta(base: &Path) -> Vec<TranscriptMeta> {
    let mut out: Vec<TranscriptMeta> = std::fs::read_dir(dir(base))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

pub fn delete(base: &PathBuf, id: &str) -> anyhow::Result<()> {
    let target = record_path(base, id)?;
    if let Ok(t) = load(base, id) {
        // 只删除 App 自己录制的音频；导入的文件属于用户，不动。
        if t.source == "recording" {
            let _ = std::fs::remove_file(&t.audio_path);
            for p in &t.tracks {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    std::fs::remove_file(target)?;
    Ok(())
}

fn fmt_clock(sec: f64) -> String {
    let s = sec.max(0.0).floor() as u64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let r = s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{r:02}")
    } else {
        format!("{m:02}:{r:02}")
    }
}

fn fmt_duration(sec: f64) -> String {
    if sec <= 0.0 {
        return "0 秒".into();
    }
    let m = (sec / 60.0).round() as u64;
    if m < 1 {
        format!("{} 秒", sec.round() as u64)
    } else if m < 60 {
        format!("{m} 分钟")
    } else {
        format!("{} 小时 {} 分", m / 60, m % 60)
    }
}

/// 将会议记录格式化为结构化 Markdown（供 MCP 读取与本地文件夹自动同步共用）。
#[allow(dead_code)]
pub fn format_markdown(t: &Transcript, include_segments: bool) -> String {
    format_markdown_with_project(t, None, include_segments)
}

/// 将会议记录格式化为结构化 Markdown（可选携带所属项目名称）。
pub fn format_markdown_with_project(t: &Transcript, project_name: Option<&str>, include_segments: bool) -> String {
    let project_part = project_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|n| format!(" · 项目：{n}"))
        .unwrap_or_default();
    let mut lines = vec![
        format!("# {}", t.title),
        String::new(),
        format!(
            "> ID: `{}`{} · 时间：{} · 时长：{} · 引擎：{}",
            t.id,
            project_part,
            t.created_at,
            fmt_duration(t.duration),
            if t.engine.is_empty() { "未知" } else { &t.engine }
        ),
        String::new(),
    ];

    if let Some(note) = t.progress_note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("> 阶段进展：{note}"));
        lines.push(String::new());
    }

    if let Some(sum) = t.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(sum.to_string());
        lines.push(String::new());
        if include_segments {
            lines.push("---".into());
            lines.push(String::new());
        }
    }

    if include_segments {
        lines.push("## 转录稿".into());
        lines.push(String::new());
        if t.segments.is_empty() {
            lines.push("*(暂无转录文本)*".into());
        } else {
            for s in &t.segments {
                let spk = s
                    .speaker
                    .as_ref()
                    .and_then(|id| t.speakers.iter().find(|sp| &sp.id == id))
                    .map(|sp| format!(" {}", sp.name))
                    .unwrap_or_default();
                lines.push(format!("**[{}]{}** {}", fmt_clock(s.start), spk, s.text));
                lines.push(String::new());
            }
        }
    }
    lines.join("\n")
}

/// 判断是否为 Windows 保留设备名（CON/PRN/AUX/NUL/COM1..9/LPT1..9）。
fn is_windows_reserved_name(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or(s).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// 跨平台安全清洗文件名/子目录名（支持自定义最大字符数限制，修复纯空格点号、尾随点及 Windows 保留设备名）。
pub(crate) fn sanitize_filename_with_limit(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let truncated: String = trimmed.chars().take(max_chars).collect();
    let final_str = truncated.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if final_str.is_empty() {
        "未命名记录".into()
    } else if is_windows_reserved_name(final_str) {
        format!("_{final_str}")
    } else {
        final_str.to_string()
    }
}

/// 跨平台安全清洗文件名/子目录名（默认最大 60 字符）。
pub(crate) fn sanitize_filename(s: &str) -> String {
    sanitize_filename_with_limit(s, 60)
}

/// 校验已生成的稳定导出子目录名（严禁二次截断破坏唯一后缀，仅阻断路径分隔符/控制字符/保留名）。
pub(crate) fn validate_subdir_component(subdir: &str) -> anyhow::Result<String> {
    let trimmed = subdir.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        anyhow::bail!("导出子目录名非法");
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
    {
        anyhow::bail!("导出子目录名包含非法字符");
    }
    if trimmed.ends_with('.') || trimmed.ends_with(' ') || is_windows_reserved_name(trimmed) {
        anyhow::bail!("导出子目录名不符合跨平台命名规范");
    }
    Ok(trimmed.to_string())
}

/// 清洗导出文件名前缀日期，仅允许 `YYYY-MM-DD` 或纯 `[A-Za-z0-9_-]`，严防畸形 created_at 夹带 `../` 导致目录穿越。
pub(crate) fn safe_date_prefix(created_at: &str) -> String {
    let raw: String = created_at.chars().take(10).collect();
    if raw.len() == 10
        && raw.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
    {
        return raw;
    }
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "undated".into()
    } else {
        cleaned
    }
}

fn export_target_dir(export_dir: &str, subdir: Option<&str>) -> anyhow::Result<Option<(PathBuf, PathBuf)>> {
    let dir_str = export_dir.trim();
    if dir_str.is_empty() {
        return Ok(None);
    }
    let root = PathBuf::from(dir_str);
    let target = match subdir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sub) => {
            // 优先原样保留已验证的稳定子目录名（绝不再调用 sanitize_filename 截断回 60 字符）
            let safe_sub = match validate_subdir_component(sub) {
                Ok(v) => v,
                Err(_) => sanitize_filename(sub),
            };
            root.join(safe_sub)
        }
        None => root.clone(),
    };
    Ok(Some((root, target)))
}

/// 清理指定导出目录中对应会议短 ID 的孤儿 Markdown 文件（用于删除/迁移项目/改名子目录）。
/// 操作前严格校验受管理目录及目标文件非符号链接，防止目录逃逸误删外部文件。
pub fn remove_exported_markdown(export_dir: &str, subdir: Option<&str>, transcript_id: &str) -> anyhow::Result<()> {
    let Some((root, out_dir)) = export_target_dir(export_dir, subdir)? else {
        return Ok(());
    };
    if !root.exists() {
        return Ok(());
    }
    ensure_safe_managed_dir(&root, &out_dir)?;
    if !out_dir.exists() {
        return Ok(());
    }
    let short_id: String = transcript_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(8)
        .collect();
    if short_id.is_empty() {
        return Ok(());
    }
    let suffix = format!("_{short_id}.md");
    if let Ok(entries) = std::fs::read_dir(&out_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&suffix))
            {
                if ensure_safe_managed_file(&root, &p).is_ok() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }
    Ok(())
}

/// 当设置了自动导出目录且记录已完成时，将 Markdown 同步写入目标目录（先写新文件成功再删旧文件）。
pub fn sync_export_markdown(export_dir: &str, t: &Transcript) -> anyhow::Result<()> {
    sync_export_markdown_in_subdir(export_dir, None, None, t)
}

/// 支持按项目子目录自动同步导出 Markdown（先做符号链接防御与原子写入新文件，确认成功后再删同 ID 旧文件）。
pub fn sync_export_markdown_in_subdir(
    export_dir: &str,
    subdir: Option<&str>,
    project_name: Option<&str>,
    t: &Transcript,
) -> anyhow::Result<()> {
    if t.status != "done" {
        return Ok(());
    }
    let Some((root, out_dir)) = export_target_dir(export_dir, subdir)? else {
        return Ok(());
    };
    ensure_safe_managed_dir_create(&root, &out_dir)?;

    let short_id: String = t
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(8)
        .collect();
    let short_id = if short_id.is_empty() { "record".to_string() } else { short_id };
    let suffix = format!("_{short_id}.md");
    let date_prefix = safe_date_prefix(&t.created_at);
    let file_name = format!("{}_{}{}", date_prefix, sanitize_filename(&t.title), suffix);
    let target = out_dir.join(&file_name);
    ensure_safe_managed_file(&root, &target)?;

    // 严格先写入新文件成功，再清理重命名前的同 ID 旧文件，避免断电或磁盘满导致新旧双失
    let content = format_markdown_with_project(t, project_name, true);
    atomic_write(&target, content.as_bytes())?;

    if let Ok(entries) = std::fs::read_dir(&out_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p != target
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(&suffix))
            {
                if ensure_safe_managed_file(&root, &p).is_ok() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_transcript_json_deserializes_cleanly() {
        let legacy = r#"{
            "id": "abc",
            "title": "旧版会议",
            "created_at": "2026-11-28T10:00:00+08:00",
            "source": "recording",
            "audio_path": "/tmp/a.wav",
            "duration": 12.0,
            "status": "done",
            "error": null,
            "engine": "local",
            "segments": [],
            "summary": null,
            "tracks": [],
            "speakers": []
        }"#;
        let t: Transcript = serde_json::from_str(legacy).unwrap();
        assert_eq!(t.project_id, None);
        assert_eq!(t.workflow_status, "");
        assert_eq!(t.workflow_error, None);
        assert_eq!(t.progress_note, None);
    }

    #[test]
    fn validate_id_blocks_path_traversal() {
        assert!(validate_id("abc-123_XYZ").is_ok());
        assert!(validate_id("../settings").is_err());
        assert!(validate_id("foo/bar").is_err());
        assert!(validate_id("a..b").is_err());
        assert!(validate_id("").is_err());
        assert!(validate_id("with space").is_err());
    }

    #[test]
    fn sanitize_filename_handles_edge_cases_and_windows_reserved() {
        assert_eq!(sanitize_filename(". ."), "未命名记录");
        assert_eq!(sanitize_filename(".. .."), "未命名记录");
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_filename("com1"), "_com1");
        // 截断后尾随点与空格必须被剥离
        let long_with_dot = format!("{}.", "a".repeat(59));
        assert!(!sanitize_filename(&long_with_dot).ends_with('.'));
        // 畸形日期前缀不可穿越路径
        let bad_date = safe_date_prefix("../../etc/passwd");
        assert!(!bad_date.contains('/') && !bad_date.contains(".."));
        assert_eq!(safe_date_prefix("2026-12-26T09:00:00+08:00"), "2026-12-26");
    }

    #[test]
    fn store_rejects_traversal_on_load_and_delete() {
        let tmp = std::env::temp_dir().join(format!("tingji-store-sec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("settings.json"), "{}").unwrap();
        assert!(load(&tmp, "../settings").is_err());
        assert!(delete(&tmp, "../settings").is_err());
        assert!(tmp.join("settings.json").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn concurrent_atomic_saves_never_corrupt_or_leave_tmp_files() {
        let tmp = std::env::temp_dir().join(format!("tingji-store-conc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut handles = Vec::new();
        for i in 0..8 {
            let dir = tmp.clone();
            handles.push(std::thread::spawn(move || {
                for j in 0..10 {
                    let t = Transcript {
                        id: "shared-id-01".into(),
                        title: format!("并发写入-{i}-{j}"),
                        created_at: "2026-12-26T09:00:00+08:00".into(),
                        source: "recording".into(),
                        audio_path: String::new(),
                        duration: 10.0,
                        status: "done".into(),
                        error: None,
                        engine: "local".into(),
                        segments: vec![],
                        summary: None,
                        tracks: vec![],
                        speakers: vec![],
                        project_id: None,
                        workflow_status: String::new(),
                        workflow_error: None,
                        progress_note: None,
                        title_rev: 0,
                        summary_rev: 0,
                    };
                    save(&dir, &t).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // 最终文件必可完整反序列化，且不残留任何 .tmp 文件
        let loaded = load(&tmp, "shared-id-01").unwrap();
        assert!(loaded.title.starts_with("并发写入-"));
        let leftover_tmp = std::fs::read_dir(tmp.join("transcripts"))
            .unwrap()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "tmp"));
        assert!(!leftover_tmp);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn os_native_cross_process_lock_blocks_and_releases_cleanly() {
        // 回归测试（P1-R6）：OS 原生独占文件锁在持锁期间严格互斥，释放后立即重获且不删除锁文件
        let tmp = std::env::temp_dir().join(format!("tingji-os-lock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let guard1 = acquire_file_lock(&tmp, "transcript_lock_test", std::time::Duration::from_secs(2)).unwrap();
        let lock_file = tmp.join(".locks").join("transcript_lock_test.lock");
        assert!(lock_file.exists());

        // 同键并发抢锁在短超时内必须失败（不被误接管）
        let contender = acquire_file_lock(&tmp, "transcript_lock_test", std::time::Duration::from_millis(60));
        assert!(contender.is_err());

        // 释放后另一线程立即抢锁成功，且锁文件本身保留防 inode 漂移
        drop(guard1);
        assert!(lock_file.exists());
        let guard2 = acquire_file_lock(&tmp, "transcript_lock_test", std::time::Duration::from_secs(2)).unwrap();
        drop(guard2);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
