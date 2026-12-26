use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const LEGACY_INITIAL_PROMPT: &str = "以下是普通话的句子，使用简体中文。";
pub const DEFAULT_INITIAL_PROMPT: &str = "";

/// 用户设置。API Key 不在这里，存在系统钥匙串里（见 secrets.rs）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// "local" | "api"
    pub asr_engine: String,
    /// 本地 whisper 模型 id，例如 "large-v3-turbo-q5_0"
    pub local_model: String,
    /// "auto" | "zh" | "en" | ...
    pub language: String,
    /// 给 whisper 的提示词（词表 / 简繁体引导）
    pub initial_prompt: String,
    pub asr_api_base: String,
    pub asr_api_model: String,
    /// "openai" (任何 OpenAI 兼容接口，含 Ollama/LM Studio) | "anthropic"
    pub llm_provider: String,
    pub llm_api_base: String,
    pub llm_model: String,
    pub auto_summary: bool,
    pub auto_title: bool,
    pub summary_prompt: String,
    /// "huggingface" | "hf-mirror"
    pub download_mirror: String,
    /// 区分说话人（单路录音/文件需要下载说话人模型；两路录音始终区分「我/对方」）
    pub diarize: bool,
    /// 说话人数量，0 = 自动
    pub num_speakers: i32,
    /// 可选：转写/总结完成后自动同步导出 Markdown 的本地文件夹路径（留空则关闭）
    pub export_dir: String,
}

pub const DEFAULT_SUMMARY_PROMPT: &str = "你是一名专业的会议记录员。请根据下面的转录稿，用与转录稿相同的语言输出 Markdown 格式的会议纪要，包含：\n\n## 概述\n一两句话概括。\n\n## 要点\n- ...\n\n## 决策\n- ...（没有就写“无”）\n\n## 待办\n- [ ] 事项 — 负责人（如能判断）— 截止时间（如能判断）\n\n只依据转录稿内容，不要编造。";

impl Default for Settings {
    fn default() -> Self {
        Self {
            asr_engine: "local".into(),
            local_model: "sense-voice-small".into(),
            language: "zh".into(),
            initial_prompt: DEFAULT_INITIAL_PROMPT.into(),
            asr_api_base: "https://api.openai.com/v1".into(),
            asr_api_model: "whisper-1".into(),
            llm_provider: "openai".into(),
            llm_api_base: "http://localhost:11434/v1".into(),
            llm_model: "qwen3:8b".into(),
            auto_summary: true,
            auto_title: true,
            summary_prompt: DEFAULT_SUMMARY_PROMPT.into(),
            download_mirror: "huggingface".into(),
            diarize: true,
            num_speakers: 0,
            export_dir: String::new(),
        }
    }
}

fn path(dir: &PathBuf) -> PathBuf {
    dir.join("settings.json")
}

pub fn load(dir: &PathBuf) -> Settings {
    std::fs::read_to_string(path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(dir: &PathBuf, s: &Settings) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(s)?;
    // 采用唯一临时文件原子替换，避免并发或崩溃写坏设置文件
    crate::store::atomic_write(&path(dir), json.as_bytes())
}
