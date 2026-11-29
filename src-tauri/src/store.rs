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
    /// "queued" | "transcribing" | "summarizing" | "done" | "error"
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
}

fn dir(base: &PathBuf) -> PathBuf {
    base.join("transcripts")
}

pub fn save(base: &PathBuf, t: &Transcript) -> anyhow::Result<()> {
    let d = dir(base);
    std::fs::create_dir_all(&d)?;
    let tmp = d.join(format!("{}.json.tmp", t.id));
    std::fs::write(&tmp, serde_json::to_string_pretty(t)?)?;
    std::fs::rename(tmp, d.join(format!("{}.json", t.id)))?;
    Ok(())
}

pub fn load(base: &PathBuf, id: &str) -> anyhow::Result<Transcript> {
    let s = std::fs::read_to_string(dir(base).join(format!("{id}.json")))?;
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

pub fn delete(base: &PathBuf, id: &str) -> anyhow::Result<()> {
    if let Ok(t) = load(base, id) {
        // 只删除 App 自己录制的音频；导入的文件属于用户，不动。
        if t.source == "recording" {
            let _ = std::fs::remove_file(&t.audio_path);
            for p in &t.tracks {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    std::fs::remove_file(dir(base).join(format!("{id}.json")))?;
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
pub fn format_markdown(t: &Transcript, include_segments: bool) -> String {
    let mut lines = vec![
        format!("# {}", t.title),
        String::new(),
        format!(
            "> ID: `{}` · 时间：{} · 时长：{} · 引擎：{}",
            t.id,
            t.created_at,
            fmt_duration(t.duration),
            if t.engine.is_empty() { "未知" } else { &t.engine }
        ),
        String::new(),
    ];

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

fn sanitize_filename(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "未命名记录".into()
    } else {
        trimmed.chars().take(60).collect()
    }
}

/// 当设置了自动导出目录且记录已完成时，将 Markdown 同步写入目标目录（重命名时自动替换同短 ID 旧文件）。
pub fn sync_export_markdown(export_dir: &str, t: &Transcript) {
    let dir_str = export_dir.trim();
    if dir_str.is_empty() || t.status != "done" {
        return;
    }
    let out_dir = Path::new(dir_str);
    if std::fs::create_dir_all(out_dir).is_err() {
        return;
    }
    let short_id: String = t.id.chars().take(8).collect();
    let suffix = format!("_{short_id}.md");
    let date_prefix: String = t.created_at.chars().take(10).collect();
    let file_name = format!("{}_{}{}", date_prefix, sanitize_filename(&t.title), suffix);
    let target = out_dir.join(&file_name);

    // 清理重命名前的同 ID 旧文件
    if let Ok(entries) = std::fs::read_dir(out_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p != target && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(&suffix)) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let _ = std::fs::write(target, format_markdown(t, true));
}
