//! 项目工作流领域模型、原子持久化、词表合并、台账去重、撤销批次与跨会议原话召回。

use crate::settings::{Settings, LEGACY_INITIAL_PROMPT};
use crate::store::{self, Segment, Speaker, Transcript, TranscriptMeta};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// 默认项目色板（契合听记暖白/暖黑风格）
pub const DEFAULT_PROJECT_COLOR: &str = "#c2410c";

/// Whisper initial_prompt 硬上限（估算约 180 token / 110 字符，避免突破 224-token 截断或诱发幻觉）
const MAX_ASR_PROMPT_CHARS: usize = 110;
const MAX_ASR_PROMPT_EST_TOKENS: usize = 180;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMember {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub role: String,
    /// 是否为当前用户本人（双路录音自动将「我」映射为该成员姓名）
    #[serde(default)]
    pub is_self: bool,
    /// 成员别名（如「老张」「导师」「Alex」），台账提取与召回时自动归一化到规范名
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectTask {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// "todo" | "done"
    #[serde(default = "default_task_status")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_transcript_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_title: Option<String>,
    /// 来源会议逐字稿时间戳（秒），支持点击直达原声回放
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_timestamp: Option<f64>,
    /// 自动勾选完成该待办的会议 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_by_transcript_id: Option<String>,
    /// 自动勾选完成该待办的会议标题
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_by_title: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn default_task_status() -> String {
    "todo".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectDecision {
    pub id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_transcript_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_title: Option<String>,
    /// 来源会议逐字稿时间戳（秒），支持点击直达原声回放
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_timestamp: Option<f64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectReport {
    pub id: String,
    /// "weekly" | "retrospective" | "action_items" | "custom"
    pub kind: String,
    pub title: String,
    pub content: String,
    pub created_at: String,
}

/// 跨会议问答原话证据引用（持久化到助手消息，支持一键跳转到原会议时间戳）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectCitation {
    pub transcript_id: String,
    pub title: String,
    pub start_secs: f64,
    pub timestamp: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectChatMessage {
    pub id: String,
    /// "user" | "assistant"
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub citations: Vec<ProjectCitation>,
    pub created_at: String,
}

/// 单次台账沉淀中对既有待办进行的字段补全记录（撤销时用于还原补全前状态并防覆盖人工修改）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchedTaskRecord {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_due: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_source_timestamp: Option<f64>,
    /// 本批次补全写入的 task.updated_at，撤销时用于比对之后是否被人工编辑过
    #[serde(default)]
    pub batch_updated_at: String,
}

/// 单次台账沉淀中自动勾完旧待办的时间戳元信息（撤销时用于校验是否被人工重开/再修改）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletedTaskRecord {
    pub task_id: String,
    /// 本批次勾选完成写入的 task.updated_at
    #[serde(default)]
    pub completed_at: String,
}

/// 单次台账沉淀中新增决策的原始快照（撤销时用于识别是否已被人工修改，防止覆盖用户编辑）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddedDecisionRecord {
    pub decision_id: String,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// 单次台账自动沉淀的可逆批次记录（支持精准撤销并保护后续人工修改）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSyncBatch {
    pub id: String,
    pub transcript_id: String,
    pub transcript_title: String,
    #[serde(default)]
    pub added_task_ids: Vec<String>,
    #[serde(default)]
    pub completed_task_ids: Vec<String>,
    #[serde(default)]
    pub added_decision_ids: Vec<String>,
    /// 本批次新增决策的初始内容与依据快照（P1-R4）
    #[serde(default)]
    pub added_decisions_meta: Vec<AddedDecisionRecord>,
    /// 本批次落盘时间标记（用于校验新增待办在批次后是否被人工编辑过）
    #[serde(default)]
    pub batch_updated_at: String,
    /// 本批次对既有待办进行字段补全前的快照
    #[serde(default)]
    pub patched_tasks: Vec<PatchedTaskRecord>,
    /// 本批次自动勾完旧待办的时间戳元信息
    #[serde(default)]
    pub completed_tasks_meta: Vec<CompletedTaskRecord>,
    /// 沉淀前该会议的 workflow_status
    #[serde(default)]
    pub prev_workflow_status: String,
    /// 沉淀前该会议的 progress_note
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_progress_note: Option<String>,
    /// 本批次写入该会议的 progress_note（便于多次沉淀回退至上一有效批次时恢复）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_progress_note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectWorkflowConfig {
    /// 会议纪要生成后自动提取待办、决策与本场进展
    pub auto_extract: bool,
    /// 台账沉淀后自动滚动刷新项目总览
    pub auto_update_overview: bool,
    /// 项目专属会议纪要模板（留空则继承全局 Settings.summary_prompt）
    pub summary_prompt: String,
    /// 可选：自动导出 Markdown 时的独立子目录名（留空默认用项目名）
    pub export_subdir: String,
}

impl Default for ProjectWorkflowConfig {
    fn default() -> Self {
        Self {
            auto_extract: true,
            auto_update_overview: false,
            summary_prompt: String::new(),
            export_subdir: String::new(),
        }
    }
}

/// 工作流配置的局部补丁：只更新显式传入的 Some 字段，兼容完整对象同时防并发覆盖。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectWorkflowPatch {
    pub auto_extract: Option<bool>,
    pub auto_update_overview: Option<bool>,
    pub summary_prompt: Option<String>,
    pub export_subdir: Option<String>,
}

impl ProjectWorkflowConfig {
    pub fn apply_patch(&mut self, patch: ProjectWorkflowPatch) {
        if let Some(v) = patch.auto_extract {
            self.auto_extract = v;
        }
        if let Some(v) = patch.auto_update_overview {
            self.auto_update_overview = v;
        }
        if let Some(v) = patch.summary_prompt {
            self.summary_prompt = v;
        }
        if let Some(v) = patch.export_subdir {
            self.export_subdir = v;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub glossary: Vec<String>,
    #[serde(default)]
    pub members: Vec<ProjectMember>,
    #[serde(default)]
    pub workflow: ProjectWorkflowConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview_updated_at: Option<String>,
    /// 项目总览乐观并发修订号（防异步 AI 刷新覆盖用户手动编辑）
    #[serde(default)]
    pub overview_rev: u64,
    #[serde(default)]
    pub tasks: Vec<ProjectTask>,
    #[serde(default)]
    pub decisions: Vec<ProjectDecision>,
    #[serde(default)]
    pub reports: Vec<ProjectReport>,
    /// 由听记本项目自动生成并托管的 reports/ 报告文件名清单（清理时绝不触碰清单外的用户自建文档）
    #[serde(default)]
    pub exported_report_files: Vec<String>,
    /// 稳定唯一的自动导出子目录名（首次创建或显式修改名称/子目录时一次性计算，预留短 ID 空间且落盘不再二次截断）
    #[serde(default)]
    pub export_dir_slug: String,
    #[serde(default)]
    pub chat_history: Vec<ProjectChatMessage>,
    #[serde(default)]
    pub sync_batches: Vec<ProjectSyncBatch>,
    #[serde(default)]
    pub archived: bool,
    pub created_at: String,
    pub updated_at: String,
}

fn default_color() -> String {
    DEFAULT_PROJECT_COLOR.into()
}

// ---------- 小模型 JSON 容错反序列化辅助 ----------

/// 容忍显式 `null` 与缺省值，统一反序列化为 `T::default()`。
fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    let opt = Option::<T>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// 容忍 `null`、字符串、数字或布尔的宽松可选字符串反序列化。
fn deserialize_opt_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match opt {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        Some(serde_json::Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    })
}

/// 容忍 `null`、数字秒数或 `"MM:SS"` / `"HH:MM:SS"` 字符串的时间戳反序列化。
fn deserialize_opt_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match opt {
        Some(serde_json::Value::Number(n)) => n.as_f64().filter(|v| v.is_finite() && *v >= 0.0),
        Some(serde_json::Value::String(s)) => parse_timestamp_str(&s),
        _ => None,
    })
}

fn parse_timestamp_str(raw: &str) -> Option<f64> {
    let t = raw.trim().trim_matches(|c| matches!(c, '[' | ']' | '(' | ')'));
    if t.is_empty() {
        return None;
    }
    if let Ok(sec) = t.parse::<f64>() {
        return (sec.is_finite() && sec >= 0.0).then_some(sec);
    }
    let parts: Vec<&str> = t.split(':').collect();
    match parts.len() {
        2 => {
            let m: f64 = parts[0].trim().parse().ok()?;
            let s: f64 = parts[1].trim().parse().ok()?;
            Some((m * 60.0 + s).max(0.0))
        }
        3 => {
            let h: f64 = parts[0].trim().parse().ok()?;
            let m: f64 = parts[1].trim().parse().ok()?;
            let s: f64 = parts[2].trim().parse().ok()?;
            Some((h * 3600.0 + m * 60.0 + s).max(0.0))
        }
        _ => None,
    }
}

/// 容忍 `null`、单个字符串、数字数组或对象数组的已完成待办 ID 反序列化。
fn deserialize_completed_ids<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(val) = opt else { return Ok(vec![]) };
    let mut out = Vec::new();
    match val {
        serde_json::Value::Array(arr) => {
            for v in arr {
                match v {
                    serde_json::Value::String(s) => out.push(s),
                    serde_json::Value::Number(n) => out.push(n.to_string()),
                    serde_json::Value::Object(map) => {
                        if let Some(s) = map.get("id").and_then(|x| x.as_str()) {
                            out.push(s.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
        serde_json::Value::String(s) => {
            for part in s.split([',', '，', '、', '\n']) {
                let p = part.trim();
                if !p.is_empty() {
                    out.push(p.to_string());
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

/// 容忍 `new_tasks` 出现 `null` 或纯字符串条目（本地小模型常见降级输出）。
fn deserialize_task_inputs<'de, D>(deserializer: D) -> Result<Vec<ExtractedTaskInput>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(serde_json::Value::Array(arr)) = opt else {
        return Ok(vec![]);
    };
    let mut out = Vec::new();
    for item in arr {
        match item {
            serde_json::Value::String(s) if !s.trim().is_empty() => {
                out.push(ExtractedTaskInput {
                    title: s,
                    ..Default::default()
                });
            }
            serde_json::Value::Object(_) => {
                if let Ok(parsed) = serde_json::from_value::<ExtractedTaskInput>(item) {
                    out.push(parsed);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// 容忍 `new_decisions` 出现 `null` 或纯字符串条目。
fn deserialize_decision_inputs<'de, D>(deserializer: D) -> Result<Vec<ExtractedDecisionInput>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(serde_json::Value::Array(arr)) = opt else {
        return Ok(vec![]);
    };
    let mut out = Vec::new();
    for item in arr {
        match item {
            serde_json::Value::String(s) if !s.trim().is_empty() => {
                out.push(ExtractedDecisionInput {
                    content: s,
                    ..Default::default()
                });
            }
            serde_json::Value::Object(_) => {
                if let Ok(parsed) = serde_json::from_value::<ExtractedDecisionInput>(item) {
                    out.push(parsed);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// LLM 从单场会议中提取的结构化项目增量更新。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractedTaskInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_opt_string")]
    pub assignee: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string")]
    pub due: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string")]
    pub quote: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_f64", alias = "timestamp")]
    pub timestamp_secs: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractedDecisionInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub content: String,
    #[serde(default, deserialize_with = "deserialize_opt_string")]
    pub rationale: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string")]
    pub quote: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_f64", alias = "timestamp")]
    pub timestamp_secs: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractedProjectUpdate {
    /// 一句话概括本场会议对项目的实质推进
    #[serde(default, deserialize_with = "deserialize_opt_string")]
    pub progress_note: Option<String>,
    /// 本场会议新增的待办事项
    #[serde(default, deserialize_with = "deserialize_task_inputs")]
    pub new_tasks: Vec<ExtractedTaskInput>,
    /// 本场会议明确提到已经完成的旧待办 ID（完整 ID 或短前缀）
    #[serde(default, deserialize_with = "deserialize_completed_ids")]
    pub completed_task_ids: Vec<String>,
    /// 本场会议形成的关键决策
    #[serde(default, deserialize_with = "deserialize_decision_inputs")]
    pub new_decisions: Vec<ExtractedDecisionInput>,
}

/// 跨会议原话召回片段（供项目内 AI 对话精准引用与跳转回放）。
#[derive(Debug, Clone)]
pub struct RetrievedSnippet {
    pub transcript_id: String,
    pub transcript_title: String,
    pub created_date: String,
    pub start_secs: f64,
    pub timestamp: String,
    pub text: String,
    pub excerpt: String,
}

fn dir(base: &Path) -> PathBuf {
    base.join("projects")
}

fn project_path(base: &Path, id: &str) -> anyhow::Result<PathBuf> {
    store::validate_id(id)?;
    let d = dir(base);
    let p = d.join(format!("{id}.json"));
    if p.parent() != Some(d.as_path()) {
        anyhow::bail!("非法的项目存储路径");
    }
    Ok(p)
}

/// 原子写入单个项目 JSON 文件（使用唯一临时文件名 + sync_all 落盘防并发损毁）。
pub fn save(base: &Path, p: &Project) -> anyhow::Result<()> {
    let target = project_path(base, &p.id)?;
    let json = serde_json::to_string_pretty(p)?;
    store::atomic_write(&target, json.as_bytes())
}

pub fn load(base: &Path, id: &str) -> anyhow::Result<Project> {
    let target = project_path(base, id)?;
    let s = std::fs::read_to_string(target)?;
    Ok(serde_json::from_str(&s)?)
}

pub fn list(base: &Path) -> Vec<Project> {
    let mut out: Vec<Project> = std::fs::read_dir(dir(base))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect();
    // 未归档在前，按最近更新时间倒序排列
    out.sort_by(|a, b| {
        a.archived
            .cmp(&b.archived)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    out
}

pub fn delete(base: &Path, id: &str) -> anyhow::Result<()> {
    let target = project_path(base, id)?;
    std::fs::remove_file(target)?;
    Ok(())
}

/// 支持完整 ID、唯一前缀或项目名称查找项目（先校验合法性防路径穿越）。
pub fn find_by_id_or_prefix(base: &Path, id_or_prefix: &str) -> anyhow::Result<Project> {
    let q = id_or_prefix.trim();
    if q.is_empty() {
        anyhow::bail!("参数 id 不能为空");
    }
    if store::validate_id(q).is_ok() {
        if let Ok(p) = load(base, q) {
            return Ok(p);
        }
    }
    let matches: Vec<Project> = list(base)
        .into_iter()
        .filter(|p| p.id.starts_with(q) || p.name.eq_ignore_ascii_case(q))
        .collect();
    match matches.len() {
        0 => anyhow::bail!("未找到 ID 或名称为「{q}」的项目"),
        1 => Ok(matches.into_iter().next().unwrap()),
        n => anyhow::bail!("标识「{q}」匹配到了 {n} 个项目，请传入完整 ID"),
    }
}

/// 创建全新项目并初始化默认工作流配置与稳定唯一的自动导出目录名。
pub fn new_project(name: String, color: Option<String>, description: Option<String>) -> Project {
    let now = chrono::Local::now().to_rfc3339();
    let mut p = Project {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.trim().to_string(),
        color: color
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| DEFAULT_PROJECT_COLOR.into()),
        description: description.unwrap_or_default().trim().to_string(),
        glossary: vec![],
        members: vec![],
        workflow: ProjectWorkflowConfig::default(),
        overview: None,
        overview_updated_at: None,
        overview_rev: 0,
        tasks: vec![],
        decisions: vec![],
        reports: vec![],
        exported_report_files: vec![],
        export_dir_slug: String::new(),
        chat_history: vec![],
        sync_batches: vec![],
        archived: false,
        created_at: now.clone(),
        updated_at: now,
    };
    p.export_dir_slug = compute_export_dir_slug(&p);
    p
}

/// 粗略估算文本对应的 Whisper BPE token 数（汉字约 1.5 token，英文每 4 字符约 1.2 token）。
fn estimate_whisper_tokens(s: &str) -> usize {
    let mut cjk = 0usize;
    let mut ascii_words = 0usize;
    let mut in_ascii = false;
    let mut other = 0usize;
    for ch in s.chars() {
        if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            cjk += 1;
            in_ascii = false;
        } else if ch.is_ascii_alphanumeric() {
            if !in_ascii {
                ascii_words += 1;
                in_ascii = true;
            }
        } else {
            in_ascii = false;
            if !ch.is_whitespace() {
                other += 1;
            }
        }
    }
    ((cjk * 3 + 1) / 2) + ((ascii_words * 13 + 9) / 10) + ((other + 1) / 2)
}

/// 合并全局转写提示词与项目专属术语/常驻成员姓名：
/// 1. 严格优先级：项目术语 > 常驻成员名 > 全局提示词；
/// 2. 先对全局提示词按分隔符分词去重（避免长词如「张三丰」通过子串匹配误跳过短词「张三」）；
/// 3. 硬上限 ~180 token（约 110 字符），防止突破 Whisper 224-token 上限触发截断或幻觉。
pub fn merge_asr_prompt(base_prompt: &str, project: Option<&Project>) -> String {
    let raw_base = base_prompt.trim();
    let cleaned_base = if raw_base == LEGACY_INITIAL_PROMPT { "" } else { raw_base };

    let mut ordered_candidates: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_unique = |s: &str| {
        let t = s.trim();
        if t.is_empty() {
            return;
        }
        let key = t.to_lowercase();
        if seen.insert(key) {
            ordered_candidates.push(t.to_string());
        }
    };

    if let Some(p) = project {
        // 优先级 1：项目专有术语词表
        for g in &p.glossary {
            for part in g.split([',', '，', '、', '\n', ';', '；']) {
                push_unique(part);
            }
        }
        // 优先级 2：项目常驻成员名
        for m in &p.members {
            push_unique(&m.name);
        }
    }

    // 优先级 3：全局提示词（先分词入去重集合，不采用子串 contains 误判）
    if !cleaned_base.is_empty() {
        for part in cleaned_base.split([',', '，', '、', '\n', ';', '；']) {
            push_unique(part);
        }
    }

    if ordered_candidates.is_empty() {
        return String::new();
    }

    let mut picked: Vec<String> = Vec::new();
    let mut cur_chars = 0usize;
    let mut cur_tokens = 0usize;

    for term in ordered_candidates {
        let sep_chars = usize::from(!picked.is_empty());
        let term_chars = term.chars().count();
        let term_tokens = estimate_whisper_tokens(&term).max(1) + sep_chars;
        if !picked.is_empty()
            && (cur_chars + sep_chars + term_chars > MAX_ASR_PROMPT_CHARS
                || cur_tokens + term_tokens > MAX_ASR_PROMPT_EST_TOKENS)
        {
            continue;
        }
        // 即便首项超长，也截断至硬上限
        if picked.is_empty() && term_chars > MAX_ASR_PROMPT_CHARS {
            let truncated: String = term.chars().take(MAX_ASR_PROMPT_CHARS).collect();
            return truncated;
        }
        cur_chars += sep_chars + term_chars;
        cur_tokens += term_tokens;
        picked.push(term);
    }

    picked.join("、")
}

/// 生成叠加了项目上下文词表的临时 Settings（不修改持久化全局配置）。
pub fn effective_asr_settings(settings: &Settings, project: Option<&Project>) -> Settings {
    let mut s = settings.clone();
    s.initial_prompt = merge_asr_prompt(&settings.initial_prompt, project);
    s
}

/// 提取项目稳定短 ID（仅保留 `[A-Za-z0-9]`，最多 8 位）。
fn project_short_id(project_id: &str) -> String {
    let s: String = project_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if s.is_empty() {
        "proj".into()
    } else {
        s
    }
}

/// 一次性计算稳定唯一的导出子目录名：先将名称或自定义子目录清洗并截断至最多 48 字符，
/// 再拼接 `_{短ID}` 后缀（总长 <= 57），确保任意超长同名项目完全隔离且落盘不再被截断。
pub fn compute_export_dir_slug(project: &Project) -> String {
    let custom = project.workflow.export_subdir.trim();
    let raw = if !custom.is_empty() { custom } else { project.name.trim() };
    let stem = store::sanitize_filename_with_limit(raw, 48);
    let sid = project_short_id(&project.id);
    format!("{stem}_{sid}")
}

/// 获取项目当前有效的稳定导出子目录名：优先返回已持久化的合法 `export_dir_slug`，
/// 绝不再调用 60 字符截断破坏唯一后缀。
pub fn export_subdir_name(project: &Project) -> String {
    if !project.export_dir_slug.trim().is_empty() {
        if let Ok(valid) = store::validate_subdir_component(&project.export_dir_slug) {
            return valid;
        }
    }
    compute_export_dir_slug(project)
}

/// 返回项目稳定的唯一导出子目录名（由于内置 `_短ID` 持久标识，不因其他同名项目增删而发生目录漂移）。
pub fn export_subdir_name_unique(_base: &Path, project: &Project) -> String {
    export_subdir_name(project)
}

/// 若所属项目设置了「本人」成员（`is_self == true`），将双路录音默认说话人「我」自动替换为该成员规范姓名。
pub fn apply_self_speaker_name(speakers: &mut [Speaker], project: Option<&Project>) {
    let Some(self_name) = project
        .and_then(|p| p.members.iter().find(|m| m.is_self && !m.name.trim().is_empty()))
        .map(|m| m.name.trim().to_string())
    else {
        return;
    };
    for sp in speakers.iter_mut() {
        if sp.id == "me" && (sp.name == "我" || sp.name.trim().is_empty()) {
            sp.name = self_name.clone();
        }
    }
}

/// 规范化待办负责人姓名：支持将「我」映射到 `is_self` 成员，以及将成员别名归一化为规范姓名。
pub fn normalize_assignee(project: &Project, raw: Option<String>) -> Option<String> {
    let name = clean_opt(raw)?;
    if name == "我" {
        if let Some(m) = project.members.iter().find(|m| m.is_self && !m.name.trim().is_empty()) {
            return Some(m.name.trim().to_string());
        }
    }
    let lc = name.to_lowercase();
    for m in &project.members {
        let canonical = m.name.trim();
        if canonical.is_empty() {
            continue;
        }
        if canonical.to_lowercase() == lc {
            return Some(canonical.to_string());
        }
        if m.aliases.iter().any(|a| a.trim().to_lowercase() == lc) {
            return Some(canonical.to_string());
        }
    }
    Some(name)
}

fn norm_key(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// 计算两个归一化字符串的字符 bigram Dice 相似度（0.0 ~ 1.0）。
pub fn bigram_dice(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    if ca.is_empty() || cb.is_empty() {
        return 0.0;
    }
    if ca == cb {
        return 1.0;
    }
    if ca.len() < 2 || cb.len() < 2 {
        return 0.0;
    }
    let mut counts: HashMap<(char, char), usize> = HashMap::new();
    for w in ca.windows(2) {
        *counts.entry((w[0], w[1])).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for w in cb.windows(2) {
        if let Some(c) = counts.get_mut(&(w[0], w[1])) {
            if *c > 0 {
                *c -= 1;
                overlap += 1;
            }
        }
    }
    (2.0 * overlap as f64) / ((ca.len() - 1) + (cb.len() - 1)) as f64
}

/// 判定两个已归一化文本是否重复：
/// 使用字符 bigram Dice 相似度，仅当短串占长串比例 >= 0.55 时才允许子串包含判定，避免短词误杀长句。
fn is_similar_item(ek: &str, key: &str, same_transcript: bool, cross_threshold: f64) -> bool {
    if ek == key {
        return true;
    }
    let len_e = ek.chars().count();
    let len_k = key.chars().count();
    let (short_len, long_len) = (len_e.min(len_k), len_e.max(len_k).max(1));
    let safe_contains = (ek.contains(key) || key.contains(ek)) && (short_len * 100 >= long_len * 55);
    let dice = bigram_dice(ek, key);
    if same_transcript {
        dice >= 0.60 || safe_contains
    } else {
        dice >= cross_threshold
    }
}

fn clean_opt(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "无" && s != "未知" && s != "待定" && s != "null" && s != "None")
}

/// 清洗模型输出的 completed_task_id：剥离 `[]`、引号及尾部解释文字，仅保留首个合法 ID 前缀。
fn clean_completed_task_id(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '[' | ']' | '"' | '\'' | '`' | '(' | ')' | '（' | '）'));
    let first_token = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, ']' | '[' | ':' | '：' | '—' | '（' | '('))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    first_token
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

/// 在会议逐字稿中回溯最匹配某条待办/决策的原话时间戳（秒）。
pub fn match_source_timestamp(segments: &[Segment], quote: Option<&str>, fallback_text: &str) -> Option<f64> {
    if segments.is_empty() {
        return None;
    }

    // 1. 优先用模型给出的原话 quote 匹配
    if let Some(q) = quote.map(str::trim).filter(|s| s.chars().count() >= 4) {
        let qk = norm_key(q);
        if qk.chars().count() >= 3 {
            let mut best: Option<(f64, f64)> = None;
            for (i, seg) in segments.iter().enumerate() {
                let mut window = seg.text.clone();
                if let Some(next) = segments.get(i + 1) {
                    window.push_str(&next.text);
                }
                let sk = norm_key(&seg.text);
                let wk = norm_key(&window);
                let score = if sk.contains(&qk) {
                    1.0
                } else if wk.contains(&qk) {
                    0.9
                } else {
                    bigram_dice(&qk, &sk).max(bigram_dice(&qk, &wk) * 0.9)
                };
                if score >= 0.35 && best.is_none_or(|(bs, _)| score > bs) {
                    best = Some((score, seg.start));
                }
            }
            if let Some((_, ts)) = best {
                return Some(ts);
            }
        }
    }

    // 2. 退化为用待办标题/决策内容按 bigram Dice 在逐字稿中定位最佳原话句
    let fk = norm_key(fallback_text);
    if fk.chars().count() < 4 {
        return None;
    }
    let mut best: Option<(f64, f64)> = None;
    for (i, seg) in segments.iter().enumerate() {
        let sk = norm_key(&seg.text);
        if sk.chars().count() < 3 {
            continue;
        }
        let mut score = bigram_dice(&fk, &sk);
        if let Some(next) = segments.get(i + 1) {
            let wk = norm_key(&format!("{}{}", seg.text, next.text));
            score = score.max(bigram_dice(&fk, &wk));
        }
        if score >= 0.28 && best.is_none_or(|(bs, _)| score > bs) {
            best = Some((score, seg.start));
        }
    }
    best.map(|(_, ts)| ts)
}

/// 撤销沉淀批次后的会议工作流恢复建议。
#[derive(Debug, Clone, Default)]
pub struct UndoSyncOutcome {
    pub changed: bool,
    pub restore_workflow_status: String,
    pub restore_progress_note: Option<String>,
}

/// 将从某场会议提取的结构化增量合并到项目台账（兼容不传 segments 的场景）。
#[allow(dead_code)]
pub fn apply_extracted_updates(
    project: &mut Project,
    transcript_id: &str,
    transcript_title: &str,
    extracted: ExtractedProjectUpdate,
) -> (usize, usize, usize) {
    apply_extracted_updates_with_segments(project, transcript_id, transcript_title, &[], extracted)
}

/// 将从某场会议提取的结构化增量合并到项目台账（兼容未传旧工作流快照的调用）。
pub fn apply_extracted_updates_with_segments(
    project: &mut Project,
    transcript_id: &str,
    transcript_title: &str,
    segments: &[Segment],
    extracted: ExtractedProjectUpdate,
) -> (usize, usize, usize) {
    apply_extracted_updates_with_context(
        project,
        transcript_id,
        transcript_title,
        segments,
        extracted,
        "",
        None,
    )
}

/// 将从某场会议提取的结构化增量合并到项目台账（支持成员别名归一化、同会议时间戳回溯、
/// Dice 去重、字段补全快照、勾完时间戳追踪及可逆 SyncBatch）。
/// 返回 `(新增待办数, 标记完成旧待办数, 新增决策数)`。
pub fn apply_extracted_updates_with_context(
    project: &mut Project,
    transcript_id: &str,
    transcript_title: &str,
    segments: &[Segment],
    extracted: ExtractedProjectUpdate,
    prev_workflow_status: &str,
    prev_progress_note: Option<String>,
) -> (usize, usize, usize) {
    let now = chrono::Local::now().to_rfc3339();
    let applied_progress_note = extracted
        .progress_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let mut added_task_ids: Vec<String> = Vec::new();
    let mut completed_task_ids: Vec<String> = Vec::new();
    let mut completed_tasks_meta: Vec<CompletedTaskRecord> = Vec::new();
    let mut patched_tasks: Vec<PatchedTaskRecord> = Vec::new();
    let mut added_decision_ids: Vec<String> = Vec::new();
    let mut added_decisions_meta: Vec<AddedDecisionRecord> = Vec::new();

    // 1. 更新在本场会议中已完成的旧待办（支持清洗 [short_id]、引号与尾部说明）
    for raw_id in extracted.completed_task_ids {
        let q = clean_completed_task_id(&raw_id);
        if q.is_empty() {
            continue;
        }
        let q_lc = q.to_lowercase();
        if let Some(task) = project.tasks.iter_mut().find(|t| {
            t.status != "done"
                && (t.id.eq_ignore_ascii_case(&q_lc)
                    || (q_lc.len() >= 6 && t.id.to_lowercase().starts_with(&q_lc)))
        }) {
            task.status = "done".into();
            task.updated_at = now.clone();
            task.completed_by_transcript_id = Some(transcript_id.to_string());
            task.completed_by_title = Some(transcript_title.to_string());
            completed_task_ids.push(task.id.clone());
            completed_tasks_meta.push(CompletedTaskRecord {
                task_id: task.id.clone(),
                completed_at: now.clone(),
            });
        }
    }

    // 2. 追加新待办（仅比对未完成待办或同场会议任务，防止吞掉周期性重复待办）
    for item in extracted.new_tasks {
        let title = item.title.trim().to_string();
        let key = norm_key(&title);
        if key.chars().count() < 2 {
            continue;
        }
        let assignee = normalize_assignee(project, item.assignee);
        let due = clean_opt(item.due);
        let source_timestamp = item
            .timestamp_secs
            .or_else(|| match_source_timestamp(segments, item.quote.as_deref(), &title));

        if let Some(existing) = project.tasks.iter_mut().find(|t| {
            let same_transcript = t.source_transcript_id.as_deref() == Some(transcript_id);
            // 跨会议时仅与未完成待办比对，避免已完成的历史周期性待办吞掉本期新待办
            if !same_transcript && t.status == "done" {
                return false;
            }
            let ek = norm_key(&t.title);
            is_similar_item(&ek, &key, same_transcript, 0.72)
        }) {
            // 若已有记录缺失字段，补齐并记录补全前快照以便撤销；
            // 严禁把会议 B 的时间戳串写到来源为会议 A 的旧待办（P1-8）。
            let prev_assignee = existing.assignee.clone();
            let prev_due = existing.due.clone();
            let prev_source_timestamp = existing.source_timestamp;
            let same_source = existing.source_transcript_id.as_deref() == Some(transcript_id);

            let mut touched = false;
            if existing.assignee.is_none() && assignee.is_some() {
                existing.assignee = assignee;
                touched = true;
            }
            if existing.due.is_none() && due.is_some() {
                existing.due = due;
                touched = true;
            }
            if same_source && existing.source_timestamp.is_none() && source_timestamp.is_some() {
                existing.source_timestamp = source_timestamp;
                touched = true;
            }
            if touched {
                existing.updated_at = now.clone();
                // 同批次若对同一任务重复命中，保留最早的修改前快照并刷新 batch_updated_at
                if let Some(rec) = patched_tasks.iter_mut().find(|r| r.task_id == existing.id) {
                    rec.batch_updated_at = now.clone();
                } else {
                    patched_tasks.push(PatchedTaskRecord {
                        task_id: existing.id.clone(),
                        prev_assignee,
                        prev_due,
                        prev_source_timestamp,
                        batch_updated_at: now.clone(),
                    });
                }
            }
            continue;
        }

        let new_id = uuid::Uuid::new_v4().to_string();
        project.tasks.insert(
            0,
            ProjectTask {
                id: new_id.clone(),
                title,
                assignee,
                due,
                status: "todo".into(),
                source_transcript_id: Some(transcript_id.to_string()),
                source_title: Some(transcript_title.to_string()),
                source_timestamp,
                completed_by_transcript_id: None,
                completed_by_title: None,
                created_at: now.clone(),
                updated_at: now.clone(),
            },
        );
        added_task_ids.push(new_id);
    }

    // 3. 追加新决策（使用字符 bigram Dice 去重 + 时间戳回溯）
    for item in extracted.new_decisions {
        let content = item.content.trim().to_string();
        let key = norm_key(&content);
        if key.chars().count() < 2 {
            continue;
        }
        let rationale = clean_opt(item.rationale);
        let source_timestamp = item
            .timestamp_secs
            .or_else(|| match_source_timestamp(segments, item.quote.as_deref(), &content));
        let dup = project.decisions.iter().any(|d| {
            let same_transcript = d.source_transcript_id.as_deref() == Some(transcript_id);
            let dk = norm_key(&d.content);
            is_similar_item(&dk, &key, same_transcript, 0.75)
        });
        if dup {
            continue;
        }
        let new_id = uuid::Uuid::new_v4().to_string();
        added_decisions_meta.push(AddedDecisionRecord {
            decision_id: new_id.clone(),
            content: content.clone(),
            rationale: rationale.clone(),
        });
        project.decisions.insert(
            0,
            ProjectDecision {
                id: new_id.clone(),
                content,
                rationale,
                source_transcript_id: Some(transcript_id.to_string()),
                source_title: Some(transcript_title.to_string()),
                source_timestamp,
                created_at: now.clone(),
            },
        );
        added_decision_ids.push(new_id);
    }

    let counts = (added_task_ids.len(), completed_task_ids.len(), added_decision_ids.len());

    // 4. 记录可逆同步批次（限制保留最近 100 批防止 JSON 无限膨胀）
    project.sync_batches.insert(
        0,
        ProjectSyncBatch {
            id: uuid::Uuid::new_v4().to_string(),
            transcript_id: transcript_id.to_string(),
            transcript_title: transcript_title.to_string(),
            added_task_ids,
            completed_task_ids,
            added_decision_ids,
            added_decisions_meta,
            batch_updated_at: now.clone(),
            patched_tasks,
            completed_tasks_meta,
            prev_workflow_status: prev_workflow_status.to_string(),
            prev_progress_note,
            applied_progress_note,
            created_at: now.clone(),
        },
    );
    if project.sync_batches.len() > 100 {
        project.sync_batches.truncate(100);
    }

    project.updated_at = now;
    counts
}

/// 根据 sync_batches 精准撤销指定会议最近一次台账沉淀：
/// - 还原未遭后续人工修改的字段补全（`patched_tasks`）；
/// - 仅在待办未于批次后被人工重开/修改时恢复勾完状态（对比 `completed_at`）；
/// - 保留批次后被人工编辑过的新增待办；
/// - 若该会议仍存在更早有效批次，恢复上一有效批次的同步状态与进展备注而非粗暴清空。
pub fn undo_sync_batch_with_result(project: &mut Project, transcript_id: &str) -> UndoSyncOutcome {
    let now = chrono::Local::now().to_rfc3339();
    if let Some(pos) = project
        .sync_batches
        .iter()
        .position(|b| b.transcript_id == transcript_id)
    {
        let batch = project.sync_batches.remove(pos);
        let add_tasks: HashSet<&str> = batch.added_task_ids.iter().map(String::as_str).collect();
        let done_tasks: HashSet<&str> = batch.completed_task_ids.iter().map(String::as_str).collect();
        let add_decs: HashSet<&str> = batch.added_decision_ids.iter().map(String::as_str).collect();
        let completed_meta_map: HashMap<&str, &str> = batch
            .completed_tasks_meta
            .iter()
            .map(|r| (r.task_id.as_str(), r.completed_at.as_str()))
            .collect();

        // 1. 移除本批新增待办（若该待办在批次落盘后被人工修改过，则保留人工编辑成果）
        let batch_ts = batch.batch_updated_at.as_str();
        project.tasks.retain(|t| {
            if !add_tasks.contains(t.id.as_str()) {
                return true;
            }
            !batch_ts.is_empty() && t.updated_at != batch_ts
        });

        // 2. 还原对既有待办的字段补全（仅当批次后未被人工重新修改）
        for rec in &batch.patched_tasks {
            if let Some(task) = project.tasks.iter_mut().find(|t| t.id == rec.task_id) {
                let untouched = rec.batch_updated_at.is_empty() || task.updated_at == rec.batch_updated_at;
                if untouched {
                    task.assignee = rec.prev_assignee.clone();
                    task.due = rec.prev_due.clone();
                    task.source_timestamp = rec.prev_source_timestamp;
                    task.updated_at = now.clone();
                }
            }
        }

        // 3. 还原自动勾完的旧待办（校验时间戳防覆盖后续人工重开并再次完成的操作）
        for task in &mut project.tasks {
            if done_tasks.contains(task.id.as_str()) {
                let matches_source = task.completed_by_transcript_id.as_deref() == Some(transcript_id);
                let untouched = match completed_meta_map.get(task.id.as_str()).copied() {
                    Some(ts) if !ts.is_empty() => task.updated_at == ts && matches_source,
                    _ => matches_source && (batch.created_at.is_empty() || task.updated_at == batch.created_at),
                };
                if untouched {
                    task.status = "todo".into();
                    task.completed_by_transcript_id = None;
                    task.completed_by_title = None;
                    task.updated_at = now.clone();
                }
            }
        }

        // 4. 移除本批新增决策：若决策在批次后被人工修改过内容或依据，则保留该决策不强行删除（P1-R4）
        let decision_meta_map: HashMap<&str, &AddedDecisionRecord> = batch
            .added_decisions_meta
            .iter()
            .map(|r| (r.decision_id.as_str(), r))
            .collect();
        project.decisions.retain(|d| {
            if !add_decs.contains(d.id.as_str()) {
                return true;
            }
            if let Some(snap) = decision_meta_map.get(d.id.as_str()) {
                // 若内容或依据与批次落盘时不同，说明已被人工编辑，必须保留
                d.content != snap.content || d.rationale != snap.rationale
            } else {
                false
            }
        });
        project.updated_at = now;

        // 5. 计算撤销后应恢复的会议工作流状态与进展备注（优先回退到仍存在的上一有效批次）
        let (restore_workflow_status, restore_progress_note) = if let Some(prev_batch) = project
            .sync_batches
            .iter()
            .find(|b| b.transcript_id == transcript_id)
        {
            let note = batch
                .prev_progress_note
                .clone()
                .or_else(|| prev_batch.applied_progress_note.clone());
            ("synced".to_string(), note)
        } else {
            let status = if batch.prev_workflow_status == "extracting" {
                String::new()
            } else {
                batch.prev_workflow_status.clone()
            };
            (status, batch.prev_progress_note.clone())
        };

        return UndoSyncOutcome {
            changed: true,
            restore_workflow_status,
            restore_progress_note,
        };
    }

    // 兼容历史数据（在引入 sync_batches 前已沉淀的会议）
    let mut changed = false;
    let before_t = project.tasks.len();
    project
        .tasks
        .retain(|t| t.source_transcript_id.as_deref() != Some(transcript_id));
    if project.tasks.len() != before_t {
        changed = true;
    }
    for task in &mut project.tasks {
        if task.completed_by_transcript_id.as_deref() == Some(transcript_id) {
            task.status = "todo".into();
            task.completed_by_transcript_id = None;
            task.completed_by_title = None;
            task.updated_at = now.clone();
            changed = true;
        }
    }
    let before_d = project.decisions.len();
    project
        .decisions
        .retain(|d| d.source_transcript_id.as_deref() != Some(transcript_id));
    if project.decisions.len() != before_d {
        changed = true;
    }
    if changed {
        project.updated_at = now;
    }
    UndoSyncOutcome {
        changed,
        restore_workflow_status: String::new(),
        restore_progress_note: None,
    }
}

/// 兼容旧签名的台账撤销入口，返回是否有实质撤销变更。
#[allow(dead_code)]
pub fn undo_sync_batch(project: &mut Project, transcript_id: &str) -> bool {
    undo_sync_batch_with_result(project, transcript_id).changed
}

/// 收集项目词表与常驻成员（含别名）作为高权重实体词集合，用于 BM25 3x 加权。
fn collect_boosted_terms(project: Option<&Project>) -> HashSet<String> {
    let mut boosted = HashSet::new();
    let Some(p) = project else { return boosted };
    let mut add_term = |s: &str| {
        let t = s.trim().to_lowercase();
        if t.chars().count() >= 2 {
            boosted.insert(t.clone());
            // 中文专有词拆双字 bigram 亦赋予加权，提升长词局部匹配召回
            let cjk: Vec<char> = t.chars().filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c)).collect();
            for w in cjk.windows(2) {
                boosted.insert(w.iter().collect());
            }
        }
    };
    for g in &p.glossary {
        for part in g.split([',', '，', '、', '\n', ';', '；']) {
            add_term(part);
        }
    }
    for m in &p.members {
        add_term(&m.name);
        for a in &m.aliases {
            add_term(a);
        }
    }
    boosted
}

/// 提取中英文检索词元（保留 C++ / C# / v2.0 / A/B 等技术词元，过滤中文口语虚词）。
fn extract_query_tokens(query: &str, boosted: &HashSet<String>) -> Vec<String> {
    let stop: HashSet<&str> = [
        "什么", "怎么", "为什么", "哪些", "如何", "是否", "有没有", "目前", "最近", "这个", "那个", "一下", "我们",
        "他们", "关于", "已经", "需要", "可以", "请问", "帮我", "总结", "整理", "之前", "时候", "下来", "就是",
        "然后", "所以", "但是", "如果", "因为", "其实", "应该", "现在", "大家", "觉得", "感觉", "可能", "比较",
        "还是", "当时", "具体", "后来", "怎么说", "说了", "提到", "讨论", "一下", "方面", "东西", "事情",
        "the", "and", "for", "with", "what", "how", "why", "are", "was", "were", "that", "this", "from", "have",
    ]
    .into_iter()
    .collect();

    let mut tokens: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 先检查整句中是否直接包含项目实体词（优先保留完整专有名词）
    let q_lc = query.to_lowercase();
    for b in boosted {
        if b.chars().count() >= 2 && q_lc.contains(b.as_str()) && seen.insert(b.clone()) {
            tokens.push(b.clone());
        }
    }

    let mut push = |s: String| {
        let k = s.trim_matches(|c: char| matches!(c, '.' | '/' | '-' | '_')).to_lowercase();
        if k.is_empty() {
            return;
        }
        let is_boosted = boosted.contains(&k);
        let valid_len = k.chars().count() >= 2 || is_boosted;
        if valid_len && (is_boosted || !stop.contains(k.as_str())) && seen.insert(k.clone()) {
            tokens.push(k);
        }
    };

    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, push: &mut dyn FnMut(String)| {
        if !buf.is_empty() {
            push(std::mem::take(buf));
        }
    };
    let flush_cjk = |buf: &mut Vec<char>, push: &mut dyn FnMut(String)| {
        if buf.is_empty() {
            return;
        }
        let whole: String = buf.iter().collect();
        if buf.len() <= 6 {
            push(whole);
        }
        for w in buf.windows(2) {
            push(w.iter().collect());
        }
        buf.clear();
    };

    for ch in query.chars() {
        // 保留 C++ / C# / v2.0 / A/B 等技术词元中的特殊字符
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '+' | '#' | '.' | '/') {
            flush_cjk(&mut cjk_buf, &mut push);
            ascii_buf.push(ch);
        } else if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            flush_ascii(&mut ascii_buf, &mut push);
            cjk_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut push);
            flush_cjk(&mut cjk_buf, &mut push);
        }
    }
    flush_ascii(&mut ascii_buf, &mut push);
    flush_cjk(&mut cjk_buf, &mut push);
    tokens
}

pub(crate) fn fmt_mmss(sec: f64) -> String {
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

fn speaker_name_of<'a>(t: &'a Transcript, spk_id: &Option<String>) -> &'a str {
    spk_id
        .as_ref()
        .and_then(|id| t.speakers.iter().find(|s| &s.id == id))
        .map(|s| s.name.as_str())
        .unwrap_or("")
}

fn speaker_prefix(t: &Transcript, spk_id: &Option<String>) -> String {
    let n = speaker_name_of(t, spk_id);
    if n.is_empty() {
        String::new()
    } else {
        format!("{n}：")
    }
}

/// 兼容旧签名的跨会议原话召回入口。
#[allow(dead_code)]
pub fn retrieve_relevant_snippets(
    transcripts: &[Transcript],
    query: &str,
    max_snippets: usize,
) -> Vec<RetrievedSnippet> {
    retrieve_relevant_snippets_for_project(None, transcripts, query, None, max_snippets)
}

/// 升级版跨会议原话召回：
/// - 轻量 BM25（含项目内实时 IDF + 长度归一化，抑制口水长句与虚词偏置）；
/// - 说话人名 + 会议标题 + 相邻 2 句滑动窗口联合索引；
/// - 命中项目词表/常驻成员的词元给予 3x 权重加权；
/// - 单场会议配额上限保证跨会议覆盖面，显式按 created_at 倒序作为次级排序键；
/// - 追问（当前召回不足 3 条）自动拼接上一轮用户问题词元做兜底召回。
pub fn retrieve_relevant_snippets_for_project(
    project: Option<&Project>,
    transcripts: &[Transcript],
    query: &str,
    prev_question: Option<&str>,
    max_snippets: usize,
) -> Vec<RetrievedSnippet> {
    if transcripts.is_empty() || max_snippets == 0 {
        return vec![];
    }
    let boosted = collect_boosted_terms(project);
    let cur_tokens = extract_query_tokens(query, &boosted);

    let first_pass = if !cur_tokens.is_empty() {
        let weighted: Vec<(String, f64)> = cur_tokens
            .iter()
            .map(|t| (t.clone(), if boosted.contains(t) { 3.0 } else { 1.0 }))
            .collect();
        run_bm25_retrieval(transcripts, &weighted, max_snippets)
    } else {
        vec![]
    };

    // 若当前问题召回不足 3 条（常见于「他当时怎么说的？」等多轮代词追问），拼接上一轮问题词元做兜底
    if first_pass.len() < 3 {
        if let Some(prev) = prev_question.map(str::trim).filter(|s| !s.is_empty()) {
            let prev_tokens = extract_query_tokens(prev, &boosted);
            if !prev_tokens.is_empty() {
                let mut combined: Vec<(String, f64)> = Vec::new();
                let mut seen: HashSet<String> = HashSet::new();
                for t in &cur_tokens {
                    if seen.insert(t.clone()) {
                        let w = if boosted.contains(t) { 3.0 } else { 1.0 };
                        combined.push((t.clone(), w));
                    }
                }
                for t in &prev_tokens {
                    if seen.insert(t.clone()) {
                        // 上一轮问题词元权重略降，防止压过当前问题新实体
                        let w = if boosted.contains(t) { 1.8 } else { 0.6 };
                        combined.push((t.clone(), w));
                    }
                }
                let second_pass = run_bm25_retrieval(transcripts, &combined, max_snippets);
                if second_pass.len() > first_pass.len() {
                    return second_pass;
                }
            }
        }
    }

    first_pass
}

struct DocEntry {
    ti: usize,
    si: usize,
    created_at: String,
    index_lc: String,
    meta_lc: String,
    doc_len: f64,
}

fn run_bm25_retrieval(
    transcripts: &[Transcript],
    weighted_tokens: &[(String, f64)],
    max_snippets: usize,
) -> Vec<RetrievedSnippet> {
    if weighted_tokens.is_empty() {
        return vec![];
    }

    // 1. 构建「说话人 + 会议标题 + 相邻 2 句滑动窗口」索引文档
    let mut docs: Vec<DocEntry> = Vec::new();
    for (ti, t) in transcripts.iter().enumerate() {
        let title_lc = t.title.to_lowercase();
        for (si, seg) in t.segments.iter().enumerate() {
            let spk1 = speaker_name_of(t, &seg.speaker).to_lowercase();
            let mut body = seg.text.to_lowercase();
            let mut spk_all = spk1;
            if let Some(next) = t.segments.get(si + 1) {
                body.push(' ');
                body.push_str(&next.text.to_lowercase());
                let spk2 = speaker_name_of(t, &next.speaker).to_lowercase();
                if !spk2.is_empty() && spk2 != spk_all {
                    spk_all.push(' ');
                    spk_all.push_str(&spk2);
                }
            }
            let meta_lc = format!("{title_lc} {spk_all}");
            let index_lc = format!("{meta_lc} {body}");
            let doc_len = body.chars().count().max(1) as f64;
            docs.push(DocEntry {
                ti,
                si,
                created_at: t.created_at.clone(),
                index_lc,
                meta_lc,
                doc_len,
            });
        }
    }

    let n_docs = docs.len() as f64;
    if docs.is_empty() {
        return vec![];
    }
    let avgdl = (docs.iter().map(|d| d.doc_len).sum::<f64>() / n_docs).max(1.0);

    // 2. 计算每个词元的实时文档频次 df 与 BM25 IDF
    let idfs: Vec<f64> = weighted_tokens
        .iter()
        .map(|(tok, _)| {
            let df = docs.iter().filter(|d| d.index_lc.contains(tok.as_str())).count() as f64;
            (((n_docs - df + 0.5) / (df + 0.5)) + 1.0).ln().max(0.1)
        })
        .collect();

    // 3. 计算 BM25 分数（k1 = 1.2, b = 0.75），词表/成员 3x 加权，命中说话人/标题适当加分
    const K1: f64 = 1.2;
    const B: f64 = 0.75;
    let mut scored: Vec<(f64, usize, usize, &str)> = Vec::new();
    for doc in &docs {
        let mut score = 0.0f64;
        for ((tok, weight), &idf) in weighted_tokens.iter().zip(idfs.iter()) {
            let tf_body = doc.index_lc.matches(tok.as_str()).count() as f64;
            if tf_body == 0.0 {
                continue;
            }
            let tf_norm = (tf_body * (K1 + 1.0)) / (tf_body + K1 * (1.0 - B + B * doc.doc_len / avgdl));
            let meta_bonus = if doc.meta_lc.contains(tok.as_str()) { 1.25 } else { 1.0 };
            score += idf * tf_norm * (*weight) * meta_bonus;
        }
        if score > 0.0 {
            scored.push((score, doc.ti, doc.si, doc.created_at.as_str()));
        }
    }

    // 显式按得分降序 -> 会议时间倒序 -> 段落索引升序，不再隐式依赖输入排序
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.3.cmp(a.3))
            .then_with(|| a.2.cmp(&b.2))
    });

    // 4. 应用单场会议配额上限（多会议时每场最多 4 条，保证跨会议视野）+ 去重相邻重叠段落
    let distinct_transcripts: HashSet<usize> = scored.iter().map(|x| x.1).collect();
    let per_transcript_cap = if distinct_transcripts.len() <= 2 {
        max_snippets
    } else {
        (max_snippets / 3).clamp(2, 4)
    };

    let mut picked: Vec<(usize, usize)> = Vec::new();
    let mut per_count: HashMap<usize, usize> = HashMap::new();
    let mut overflow: Vec<(usize, usize)> = Vec::new();

    for (_, ti, si, _) in scored {
        if picked.len() >= max_snippets {
            break;
        }
        let too_close = picked
            .iter()
            .any(|(pti, psi)| *pti == ti && psi.abs_diff(si) <= 2);
        if too_close {
            continue;
        }
        let cnt = per_count.entry(ti).or_insert(0);
        if *cnt >= per_transcript_cap {
            overflow.push((ti, si));
            continue;
        }
        *cnt += 1;
        picked.push((ti, si));
    }

    // 若因单场配额导致总数不足，从候选溢出池温和补齐
    for (ti, si) in overflow {
        if picked.len() >= max_snippets {
            break;
        }
        let too_close = picked
            .iter()
            .any(|(pti, psi)| *pti == ti && psi.abs_diff(si) <= 2);
        if !too_close {
            picked.push((ti, si));
        }
    }

    // 5. 组装包含前后 1 句上下文的 RetrievedSnippet（携带 transcript_id 与 start_secs）
    picked
        .into_iter()
        .filter_map(|(ti, si)| {
            let t = transcripts.get(ti)?;
            let seg = t.segments.get(si)?;
            let date: String = t.created_at.chars().take(10).collect();
            let mut ctx_lines = Vec::new();
            if let Some(prev) = si.checked_sub(1).and_then(|i| t.segments.get(i)) {
                ctx_lines.push(format!("{}{}", speaker_prefix(t, &prev.speaker), prev.text));
            }
            let main_line = format!("{}{}", speaker_prefix(t, &seg.speaker), seg.text);
            ctx_lines.push(format!("▶ {main_line}"));
            if let Some(next) = t.segments.get(si + 1) {
                ctx_lines.push(format!("{}{}", speaker_prefix(t, &next.speaker), next.text));
            }
            let excerpt: String = main_line.chars().take(120).collect();
            Some(RetrievedSnippet {
                transcript_id: t.id.clone(),
                transcript_title: t.title.clone(),
                created_date: date,
                start_secs: seg.start,
                timestamp: fmt_mmss(seg.start),
                text: ctx_lines.join(" / "),
                excerpt,
            })
        })
        .collect()
}

/// 将整个项目的工作流信息、滚动总览、台账与历次会议格式化为结构化 Markdown。
#[allow(dead_code)]
pub fn format_project_markdown(project: &Project, transcripts: &[Transcript]) -> String {
    let metas: Vec<TranscriptMeta> = transcripts
        .iter()
        .map(|t| TranscriptMeta {
            id: t.id.clone(),
            title: t.title.clone(),
            created_at: t.created_at.clone(),
            status: t.status.clone(),
            project_id: t.project_id.clone(),
            progress_note: t.progress_note.clone(),
        })
        .collect();
    format_project_markdown_with_meta(project, &metas)
}

/// 使用轻量会议元数据格式化项目全景 Markdown（避免导出时全量反序列化逐字稿 segments）。
pub fn format_project_markdown_with_meta(project: &Project, transcripts: &[TranscriptMeta]) -> String {
    let mut lines = vec![format!("# 项目：{}", project.name), String::new()];
    let todo_count = project.tasks.iter().filter(|t| t.status != "done").count();
    let done_count = project.tasks.iter().filter(|t| t.status == "done").count();
    lines.push(format!(
        "> ID: `{}` · 会议数：{} · 待办：{} 进行中 / {} 已完成 · 决策：{} 条 · 更新于：{}",
        project.id,
        transcripts.len(),
        todo_count,
        done_count,
        project.decisions.len(),
        project.updated_at
    ));
    lines.push(String::new());

    if !project.description.trim().is_empty() {
        lines.push("## 项目背景".into());
        lines.push(String::new());
        lines.push(project.description.trim().to_string());
        lines.push(String::new());
    }

    if !project.members.is_empty() {
        let m: Vec<String> = project
            .members
            .iter()
            .map(|x| {
                let mut parts = Vec::new();
                if !x.role.trim().is_empty() {
                    parts.push(x.role.trim().to_string());
                }
                if x.is_self {
                    parts.push("本人".to_string());
                }
                if parts.is_empty() {
                    x.name.clone()
                } else {
                    format!("{}（{}）", x.name, parts.join(" · "))
                }
            })
            .collect();
        lines.push(format!("**常驻成员**：{}", m.join("、")));
        lines.push(String::new());
    }

    if !project.glossary.is_empty() {
        lines.push(format!("**专有词表**：{}", project.glossary.join("、")));
        lines.push(String::new());
    }

    if let Some(ov) = project.overview.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        lines.push("## 项目滚动总览".into());
        lines.push(String::new());
        lines.push(ov.to_string());
        lines.push(String::new());
    }

    lines.push("## 项目待办清单".into());
    lines.push(String::new());
    if project.tasks.is_empty() {
        lines.push("*(暂无待办)*".into());
    } else {
        for task in &project.tasks {
            let mark = if task.status == "done" { "x" } else { " " };
            let mut meta = Vec::new();
            if let Some(a) = &task.assignee {
                meta.push(format!("负责人：{a}"));
            }
            if let Some(d) = &task.due {
                meta.push(format!("截止：{d}"));
            }
            if let Some(src) = &task.source_title {
                let ts_tag = task
                    .source_timestamp
                    .map(|s| format!(" {}", fmt_mmss(s)))
                    .unwrap_or_default();
                meta.push(format!("来源：{src}{ts_tag}"));
            }
            if let Some(done_by) = &task.completed_by_title {
                meta.push(format!("完成于：{done_by}"));
            }
            let suffix = if meta.is_empty() {
                String::new()
            } else {
                format!("（{}）", meta.join(" · "))
            };
            lines.push(format!("- [{mark}] {}{}", task.title, suffix));
        }
    }
    lines.push(String::new());

    lines.push("## 关键决策日志".into());
    lines.push(String::new());
    if project.decisions.is_empty() {
        lines.push("*(暂无决策记录)*".into());
    } else {
        for d in &project.decisions {
            let date: String = d.created_at.chars().take(10).collect();
            let src = d
                .source_title
                .as_deref()
                .map(|s| {
                    let ts_tag = d
                        .source_timestamp
                        .map(|sec| format!(" {}", fmt_mmss(sec)))
                        .unwrap_or_default();
                    format!(" · 来源：{s}{ts_tag}")
                })
                .unwrap_or_default();
            let why = d
                .rationale
                .as_deref()
                .map(|r| format!("\n  - 背景/依据：{r}"))
                .unwrap_or_default();
            lines.push(format!("- **[{}]** {}{}{}", date, d.content, src, why));
        }
    }
    lines.push(String::new());

    lines.push("## 关联会议时间线".into());
    lines.push(String::new());
    if transcripts.is_empty() {
        lines.push("*(暂未关联会议)*".into());
    } else {
        for t in transcripts {
            let date: String = t.created_at.chars().take(10).collect();
            let short_id: String = t.id.chars().take(8).collect();
            let note = t
                .progress_note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!(" — {s}"))
                .unwrap_or_default();
            lines.push(format!("- **[{}]** {} (`{}`){}", date, t.title, short_id, note));
        }
    }
    lines.join("\n")
}

/// 为单篇项目报告生成携带项目短 ID + 报告短 ID 归属后缀的跨平台安全文件名。
fn report_export_filename(project_id: &str, r: &ProjectReport) -> String {
    let date = store::safe_date_prefix(&r.created_at);
    let proj_short = project_short_id(project_id);
    let rep_short: String = r
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(8)
        .collect();
    let rep_short = if rep_short.is_empty() { "report".to_string() } else { rep_short };
    let safe_title = store::sanitize_filename_with_limit(&r.title, 40);
    format!("{date}_{safe_title}_p{proj_short}_r{rep_short}.md")
}

/// 校验某个报告文件是否确认归属于当前项目（P0-R1）：
/// 严禁仅凭文件名后缀认定归属，必须读取文件内容核验听记生成的完整项目归属注释标记；
/// 若原报告已被用户用自己的内容同名替换（不含归属标记），立即返回 false 保留用户文件。
fn is_confirmed_managed_report(file_path: &Path, _file_name: &str, project_id: &str) -> bool {
    let marker_v2 = format!("<!-- tingji-report: project={project_id} ");
    let marker_v1 = format!("<!-- tingji-report project:{project_id} ");
    std::fs::read_to_string(file_path)
        .map(|s| s.contains(&marker_v2) || s.contains(&marker_v1))
        .unwrap_or(false)
}

/// 只读刷新项目的 `_项目总览与台账.md`（不修改 `project.json`、不触碰 `reports/` 目录与清单）：
/// 供持有 `transcript_{id}` 锁的会议保存路径安全调用，严守全局锁序且绝不无锁覆写 `project.json`。
pub fn sync_project_overview_markdown_readonly(
    export_dir: &str,
    subdir: &str,
    project: &Project,
    transcripts: &[TranscriptMeta],
) -> anyhow::Result<()> {
    let dir_str = export_dir.trim();
    if dir_str.is_empty() {
        return Ok(());
    }
    let root = Path::new(dir_str);
    let safe_sub = store::validate_subdir_component(subdir)?;
    let out_dir = root.join(&safe_sub);
    store::ensure_safe_managed_dir_create(root, &out_dir)?;

    let target = out_dir.join("_项目总览与台账.md");
    store::ensure_safe_managed_file(root, &target)?;
    let md = format_project_markdown_with_meta(project, transcripts);
    store::atomic_write(&target, md.as_bytes())?;
    Ok(())
}

/// 当配置了自动导出目录时，将项目总览与台账（以及已生成的 reports/*.md）原子同步到目标子目录。
#[allow(dead_code)]
pub fn sync_project_export_markdown(export_dir: &str, project: &mut Project, transcripts: &[Transcript]) -> anyhow::Result<bool> {
    let metas: Vec<TranscriptMeta> = transcripts
        .iter()
        .map(|t| TranscriptMeta {
            id: t.id.clone(),
            title: t.title.clone(),
            created_at: t.created_at.clone(),
            status: t.status.clone(),
            project_id: t.project_id.clone(),
            progress_note: t.progress_note.clone(),
        })
        .collect();
    let sub = export_subdir_name(project);
    sync_project_export_markdown_in_subdir(export_dir, &sub, project, &metas)
}

/// 在指定子目录下原子导出项目总览与台账 + reports/*.md：
/// - 严禁对稳定子目录名做二次截断（P1-13）；
/// - 任何读写与删除前均执行符号链接与目录越界防御（P0-2）；
/// - 清理旧报告时仅允许删除在 `project.exported_report_files` 清单中且确认归属本项目的报告文件，
///   绝对保留用户自行创建的任意 `.md` 文件（P0-1）。
/// 返回值表示 `project.exported_report_files` 或 `project.export_dir_slug` 是否更新（需要外层持久化）。
pub fn sync_project_export_markdown_in_subdir(
    export_dir: &str,
    subdir: &str,
    project: &mut Project,
    transcripts: &[TranscriptMeta],
) -> anyhow::Result<bool> {
    let dir_str = export_dir.trim();
    if dir_str.is_empty() {
        return Ok(false);
    }
    let root = Path::new(dir_str);
    let safe_sub = store::validate_subdir_component(subdir)?;
    let out_dir = root.join(&safe_sub);
    store::ensure_safe_managed_dir_create(root, &out_dir)?;

    let target = out_dir.join("_项目总览与台账.md");
    store::ensure_safe_managed_file(root, &target)?;
    let md = format_project_markdown_with_meta(project, transcripts);
    store::atomic_write(&target, md.as_bytes())?;

    let mut meta_changed = false;
    if project.export_dir_slug != safe_sub {
        project.export_dir_slug = safe_sub;
        meta_changed = true;
    }

    let reports_dir = out_dir.join("reports");
    let mut new_exported: Vec<String> = Vec::new();
    let mut new_expected_set: HashSet<String> = HashSet::new();

    if !project.reports.is_empty() {
        store::ensure_safe_managed_dir_create(root, &reports_dir)?;
        for r in &project.reports {
            let fname = report_export_filename(&project.id, r);
            let rpath = reports_dir.join(&fname);
            store::ensure_safe_managed_file(root, &rpath)?;
            let content = format!(
                "<!-- tingji-report: project={} report={} -->\n\n# {}\n\n> 生成于：{}\n\n{}\n",
                project.id,
                r.id,
                r.title,
                r.created_at,
                r.content.trim(),
            );
            store::atomic_write(&rpath, content.as_bytes())?;
            if new_expected_set.insert(fname.clone()) {
                new_exported.push(fname);
            }
        }
    } else if reports_dir.exists() {
        // 即使当前没有报告，只要 reports 目录存在，也必须先通过符号链接安全校验
        store::ensure_safe_managed_dir(root, &reports_dir)?;
    }

    // 仅清理此前由本项目记录在 exported_report_files 中、且已不再存在于当前报告列表中的托管文件；
    // 绝对不扫描删除用户自建的任意 .md 文件！
    if !project.exported_report_files.is_empty() && reports_dir.exists() {
        store::ensure_safe_managed_dir(root, &reports_dir)?;
        for old_name in &project.exported_report_files {
            if new_expected_set.contains(old_name) {
                continue;
            }
            if store::validate_subdir_component(old_name).is_err() {
                continue;
            }
            let p = reports_dir.join(old_name);
            if p.exists()
                && store::ensure_safe_managed_file(root, &p).is_ok()
                && is_confirmed_managed_report(&p, old_name, &project.id)
            {
                let _ = std::fs::remove_file(&p);
            }
        }
    }

    if project.reports.is_empty() && reports_dir.exists() {
        // remove_dir 仅在目录为空时成功；若存在用户自建文件将完整保留目录与文件
        let _ = std::fs::remove_dir(&reports_dir);
    }

    if project.exported_report_files != new_exported {
        project.exported_report_files = new_exported;
        meta_changed = true;
    }
    Ok(meta_changed)
}

/// 清理旧项目导出目录中仅属于本项目生成的总览与托管报告文件：
/// - 操作前严格校验 `out_dir` 与 `reports_dir` 非符号链接且位于 `export_dir` 内（P0-2）；
/// - 仅删除 `_项目总览与台账.md` 与 `exported_report_files` 清单内经归属确认的报告文件，绝不误删用户自建文档（P0-1）；
/// - 仅在目录彻底为空时顺手移除空目录。
pub fn remove_project_export_files(
    export_dir: &str,
    subdir: &str,
    project_id: &str,
    exported_report_files: &[String],
) -> anyhow::Result<()> {
    let dir_str = export_dir.trim();
    if dir_str.is_empty() || subdir.trim().is_empty() {
        return Ok(());
    }
    let root = Path::new(dir_str);
    if !root.exists() {
        return Ok(());
    }
    let safe_sub = store::validate_subdir_component(subdir)?;
    let out_dir = root.join(&safe_sub);
    store::ensure_safe_managed_dir(root, &out_dir)?;
    if !out_dir.exists() {
        return Ok(());
    }

    let overview_path = out_dir.join("_项目总览与台账.md");
    if overview_path.exists() {
        store::ensure_safe_managed_file(root, &overview_path)?;
        let _ = std::fs::remove_file(&overview_path);
    }

    let reports_dir = out_dir.join("reports");
    if reports_dir.exists() {
        // 若 reports 为符号链接直接报错拒绝，绝不跟随删除任何目标目录文件
        store::ensure_safe_managed_dir(root, &reports_dir)?;
        for managed_name in exported_report_files {
            if store::validate_subdir_component(managed_name).is_err() {
                continue;
            }
            let p = reports_dir.join(managed_name);
            if p.exists()
                && store::ensure_safe_managed_file(root, &p).is_ok()
                && is_confirmed_managed_report(&p, managed_name, project_id)
            {
                let _ = std::fs::remove_file(&p);
            }
        }
        let _ = std::fs::remove_dir(&reports_dir);
    }
    let _ = std::fs::remove_dir(&out_dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_asr_prompt_prioritizes_glossary_members_and_enforces_budget() {
        let mut p = new_project("生信分析".into(), None, None);
        p.glossary = vec!["AlphaFold, PyTorch、单细胞测序".into(), "PyTorch".into()];
        p.members = vec![
            ProjectMember {
                id: "1".into(),
                name: "张三".into(),
                role: "导师".into(),
                is_self: false,
                aliases: vec![],
            },
            ProjectMember {
                id: "2".into(),
                name: "AlphaFold".into(),
                role: String::new(),
                is_self: false,
                aliases: vec![],
            },
        ];
        // 全局含「张三丰」不能误跳过短成员「张三」；且优先级：术语 > 成员名 > 全局
        assert_eq!(
            merge_asr_prompt("张三丰、讨论听记项目", Some(&p)),
            "AlphaFold、PyTorch、单细胞测序、张三、张三丰、讨论听记项目"
        );
        assert_eq!(
            merge_asr_prompt(LEGACY_INITIAL_PROMPT, Some(&p)),
            "AlphaFold、PyTorch、单细胞测序、张三"
        );

        // 超过硬上限时截断，高优先级术语必须保留
        p.glossary = (0..60).map(|i| format!("专有术语编号{i:02}")).collect();
        let merged = merge_asr_prompt("全局尾部词汇", Some(&p));
        assert!(merged.chars().count() <= MAX_ASR_PROMPT_CHARS);
        assert!(merged.contains("专有术语编号00"));
        assert!(!merged.contains("全局尾部词汇"));
    }

    #[test]
    fn extracted_update_tolerates_nulls_and_brackets() {
        let json = r#"{
            "progress_note": null,
            "new_tasks": null,
            "completed_task_ids": ["[abcd1234] (已完成)"],
            "new_decisions": null
        }"#;
        let parsed: ExtractedProjectUpdate = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.progress_note, None);
        assert!(parsed.new_tasks.is_empty());
        assert!(parsed.new_decisions.is_empty());
        assert_eq!(clean_completed_task_id(&parsed.completed_task_ids[0]), "abcd1234");
    }

    #[test]
    fn apply_extracted_updates_dedups_with_dice_allows_recurring_and_supports_undo() {
        let mut p = new_project("测试项目".into(), None, None);
        p.members = vec![
            ProjectMember {
                id: "m1".into(),
                name: "王明".into(),
                role: "开发".into(),
                is_self: true,
                aliases: vec!["小明".into()],
            },
        ];

        let segs = vec![
            Segment { start: 10.0, end: 15.0, text: "这周由小明完成接口文档并发送周报。".into(), speaker: Some("me".into()) },
            Segment { start: 25.0, end: 30.0, text: "我们决定继续使用本地 JSON 存储，零迁移成本。".into(), speaker: Some("me".into()) },
        ];
        let first = ExtractedProjectUpdate {
            progress_note: Some("敲定数据库选型".into()),
            new_tasks: vec![
                ExtractedTaskInput {
                    title: "整理实验对比表格".into(),
                    assignee: Some("小明".into()),
                    due: Some("周五".into()),
                    quote: Some("完成接口文档".into()),
                    timestamp_secs: None,
                },
                ExtractedTaskInput {
                    title: "发送周报".into(),
                    assignee: Some("我".into()),
                    due: None,
                    quote: None,
                    timestamp_secs: None,
                },
                // 单个汉字必须被 chars().count() < 2 过滤
                ExtractedTaskInput {
                    title: "测".into(),
                    assignee: None,
                    due: None,
                    quote: None,
                    timestamp_secs: None,
                },
            ],
            completed_task_ids: vec![],
            new_decisions: vec![ExtractedDecisionInput {
                content: "继续使用本地 JSON 存储".into(),
                rationale: Some("零迁移成本".into()),
                quote: Some("继续使用本地 JSON 存储".into()),
                timestamp_secs: None,
            }],
        };
        let (t1, c1, d1) = apply_extracted_updates_with_segments(&mut p, "m1", "第1次评审", &segs, first);
        assert_eq!((t1, c1, d1), (2, 0, 1));
        assert_eq!(p.tasks.len(), 2);
        // 别名与「我」均已归一化为王明
        assert!(p.tasks.iter().all(|t| t.assignee.as_deref() == Some("王明")));
        assert_eq!(p.decisions[0].source_timestamp, Some(25.0));

        // 同场轻微改写重跑应被 Dice 相似度拦截，不重复堆叠
        let rerun = ExtractedProjectUpdate {
            progress_note: None,
            new_tasks: vec![ExtractedTaskInput {
                title: "整理并输出实验对比表".into(),
                ..Default::default()
            }],
            completed_task_ids: vec![],
            new_decisions: vec![],
        };
        let (t2, _, _) = apply_extracted_updates_with_segments(&mut p, "m1", "第1次评审", &segs, rerun);
        assert_eq!(t2, 0);

        // 第 2 场会议用带方括号的短 ID 勾完「发送周报」
        let weekly_id = p.tasks.iter().find(|t| t.title == "发送周报").unwrap().id.clone();
        let short_bracket = format!("[{}]", weekly_id.chars().take(8).collect::<String>());
        let second = ExtractedProjectUpdate {
            progress_note: None,
            new_tasks: vec![],
            completed_task_ids: vec![short_bracket],
            new_decisions: vec![],
        };
        let (_, c2, _) = apply_extracted_updates_with_segments(&mut p, "m2", "第2次评审", &[], second);
        assert_eq!(c2, 1);
        let weekly = p.tasks.iter().find(|t| t.id == weekly_id).unwrap();
        assert_eq!(weekly.status, "done");
        assert_eq!(weekly.completed_by_transcript_id.as_deref(), Some("m2"));
        assert_eq!(weekly.completed_by_title.as_deref(), Some("第2次评审"));

        // 第 3 场会议再次提出周期性待办「发送周报」不应被第 1 周已完成项吞掉！
        let third = ExtractedProjectUpdate {
            progress_note: None,
            new_tasks: vec![ExtractedTaskInput {
                title: "发送周报".into(),
                ..Default::default()
            }],
            completed_task_ids: vec![],
            new_decisions: vec![],
        };
        let (t3, _, _) = apply_extracted_updates_with_segments(&mut p, "m3", "第3次评审", &[], third);
        assert_eq!(t3, 1);

        // 撤销第 2 次评审沉淀：原「发送周报」恢复为 todo 且 completed_by_* 清空
        assert!(undo_sync_batch(&mut p, "m2"));
        let weekly_after = p.tasks.iter().find(|t| t.id == weekly_id).unwrap();
        assert_eq!(weekly_after.status, "todo");
        assert_eq!(weekly_after.completed_by_transcript_id, None);
        assert_eq!(weekly_after.completed_by_title, None);
    }

    #[test]
    fn retrieve_relevant_snippets_bm25_supports_speakers_boost_and_followup() {
        let mut p = new_project("架构项目".into(), None, None);
        p.glossary = vec!["AlphaFold".into(), "C++".into(), "MCP".into()];
        p.members = vec![ProjectMember {
            id: "m1".into(),
            name: "张老师".into(),
            role: "导师".into(),
            is_self: false,
            aliases: vec![],
        }];

        let t = Transcript {
            id: "t1".into(),
            title: "技术方案评审".into(),
            created_at: "2026-12-20T10:00:00+08:00".into(),
            source: "recording".into(),
            audio_path: String::new(),
            duration: 60.0,
            status: "done".into(),
            error: None,
            engine: "local".into(),
            segments: vec![
                Segment { start: 5.0, end: 9.0, text: "大家好，之前那个方案时候下来我们就是觉得可能比较应该讨论一下。".into(), speaker: Some("me".into()) },
                Segment { start: 12.0, end: 18.0, text: "关于 C++ 和 MCP 接口，我们下周三之前联调完。".into(), speaker: Some("other".into()) },
                Segment { start: 20.0, end: 25.0, text: "好的，我来写测试。".into(), speaker: Some("me".into()) },
            ],
            summary: None,
            tracks: vec![],
            speakers: vec![
                Speaker { id: "me".into(), name: "我".into() },
                Speaker { id: "other".into(), name: "张老师".into() },
            ],
            project_id: Some(p.id.clone()),
            workflow_status: String::new(),
            workflow_error: None,
            progress_note: None,
            title_rev: 0,
            summary_rev: 0,
        };

        // 能命中说话人「张老师」与技术词「C++」「MCP」并返回 transcript_id / start_secs
        let snips = retrieve_relevant_snippets_for_project(
            Some(&p),
            &[t.clone()],
            "张老师关于 C++ 和 MCP 接口什么时候联调？",
            None,
            5,
        );
        assert!(!snips.is_empty());
        assert_eq!(snips[0].transcript_id, "t1");
        assert_eq!(snips[0].start_secs, 12.0);
        assert_eq!(snips[0].timestamp, "00:12");

        // 多轮代词追问：自动拼接上一轮问题词元做兜底召回
        let followup = retrieve_relevant_snippets_for_project(
            Some(&p),
            &[t],
            "他当时具体怎么定的？",
            Some("张老师关于 MCP 接口的安排"),
            5,
        );
        assert!(!followup.is_empty());
        assert_eq!(followup[0].start_secs, 12.0);
    }

    #[test]
    fn project_crud_path_security_and_reports_export() {
        let tmp = std::env::temp_dir().join(format!("tingji-proj-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        // 路径穿越被拒绝
        assert!(load(&tmp, "../settings").is_err());
        assert!(delete(&tmp, "../settings").is_err());

        let mut p = new_project("科研课题 · 蛋白预测".into(), Some("#0284c7".into()), Some("探索结构预测加速方案".into()));
        p.glossary = vec!["AlphaFold".into(), "MSA".into()];
        p.members = vec![ProjectMember {
            id: "m1".into(),
            name: "陈教授".into(),
            role: "导师".into(),
            is_self: false,
            aliases: vec![],
        }];
        p.overview = Some("## 当前阶段\n已完成基线复现。".into());
        p.reports.push(ProjectReport {
            id: "rep-12345678".into(),
            kind: "weekly".into(),
            title: "第1周项目周报".into(),
            content: "## 本期进展\n完成基线验证。".into(),
            created_at: "2026-12-26T09:00:00+08:00".into(),
        });
        save(&tmp, &p).unwrap();

        let prefix: String = p.id.chars().take(8).collect();
        let mut loaded = find_by_id_or_prefix(&tmp, &prefix).unwrap();
        assert_eq!(loaded.name, "科研课题 · 蛋白预测");

        // 验证多字节 UTF-8 ID 在 format_project_markdown 中不 panic
        let utf8_t = TranscriptMeta {
            id: "会议一二三四五六七八".into(),
            title: "中文ID测试".into(),
            created_at: "2026-12-26T10:00:00+08:00".into(),
            status: "done".into(),
            project_id: Some(p.id.clone()),
            progress_note: None,
        };
        let md = format_project_markdown_with_meta(&loaded, &[utf8_t.clone()]);
        assert!(md.contains("会议一二三四五六"));

        // 验证同步导出总览与 reports/*.md
        let export_dir = tmp.join("exports");
        let sub_name = export_subdir_name(&loaded);
        sync_project_export_markdown_in_subdir(
            export_dir.to_str().unwrap(),
            &sub_name,
            &mut loaded,
            &[utf8_t],
        )
        .unwrap();
        let sub = export_dir.join(&sub_name);
        assert!(sub.join("_项目总览与台账.md").exists());
        assert_eq!(loaded.exported_report_files.len(), 1);
        assert!(sub.join("reports").join(&loaded.exported_report_files[0]).exists());

        remove_project_export_files(
            export_dir.to_str().unwrap(),
            &sub_name,
            &loaded.id,
            &loaded.exported_report_files,
        )
        .unwrap();
        assert!(!sub.join("_项目总览与台账.md").exists());

        delete(&tmp, &loaded.id).unwrap();
        assert!(list(&tmp).is_empty());

        // 两个项目清洗后子目录名碰撞时（如 "A/B" 与 "A:B"），自动附加短 ID 后缀防互相覆盖
        let p_a = new_project("A/B".into(), None, None);
        let p_b = new_project("A:B".into(), None, None);
        save(&tmp, &p_a).unwrap();
        save(&tmp, &p_b).unwrap();
        let sub_a = export_subdir_name_unique(&tmp, &p_a);
        let sub_b = export_subdir_name_unique(&tmp, &p_b);
        assert_ne!(sub_a, sub_b);
        assert!(sub_a.starts_with("A_B_"));
        assert!(sub_b.starts_with("A_B_"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn user_custom_markdown_in_reports_is_preserved_across_sync_migrate_and_delete() {
        // 回归测试（P0-1）：报告目录存在用户自建 .md，同步、清空报告、迁移与删除项目均必须完整保留
        let tmp = std::env::temp_dir().join(format!("tingji-p0-1-{}", uuid::Uuid::new_v4()));
        let export_dir = tmp.join("exports");
        std::fs::create_dir_all(&export_dir).unwrap();

        let mut p = new_project("研发项目".into(), None, None);
        p.reports.push(ProjectReport {
            id: "rep-11111111".into(),
            kind: "weekly".into(),
            title: "第一周周报".into(),
            content: "本周完成架构设计。".into(),
            created_at: "2026-12-26T10:00:00+08:00".into(),
        });
        let old_sub = export_subdir_name(&p);
        sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &old_sub, &mut p, &[]).unwrap();

        let reports_dir = export_dir.join(&old_sub).join("reports");
        let user_md = reports_dir.join("个人补充说明.md");
        std::fs::write(&user_md, "# 我的手工笔记\n请勿删除").unwrap();
        let managed_path = reports_dir.join(&p.exported_report_files[0]);
        assert!(managed_path.exists());

        // 1. 删除应用报告并同步（此时 project.reports 为空）-> 仅删托管报告，用户自建 .md 必须完好
        p.reports.clear();
        sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &old_sub, &mut p, &[]).unwrap();
        assert!(!managed_path.exists(), "已删除的应用报告应被清理");
        assert!(user_md.exists(), "清空报告同步时绝不能误删用户自建 .md");

        // 2. 新增一份报告再迁移到新子目录并清理旧目录 -> 旧目录里用户自建 .md 仍完整保留
        p.reports.push(ProjectReport {
            id: "rep-22222222".into(),
            kind: "weekly".into(),
            title: "第二周周报".into(),
            content: "本周完成测试。".into(),
            created_at: "2026-12-27T10:00:00+08:00".into(),
        });
        sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &old_sub, &mut p, &[]).unwrap();
        let old_managed_files = p.exported_report_files.clone();
        p.name = "研发项目改名".into();
        p.export_dir_slug = compute_export_dir_slug(&p);
        let new_sub = export_subdir_name(&p);
        sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &new_sub, &mut p, &[]).unwrap();
        remove_project_export_files(export_dir.to_str().unwrap(), &old_sub, &p.id, &old_managed_files).unwrap();
        assert!(user_md.exists(), "迁移清理旧目录时绝不能误删用户自建 .md");

        // 3. 在新目录再放一份用户自建 .md，同时用用户内容同名替换托管报告文件（P0-R1）
        //    -> 仅删未替换的托管报告，同名替换的用户文件与自建 .md 均必须完整保留！
        let new_user_md = export_dir.join(&new_sub).join("reports").join("外部资料.md");
        std::fs::write(&new_user_md, "# 外部参考资料").unwrap();
        let replaced_managed_path = export_dir
            .join(&new_sub)
            .join("reports")
            .join(&p.exported_report_files[0]);
        std::fs::write(&replaced_managed_path, "# 用户自行重写的内容\n不含听记归属标记").unwrap();

        remove_project_export_files(export_dir.to_str().unwrap(), &new_sub, &p.id, &p.exported_report_files).unwrap();
        assert!(new_user_md.exists(), "删除项目清理时绝不能误删用户自建 .md");
        assert!(
            replaced_managed_path.exists(),
            "用户用自定义内容同名替换托管报告后，必须因缺少归属标记而完整保留"
        );
        assert!(!export_dir.join(&new_sub).join("_项目总览与台账.md").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_managed_subdir_or_reports_is_rejected_without_touching_target() {
        // 回归测试（P0-2）：导出子目录或 reports 为符号链接时必须直接拒绝访问与删除，绝不跟随越界
        use std::os::unix::fs::symlink;

        let tmp = std::env::temp_dir().join(format!("tingji-p0-2-{}", uuid::Uuid::new_v4()));
        let export_dir = tmp.join("exports");
        let outside = tmp.join("outside_secret");
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let secret_md = outside.join("important.md");
        std::fs::write(&secret_md, "机密文档").unwrap();

        // 情况 A：整个项目导出子目录是符号链接
        let mut p1 = new_project("项目一".into(), None, None);
        let sub1 = export_subdir_name(&p1);
        symlink(&outside, export_dir.join(&sub1)).unwrap();

        assert!(sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &sub1, &mut p1, &[]).is_err());
        assert!(remove_project_export_files(export_dir.to_str().unwrap(), &sub1, &p1.id, &["important.md".into()]).is_err());
        assert!(store::remove_exported_markdown(export_dir.to_str().unwrap(), Some(&sub1), "12345678").is_err());
        assert!(secret_md.exists(), "符号链接目标目录内文件必须毫发无损");

        // 情况 B：项目子目录正常，但 reports 目录是符号链接
        let mut p2 = new_project("项目二".into(), None, None);
        p2.reports.push(ProjectReport {
            id: "rep-99999999".into(),
            kind: "weekly".into(),
            title: "周报".into(),
            content: "内容".into(),
            created_at: "2026-12-26T10:00:00+08:00".into(),
        });
        let sub2 = export_subdir_name(&p2);
        std::fs::create_dir_all(export_dir.join(&sub2)).unwrap();
        symlink(&outside, export_dir.join(&sub2).join("reports")).unwrap();

        assert!(sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &sub2, &mut p2, &[]).is_err());
        assert!(remove_project_export_files(export_dir.to_str().unwrap(), &sub2, &p2.id, &["important.md".into()]).is_err());
        assert!(secret_md.exists(), "reports 符号链接目标目录内文件必须毫发无损");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cross_meeting_dedup_never_overwrites_source_timestamp_from_another_meeting() {
        // 回归测试（P1-8）：会议 B 与会议 A 待办去重时，绝不能把会议 B 的时间戳写到来源为会议 A 的旧待办
        let mut p = new_project("联调项目".into(), None, None);
        let first = ExtractedProjectUpdate {
            progress_note: None,
            new_tasks: vec![ExtractedTaskInput {
                title: "完成核心接口性能压测".into(),
                assignee: None,
                due: None,
                quote: None,
                timestamp_secs: None, // 会议 A 缺失时间戳
            }],
            completed_task_ids: vec![],
            new_decisions: vec![],
        };
        apply_extracted_updates_with_segments(&mut p, "meet-A", "会议A", &[], first);
        assert_eq!(p.tasks.len(), 1);
        assert_eq!(p.tasks[0].source_transcript_id.as_deref(), Some("meet-A"));
        assert_eq!(p.tasks[0].source_timestamp, None);

        // 会议 B 再次提到相同待办并提取到 750.0 秒，同时补全负责人
        let second = ExtractedProjectUpdate {
            progress_note: None,
            new_tasks: vec![ExtractedTaskInput {
                title: "完成核心接口性能压测".into(),
                assignee: Some("张三".into()),
                due: Some("下周五".into()),
                quote: None,
                timestamp_secs: Some(750.0),
            }],
            completed_task_ids: vec![],
            new_decisions: vec![],
        };
        apply_extracted_updates_with_segments(&mut p, "meet-B", "会议B", &[], second);
        assert_eq!(p.tasks.len(), 1);
        assert_eq!(p.tasks[0].source_transcript_id.as_deref(), Some("meet-A"));
        assert_eq!(p.tasks[0].assignee.as_deref(), Some("张三"));
        assert_eq!(p.tasks[0].source_timestamp, None, "严禁把会议 B 的时间戳写到来源为会议 A 的旧待办");

        // 仅同来源会议 A 重新同步时才允许补全时间戳
        let same_meeting = ExtractedProjectUpdate {
            progress_note: None,
            new_tasks: vec![ExtractedTaskInput {
                title: "完成核心接口性能压测".into(),
                assignee: None,
                due: None,
                quote: None,
                timestamp_secs: Some(120.0),
            }],
            completed_task_ids: vec![],
            new_decisions: vec![],
        };
        apply_extracted_updates_with_segments(&mut p, "meet-A", "会议A", &[], same_meeting);
        assert_eq!(p.tasks[0].source_timestamp, Some(120.0));
    }

    #[test]
    fn undo_preserves_manual_edits_reverts_patched_fields_and_restores_previous_batch() {
        // 回归测试（P1-7）：补全字段可撤销、批次后人工修改被保护、多次沉淀撤销恢复上一有效批次
        let mut p = new_project("敏捷项目".into(), None, None);

        // 第 1 次对 meet-1 沉淀：新增待办 T1（无负责人、无截止）与待办 T2
        apply_extracted_updates_with_context(
            &mut p,
            "meet-1",
            "迭代规划会",
            &[],
            ExtractedProjectUpdate {
                progress_note: Some("第一批进展".into()),
                new_tasks: vec![
                    ExtractedTaskInput { title: "编写接口文档".into(), ..Default::default() },
                    ExtractedTaskInput { title: "搭建测试环境".into(), ..Default::default() },
                ],
                completed_task_ids: vec![],
                new_decisions: vec![],
            },
            "",
            None,
        );
        let t1_id = p.tasks.iter().find(|t| t.title == "编写接口文档").unwrap().id.clone();
        let t2_id = p.tasks.iter().find(|t| t.title == "搭建测试环境").unwrap().id.clone();

        // 第 2 次对 meet-1 再次沉淀：给 T1 补全负责人与截止日期，同时勾完 T2
        apply_extracted_updates_with_context(
            &mut p,
            "meet-1",
            "迭代规划会",
            &[],
            ExtractedProjectUpdate {
                progress_note: Some("第二批补充进展".into()),
                new_tasks: vec![ExtractedTaskInput {
                    title: "编写接口文档".into(),
                    assignee: Some("李四".into()),
                    due: Some("周四".into()),
                    ..Default::default()
                }],
                completed_task_ids: vec![t2_id.clone()],
                new_decisions: vec![],
            },
            "synced",
            Some("第一批进展".into()),
        );
        assert_eq!(p.tasks.iter().find(|t| t.id == t1_id).unwrap().assignee.as_deref(), Some("李四"));
        assert_eq!(p.tasks.iter().find(|t| t.id == t2_id).unwrap().status, "done");

        // 模拟用户在第 2 次沉淀之后，人工重开并再次手动完成 T2（updated_at 变更）
        {
            let t2 = p.tasks.iter_mut().find(|t| t.id == t2_id).unwrap();
            t2.status = "done".into();
            t2.updated_at = "2099-01-01T00:00:00+08:00".into();
        }

        // 撤销 meet-1 最近一次（第 2 次）沉淀
        let outcome = undo_sync_batch_with_result(&mut p, "meet-1");
        assert!(outcome.changed);
        // 1. T1 未被人工改过，其补全的负责人和截止日期必须完整恢复为 None
        let t1 = p.tasks.iter().find(|t| t.id == t1_id).unwrap();
        assert_eq!(t1.assignee, None);
        assert_eq!(t1.due, None);
        // 2. T2 在批次后被人工修改过，撤销时必须保留人工完成的 status="done"
        let t2 = p.tasks.iter().find(|t| t.id == t2_id).unwrap();
        assert_eq!(t2.status, "done");
        // 3. 由于第 1 批次仍存在，会议状态应恢复为上一有效批次（synced + "第一批进展"）而非粗暴清空
        assert_eq!(outcome.restore_workflow_status, "synced");
        assert_eq!(outcome.restore_progress_note.as_deref(), Some("第一批进展"));
    }

    #[test]
    fn undo_preserves_manually_edited_decision_and_removes_untouched_decision() {
        // 回归测试（P1-R4）：撤销批次时，人工修改过的决策必须保留，未修改的同批决策正常撤销
        let mut p = new_project("决策保护项目".into(), None, None);
        apply_extracted_updates_with_context(
            &mut p,
            "meet-dec-1",
            "架构评审",
            &[],
            ExtractedProjectUpdate {
                progress_note: Some("确认存储方案".into()),
                new_tasks: vec![],
                completed_task_ids: vec![],
                new_decisions: vec![
                    ExtractedDecisionInput {
                        content: "采用本地 JSON 存储".into(),
                        rationale: Some("零依赖".into()),
                        ..Default::default()
                    },
                    ExtractedDecisionInput {
                        content: "下周二发布内测".into(),
                        rationale: None,
                        ..Default::default()
                    },
                ],
            },
            "",
            None,
        );
        assert_eq!(p.decisions.len(), 2);

        // 模拟用户手动修改其中一条决策的内容/依据
        let edited_id = p
            .decisions
            .iter()
            .find(|d| d.content == "采用本地 JSON 存储")
            .unwrap()
            .id
            .clone();
        if let Some(d) = p.decisions.iter_mut().find(|d| d.id == edited_id) {
            d.rationale = Some("零依赖且配合 OS 文件锁防并发覆写".into());
        }

        let outcome = undo_sync_batch_with_result(&mut p, "meet-dec-1");
        assert!(outcome.changed);
        assert_eq!(p.decisions.len(), 1, "未编辑决策应被撤销，人工编辑过的决策应保留");
        assert_eq!(p.decisions[0].id, edited_id);
        assert_eq!(
            p.decisions[0].rationale.as_deref(),
            Some("零依赖且配合 OS 文件锁防并发覆写")
        );
    }

    #[test]
    fn two_60_char_same_name_projects_have_completely_isolated_export_dirs() {
        // 回归测试（P1-13）：两个 60 字符超长同名项目自动导出目录完全隔离，后缀不被二次截断
        let tmp = std::env::temp_dir().join(format!("tingji-p1-13-{}", uuid::Uuid::new_v4()));
        let export_dir = tmp.join("exports");
        std::fs::create_dir_all(&export_dir).unwrap();

        let long_name = "超长同名项目前缀测试名称用于验证自动导出子目录唯一后缀绝不截断碰撞检查".repeat(2);
        let long_60: String = long_name.chars().take(60).collect();
        assert_eq!(long_60.chars().count(), 60);

        let mut p1 = new_project(long_60.clone(), None, Some("项目一描述".into()));
        let mut p2 = new_project(long_60.clone(), None, Some("项目二描述".into()));
        assert_ne!(p1.export_dir_slug, p2.export_dir_slug);

        let sub1 = export_subdir_name(&p1);
        let sub2 = export_subdir_name(&p2);
        assert_ne!(sub1, sub2);

        sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &sub1, &mut p1, &[]).unwrap();
        sync_project_export_markdown_in_subdir(export_dir.to_str().unwrap(), &sub2, &mut p2, &[]).unwrap();

        let md1 = std::fs::read_to_string(export_dir.join(&sub1).join("_项目总览与台账.md")).unwrap();
        let md2 = std::fs::read_to_string(export_dir.join(&sub2).join("_项目总览与台账.md")).unwrap();
        assert!(md1.contains("项目一描述") && !md1.contains("项目二描述"));
        assert!(md2.contains("项目二描述") && !md2.contains("项目一描述"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
