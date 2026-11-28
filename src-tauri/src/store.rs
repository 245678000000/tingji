use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
