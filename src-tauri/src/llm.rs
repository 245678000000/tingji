use crate::project::{self, ExtractedProjectUpdate, Project, ProjectCitation};
use crate::settings::Settings;
use crate::store::{Segment, Speaker, Transcript};
use serde::de::DeserializeOwned;
use std::sync::OnceLock;

/// 全局复用 reqwest 连接池，避免每次 LLM 请求重新初始化 TLS 与连接。
fn shared_http_client() -> anyhow::Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(900))
        .build()?;
    Ok(CLIENT.get_or_init(|| built))
}

/// 通用对话消息结构（供单轮及跨会议多轮问答复用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

pub fn format_transcript(segments: &[Segment], speakers: &[Speaker]) -> String {
    let name = |id: &Option<String>| {
        id.as_ref()
            .and_then(|id| speakers.iter().find(|s| &s.id == id))
            .map(|s| format!("{}：", s.name))
            .unwrap_or_default()
    };
    segments
        .iter()
        .map(|s| {
            let t = s.start as u64;
            format!("[{:02}:{:02}] {}{}", t / 60, t % 60, name(&s.speaker), s.text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 去掉推理模型（如 Qwen3、DeepSeek-R1）输出的思考块：
/// - 移除所有成对的 `<think>...</think>`；
/// - 若残留孤立闭合 `</think>`（Ollama 等常见），截断丢弃其前文思考过程；
/// - 若残留未闭合 `<think>`（被 max_tokens 截断），丢弃未闭合思考尾巴。
pub(crate) fn strip_think(s: &str) -> String {
    let mut out = s.to_string();
    loop {
        let Some(a) = out.find("<think>") else {
            break;
        };
        if let Some(rel_b) = out[a + "<think>".len()..].find("</think>") {
            let b = a + "<think>".len() + rel_b;
            out.replace_range(a..b + "</think>".len(), "");
        } else {
            // 未闭合的 <think>：丢弃其及后续内容
            out.truncate(a);
            break;
        }
    }
    // 处理孤立的闭合标签 </think>（开标签被模板吞掉时常见）
    if let Some(end_tag) = out.rfind("</think>") {
        let after = out[end_tag + "</think>".len()..].trim();
        if !after.is_empty() {
            return after.to_string();
        }
        out.replace_range(end_tag..end_tag + "</think>".len(), "");
    }
    out.trim().to_string()
}

/// 归一化多轮对话历史，确保严格满足 Anthropic/严格 OpenAI 网关要求：
/// 1. 过滤空白消息与非法角色；
/// 2. 丢弃开头所有 `assistant` 消息（保证首条必为 `user`）；
/// 3. 合并连续相同角色消息，确保严格 `user -> assistant -> ...` 交替。
pub fn sanitize_chat_history(history: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::new();
    for m in history {
        let role = match m.role.trim() {
            "user" => "user",
            "assistant" => "assistant",
            _ => continue,
        };
        let content = m.content.trim();
        if content.is_empty() {
            continue;
        }
        if out.is_empty() && role == "assistant" {
            continue;
        }
        if let Some(last) = out.last_mut() {
            if last.role == role {
                last.content.push_str("\n\n");
                last.content.push_str(content);
                continue;
            }
        }
        out.push(ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
        });
    }
    out
}

fn friendly(e: reqwest::Error, base: &str) -> anyhow::Error {
    if e.is_connect() {
        if base.contains("localhost") || base.contains("127.0.0.1") {
            return anyhow::anyhow!("连不上本地 AI 服务（{base}），请确认 Ollama / LM Studio 已经启动并下载了模型");
        }
        return anyhow::anyhow!("连不上 {base}，请检查网络和接口地址");
    }
    if e.is_timeout() {
        return anyhow::anyhow!("AI 接口响应超时");
    }
    anyhow::anyhow!("请求 AI 接口失败：{e}")
}

/// 发送多轮消息列表给 OpenAI 兼容或 Anthropic 接口（支持指定温度）。
async fn chat_messages_with_options(
    settings: &Settings,
    key: Option<String>,
    system: &str,
    messages: &[ChatMessage],
    temperature: Option<f32>,
) -> anyhow::Result<String> {
    let clean_msgs = sanitize_chat_history(messages);
    if clean_msgs.is_empty() {
        anyhow::bail!("消息列表为空");
    }
    let client = shared_http_client()?;
    let base = settings.llm_api_base.trim_end_matches('/');

    let (status, text) = if settings.llm_provider == "anthropic" {
        let url = if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };
        let payload_msgs: Vec<serde_json::Value> = clean_msgs
            .iter()
            .map(|m| serde_json::json!({ "role": m.role, "content": m.content }))
            .collect();
        let mut body = serde_json::json!({
            "model": settings.llm_model,
            "max_tokens": 8192,
            "system": system,
            "messages": payload_msgs,
        });
        if let Some(temp) = temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        let resp = client
            .post(url)
            .header("x-api-key", key.unwrap_or_default())
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .map_err(|e| friendly(e, base))?;
        (resp.status(), resp.text().await?)
    } else {
        let mut payload_msgs = Vec::with_capacity(clean_msgs.len() + 1);
        payload_msgs.push(serde_json::json!({ "role": "system", "content": system }));
        for m in &clean_msgs {
            payload_msgs.push(serde_json::json!({ "role": m.role, "content": m.content }));
        }
        let mut body = serde_json::json!({
            "model": settings.llm_model,
            "messages": payload_msgs,
        });
        if let Some(temp) = temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        let mut req = client.post(format!("{base}/chat/completions")).json(&body);
        if let Some(k) = key {
            req = req.bearer_auth(k);
        }
        let resp = req.send().await.map_err(|e| friendly(e, base))?;
        (resp.status(), resp.text().await?)
    };

    if !status.is_success() {
        anyhow::bail!("AI 接口返回 {status}：{}", text.chars().take(300).collect::<String>());
    }
    let v: serde_json::Value = serde_json::from_str(&text)?;
    let content = if settings.llm_provider == "anthropic" {
        v["content"]
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    } else {
        v["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string()
    };
    let stripped = strip_think(&content);
    if stripped.trim().is_empty() {
        anyhow::bail!("AI 返回了空内容");
    }
    Ok(stripped)
}

/// 发送多轮消息列表给 OpenAI 兼容或 Anthropic 接口。
pub async fn chat_messages(
    settings: &Settings,
    key: Option<String>,
    system: &str,
    messages: &[ChatMessage],
) -> anyhow::Result<String> {
    chat_messages_with_options(settings, key, system, messages, None).await
}

pub async fn chat(
    settings: &Settings,
    key: Option<String>,
    system: &str,
    user: &str,
) -> anyhow::Result<String> {
    let msgs = [ChatMessage { role: "user".into(), content: user.to_string() }];
    chat_messages_with_options(settings, key, system, &msgs, None).await
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}…")
}

/// 构造单场会议总结所需的项目背景提示块（让 AI 理解项目上下文、术语、成员与未完待办）。
fn project_hint_for_summary(p: &Project) -> String {
    let mut parts = vec![format!("本次会议归属于项目「{}」。", p.name)];
    if !p.description.trim().is_empty() {
        parts.push(format!("项目背景：{}", truncate_chars(p.description.trim(), 500)));
    }
    if !p.members.is_empty() {
        let list: Vec<String> = p
            .members
            .iter()
            .map(|m| {
                let mut desc = Vec::new();
                if !m.role.trim().is_empty() {
                    desc.push(m.role.trim().to_string());
                }
                if m.is_self {
                    desc.push("本人".to_string());
                }
                if !m.aliases.is_empty() {
                    desc.push(format!("别名：{}", m.aliases.join("/")));
                }
                if desc.is_empty() {
                    m.name.clone()
                } else {
                    format!("{}（{}）", m.name, desc.join("，"))
                }
            })
            .collect();
        parts.push(format!("项目常驻成员：{}", list.join("、")));
    }
    if !p.glossary.is_empty() {
        parts.push(format!(
            "项目专有术语（如转录中有同音错别字请按术语规范还原）：{}",
            p.glossary.join("、")
        ));
    }
    let open_tasks: Vec<String> = p
        .tasks
        .iter()
        .filter(|t| t.status != "done")
        .take(15)
        .map(|t| {
            let who = t.assignee.as_deref().map(|a| format!("（负责人：{a}）")).unwrap_or_default();
            format!("- {}{}", t.title, who)
        })
        .collect();
    if !open_tasks.is_empty() {
        parts.push(format!(
            "当前项目尚未完成的待办（若本场有推进或完成请在纪要中点明）：\n{}",
            open_tasks.join("\n")
        ));
    }
    if let Some(ov) = p.overview.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("项目近期总览参考：\n{}", truncate_chars(ov, 800)));
    }
    parts.join("\n\n")
}

/// 按行边界将超长逐字稿切分为带重叠的分段，供 Map-Reduce 总结使用。
fn split_transcript_chunks(full: &str, chunk_chars: usize, overlap_chars: usize, max_chunks: usize) -> Vec<String> {
    let lines: Vec<&str> = full.lines().collect();
    if lines.is_empty() {
        return vec![];
    }
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < lines.len() && chunks.len() < max_chunks {
        let mut end = start;
        let mut chars = 0usize;
        while end < lines.len() {
            let l_chars = lines[end].chars().count() + 1;
            if end > start && chars + l_chars > chunk_chars {
                break;
            }
            chars += l_chars;
            end += 1;
        }
        chunks.push(lines[start..end].join("\n"));
        if end >= lines.len() {
            break;
        }
        // 回退若干行构造上下文重叠区
        let mut back = end;
        let mut ov = 0usize;
        while back > start + 1 && ov < overlap_chars {
            back -= 1;
            ov += lines[back].chars().count() + 1;
        }
        start = back;
    }
    chunks
}

#[allow(dead_code)]
pub async fn summarize(
    settings: &Settings,
    key: Option<String>,
    segments: &[Segment],
    speakers: &[Speaker],
) -> anyhow::Result<String> {
    summarize_with_project(settings, key, segments, speakers, None).await
}

/// 生成单场会议纪要（若归属某项目，自动采用项目专属模板并注入项目背景、术语、成员和未完成待办；
/// 遇到超长会议自动切换 Map-Reduce 分段摘要，防止本地模型溢出挤掉系统提示或云端超限）。
pub async fn summarize_with_project(
    settings: &Settings,
    key: Option<String>,
    segments: &[Segment],
    speakers: &[Speaker],
    project: Option<&Project>,
) -> anyhow::Result<String> {
    if segments.is_empty() {
        anyhow::bail!("转录稿为空，无法总结");
    }
    let mut system = project
        .map(|p| p.workflow.summary_prompt.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| settings.summary_prompt.clone());
    if let Some(p) = project {
        system.push_str("\n\n---\n");
        system.push_str(&project_hint_for_summary(p));
    }
    if !speakers.is_empty() {
        system.push_str("\n\n转录稿每行开头是说话人名字（如「我：」「对方：」）；归纳要点和待办时请注明是谁说的、谁负责。");
    }

    let full = format_transcript(segments, speakers);
    let is_local_llm = settings.llm_api_base.contains("localhost") || settings.llm_api_base.contains("127.0.0.1");
    let direct_limit = if is_local_llm { 12_000 } else { 28_000 };

    if full.chars().count() <= direct_limit {
        return chat(settings, key, &system, &full).await;
    }

    // 超长会议自动执行 Map-Reduce 分段摘要
    let chunk_size = if is_local_llm { 8_500 } else { 18_000 };
    let chunks = split_transcript_chunks(&full, chunk_size, 300, 10);
    let mut map_system = "你是严谨的会议分段提炼助手。下面是一场长会议的一个时间片段，请提炼本段的核心讨论要点、明确拍板的决策、以及明确指派的待办事项（保留说话人、负责人姓名、截止时间与关键时间戳）。只依据文本，不编造，保持精炼分条输出。".to_string();
    if let Some(p) = project {
        if !p.glossary.is_empty() {
            map_system.push_str(&format!("\n参考术语：{}", p.glossary.join("、")));
        }
    }

    let mut partials = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.iter().enumerate() {
        let prompt = format!("【第 {}/{} 段逐字稿】\n{}", idx + 1, chunks.len(), chunk);
        let note = chat(settings, key.clone(), &map_system, &prompt).await?;
        partials.push(format!("### 第 {} 段要点\n{}", idx + 1, note));
    }

    let merged_input = format!(
        "以下是一场超长会议按时间顺序提炼出的各段要点，请综合去重并严格按照系统要求输出最终完整 Markdown 会议纪要：\n\n{}",
        partials.join("\n\n")
    );
    chat(settings, key, &system, &merged_input).await
}

fn clean_title(raw: &str) -> String {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let stripped = line
        .trim_start_matches('#')
        .trim()
        .strip_prefix("标题：")
        .or_else(|| line.strip_prefix("标题:"))
        .or_else(|| line.strip_prefix("Title:"))
        .unwrap_or(line)
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’' | '《' | '》' | '「' | '」' | '`' | '*' | '。'));
    stripped.chars().take(36).collect::<String>().trim().to_string()
}

/// 根据转录内容调用配置的 AI 模型生成简短具体的标题。
pub async fn generate_title(
    settings: &Settings,
    key: Option<String>,
    segments: &[Segment],
    speakers: &[Speaker],
) -> anyhow::Result<String> {
    if segments.is_empty() {
        anyhow::bail!("转录稿为空，无法生成标题");
    }
    let full = format_transcript(segments, speakers);
    let chars: Vec<char> = full.chars().collect();
    let excerpt = if chars.len() <= 2000 {
        full
    } else {
        let head: String = chars[..1300].iter().collect();
        let tail: String = chars[chars.len() - 700..].iter().collect();
        format!("{head}\n...\n{tail}")
    };
    let system = "你是一名专业的会议记录助手。请根据下面的录音转录内容，用与内容相同的语言起一个简短、具体、一眼能认出主题的标题（建议 6～16 个字，需要时可用「·」连接类型与主题，例如「课题讨论 · 生信分析与实验合作」「项目进度与实习安排」）。只输出标题文字本身，不要加引号、书名号、句号、Markdown 符号或任何解释。";
    let raw = chat(settings, key, system, &excerpt).await?;
    let title = clean_title(&raw);
    if title.is_empty() {
        anyhow::bail!("AI 未返回有效标题");
    }
    Ok(title)
}

/// 字符串感知的括号深度状态机：提取文本中所有顶层平衡 `{ ... }` 候选对象。
fn extract_json_object_candidates(s: &str) -> Vec<&str> {
    let mut candidates = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut start_idx: Option<usize> = None;

    for (i, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            // 仅在进入 JSON 对象内部（depth > 0）后才切换字符串态，避免前置说明文字中的孤立半角引号（如 15" 或混用 "张三”）吞掉后续真正 JSON
            '"' if depth > 0 => in_string = true,
            '{' => {
                if depth == 0 {
                    start_idx = Some(i);
                }
                depth += 1;
            }
            '}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(st) = start_idx.take() {
                            candidates.push(&s[st..=i]);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    candidates
}

/// 轻量 JSON 容错预清洗：剥离字符串外部的 `//` 单行注释与尾随逗号（`,}` / `,]`），转义字符串内部未转义换行。
fn clean_json_relaxed(s: &str) -> String {
    // 第一步：去除字符串外部的单行 // 注释，并转义字符串内部裸换行
    let mut no_comments = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            if escaped {
                no_comments.push(ch);
                escaped = false;
            } else if ch == '\\' {
                no_comments.push(ch);
                escaped = true;
            } else if ch == '"' {
                no_comments.push(ch);
                in_string = false;
            } else if ch == '\n' {
                no_comments.push_str("\\n");
            } else if ch == '\r' {
                // 跳过字符串内部回车符
            } else {
                no_comments.push(ch);
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            no_comments.push(ch);
            i += 1;
        } else if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else {
            no_comments.push(ch);
            i += 1;
        }
    }

    // 第二步：剥离字符串外部的尾随逗号（`,}` 与 `,]`）
    let mut out = String::with_capacity(no_comments.len());
    let nc: Vec<char> = no_comments.chars().collect();
    let mut j = 0usize;
    in_string = false;
    escaped = false;
    while j < nc.len() {
        let ch = nc[j];
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            out.push(ch);
            j += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            j += 1;
            continue;
        }
        if ch == ',' {
            // 向前窥视非空白字符是否为 } 或 ]
            let mut k = j + 1;
            while k < nc.len() && nc[k].is_whitespace() {
                k += 1;
            }
            if k < nc.len() && matches!(nc[k], '}' | ']') {
                j += 1;
                continue;
            }
        }
        out.push(ch);
        j += 1;
    }
    out
}

/// 用于校验候选 JSON 对象是否满足业务结构约束（防止任意无关 JSON 或纯错误对象被接受）。
pub trait JsonObjectValidator: DeserializeOwned {
    fn is_valid_json_object(val: &serde_json::Value) -> bool;
}

impl JsonObjectValidator for ExtractedProjectUpdate {
    fn is_valid_json_object(val: &serde_json::Value) -> bool {
        let Some(map) = val.as_object() else {
            return false;
        };
        // 严禁接受包含 error 字段的错误响应对象
        if map.contains_key("error") {
            return false;
        }
        // 必须至少包含一个预期台账业务键（保留合法空数组结果）
        const EXPECTED_KEYS: &[&str] = &[
            "progress_note",
            "new_tasks",
            "completed_task_ids",
            "new_decisions",
        ];
        EXPECTED_KEYS.iter().any(|k| map.contains_key(*k))
    }
}

fn try_parse_candidate<T: JsonObjectValidator>(s: &str) -> Option<T> {
    let val = serde_json::from_str::<serde_json::Value>(s)
        .or_else(|_| {
            let cleaned = clean_json_relaxed(s);
            serde_json::from_str::<serde_json::Value>(&cleaned)
        })
        .ok()?;
    if !T::is_valid_json_object(&val) {
        return None;
    }
    serde_json::from_value::<T>(val).ok()
}

/// 从可能包含思考块、多代码块、尾随逗号或前后说明文字的 LLM 回复中稳健提取并验证 JSON 对象。
pub fn parse_json_object<T: JsonObjectValidator>(raw: &str) -> anyhow::Result<T> {
    let cleaned = strip_think(raw);
    // 1. 优先尝试整体直接解析（含宽松预清洗与业务键校验）
    if let Some(v) = try_parse_candidate::<T>(&cleaned) {
        return Ok(v);
    }
    // 2. 用字符串感知括号深度状态机倒序尝试所有顶层 `{ ... }` 候选对象（模型先解释后给最终 JSON）
    let candidates = extract_json_object_candidates(&cleaned);
    for cand in candidates.into_iter().rev() {
        if let Some(v) = try_parse_candidate::<T>(cand) {
            return Ok(v);
        }
    }
    anyhow::bail!("AI 返回的结构化内容不是合法的台账 JSON 对象，请重试或更换更强模型")
}

/// 面向台账提取的「头尾 + 关键词窗口」智能采样，防止纯头部截断丢失中后段决策与分工。
fn sample_transcript_for_extraction(segments: &[Segment], speakers: &[Speaker], budget_chars: usize) -> String {
    let full = format_transcript(segments, speakers);
    if full.chars().count() <= budget_chars || segments.is_empty() {
        return full;
    }
    let lines: Vec<String> = full.lines().map(|l| l.to_string()).collect();
    let n = lines.len();
    let mut selected = vec![false; n];

    let head_budget = (budget_chars * 20) / 100;
    let tail_budget = (budget_chars * 35) / 100;
    let kw_budget = budget_chars.saturating_sub(head_budget + tail_budget);

    // 1. 保留开头 20%
    let mut used_head = 0usize;
    for i in 0..n {
        let len = lines[i].chars().count() + 1;
        if used_head > 0 && used_head + len > head_budget {
            break;
        }
        selected[i] = true;
        used_head += len;
    }

    // 2. 保留收尾 35%（真实会议拍板结论与待办分工高频集中区）
    let mut used_tail = 0usize;
    for i in (0..n).rev() {
        if selected[i] {
            break;
        }
        let len = lines[i].chars().count() + 1;
        if used_tail > 0 && used_tail + len > tail_budget {
            break;
        }
        selected[i] = true;
        used_tail += len;
    }

    // 3. 中段按决策/待办/时间高价值关键词加权打分，优先选高密度拍板与分工句及前后各 1 句上下文
    const HIGH_KEYWORDS: &[&str] = &[
        "决定", "拍板", "定下来", "负责", "截止", "完成", "搞定", "做好了", "已完成", "待办", "todo", "action",
        "交给", "安排", "结论", "deadline", "上线", "发布",
    ];
    const MID_KEYWORDS: &[&str] = &[
        "确定", "跟进", "之前", "周五", "下周", "明天", "确认", "风险", "阻塞", "方案",
    ];
    let mut scored_lines: Vec<(usize, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if selected[i] {
            continue;
        }
        let lc = line.to_lowercase();
        let hi = HIGH_KEYWORDS.iter().filter(|&&k| lc.contains(k)).count();
        let mid = MID_KEYWORDS.iter().filter(|&&k| lc.contains(k)).count();
        let score = hi * 3 + mid;
        if score > 0 {
            scored_lines.push((score, i));
        }
    }
    // 得分高优先，同分优先中后段（真实会议拍板常在后半段）
    scored_lines.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut used_kw = 0usize;
    for (_, i) in scored_lines {
        if used_kw >= kw_budget {
            break;
        }
        // 先确保命中句本身进入预算，再按剩余空间补前后 1 句上下文
        if !selected[i] {
            let len = lines[i].chars().count() + 1;
            if used_kw + len <= kw_budget {
                selected[i] = true;
                used_kw += len;
            } else {
                continue;
            }
        }
        for j in [i.saturating_sub(1), (i + 1).min(n - 1)] {
            if !selected[j] {
                let len = lines[j].chars().count() + 1;
                if used_kw + len <= kw_budget {
                    selected[j] = true;
                    used_kw += len;
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut skipped = false;
    for (i, line) in lines.into_iter().enumerate() {
        if selected[i] {
            if skipped {
                out.push("…（略去中间非关键对话）…".to_string());
                skipped = false;
            }
            out.push(line);
        } else {
            skipped = true;
        }
    }
    out.join("\n")
}

/// 从单场会议中提取结构化项目增量（一句话阶段进展、新增待办、已完成的旧待办、新增决策）。
/// 使用低温度 0.1，并在小模型输出非法 JSON 时自动触发 1 次修复重试。
pub async fn extract_project_updates(
    settings: &Settings,
    key: Option<String>,
    project: &Project,
    transcript: &Transcript,
) -> anyhow::Result<ExtractedProjectUpdate> {
    let summary = transcript.summary.as_deref().unwrap_or("").trim();
    if summary.is_empty() && transcript.segments.is_empty() {
        anyhow::bail!("会议内容为空，无法提取项目台账");
    }

    let open_tasks: Vec<String> = project
        .tasks
        .iter()
        .filter(|t| t.status != "done")
        .take(60)
        .map(|t| {
            // 使用 UTF-8 安全的 chars().take(8) 避免多字节字符切片 panic
            let short_id: String = t.id.chars().take(8).collect();
            let who = t.assignee.as_deref().unwrap_or("未指定");
            format!("- [{short_id}] {} (负责人：{who})", t.title)
        })
        .collect();
    let open_tasks_block = if open_tasks.is_empty() {
        "（当前没有未完成旧待办）".to_string()
    } else {
        open_tasks.join("\n")
    };

    let members_block = if project.members.is_empty() {
        "（未预设成员）".to_string()
    } else {
        project
            .members
            .iter()
            .map(|m| {
                let mut tags = Vec::new();
                if !m.role.trim().is_empty() {
                    tags.push(m.role.trim().to_string());
                }
                if m.is_self {
                    tags.push("本人".to_string());
                }
                if !m.aliases.is_empty() {
                    tags.push(format!("别名:{}", m.aliases.join("/")));
                }
                if tags.is_empty() {
                    m.name.clone()
                } else {
                    format!("{}({})", m.name, tags.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join("、")
    };

    let system = "你是严谨的项目工作流信息抽取助手。请严格依据给定会议内容，提取对项目台账的结构化增量，并且【只输出一个合法 JSON 对象】，不要输出任何 Markdown 解释或额外文字。\n\nJSON Schema：\n{\n  \"progress_note\": \"用一句话（20~50字）概括本场会议对项目的实质进展或核心结论\",\n  \"new_tasks\": [\n    { \"title\": \"具体可执行的待办事项\", \"assignee\": \"负责人姓名或null\", \"due\": \"截止时间或null\", \"quote\": \"逐字稿中对应原话简短摘录(10~25字)或null\" }\n  ],\n  \"completed_task_ids\": [\"仅填写本场会议明确确认已经完成的旧待办方括号内8位ID，不含方括号\"],\n  \"new_decisions\": [\n    { \"content\": \"明确拍板的决策结论\", \"rationale\": \"简要依据或背景，没有填null\", \"quote\": \"逐字稿中对应原话简短摘录(10~25字)或null\" }\n  ]\n}\n\n严格规则：\n1. 只提取会议中真实明确的内容，严禁编造或推测；没有对应项就返回空数组 []，不要填 null。\n2. 已有未完成旧待办中若只是再次提及但尚未完成，不要重复放入 new_tasks，也不要放入 completed_task_ids。\n3. 负责人优先匹配项目成员名单中的规范姓名（包括将别名或本人「我」规范化为对应成员姓名）。";

    let mut user = format!(
        "【项目】{}\n【常驻成员】{}\n【当前未完成旧待办】\n{}\n\n【本场会议标题】{}\n【会议时间】{}\n",
        project.name, members_block, open_tasks_block, transcript.title, transcript.created_at
    );
    if !summary.is_empty() {
        user.push_str("\n【本场会议纪要】\n");
        user.push_str(&truncate_chars(summary, 5000));
        user.push('\n');
    }
    if !transcript.segments.is_empty() {
        // 头尾 + 关键词窗口采样，精准覆盖收尾决策与待办核验
        let budget = if summary.is_empty() { 10_000 } else { 4_000 };
        user.push_str("\n【逐字稿关键摘录】\n");
        user.push_str(&sample_transcript_for_extraction(&transcript.segments, &transcript.speakers, budget));
    }

    let msgs = [ChatMessage { role: "user".into(), content: user }];
    let raw = chat_messages_with_options(settings, key.clone(), system, &msgs, Some(0.1)).await?;
    match parse_json_object::<ExtractedProjectUpdate>(&raw) {
        Ok(parsed) => Ok(parsed),
        Err(_) => {
            // 小模型偶发格式畸形时自动做 1 次轻量修复重试
            let repair_user = format!(
                "你上一次的输出不是严格合法 JSON，请仅修复格式并输出一个合法 JSON 对象（键名为 progress_note、new_tasks、completed_task_ids、new_decisions，空列表用 []，不要任何解释）：\n\n{}",
                truncate_chars(&raw, 4000)
            );
            let repair_msgs = [ChatMessage { role: "user".into(), content: repair_user }];
            let repaired = chat_messages_with_options(
                settings,
                key,
                "你是 JSON 语法修复器，只输出单个严格合法的 JSON 对象。",
                &repair_msgs,
                Some(0.1),
            )
            .await?;
            parse_json_object::<ExtractedProjectUpdate>(&repaired)
        }
    }
}

/// 当单场会议纪要超过预算时，优先保留「决策」「待办」章节，剩余预算再给「概述」「要点」，
/// 彻底避免按头部截断把最重要的决策与待办砍掉。
fn extract_key_summary_excerpt(summary: &str, max_chars: usize) -> String {
    if summary.chars().count() <= max_chars {
        return summary.to_string();
    }
    if max_chars < 60 {
        return truncate_chars(summary, max_chars);
    }

    // 按二级/三级标题拆分章节
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut cur_heading = String::new();
    let mut cur_body: Vec<&str> = Vec::new();
    for line in summary.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") || trimmed.starts_with("### ") {
            if !cur_heading.is_empty() || !cur_body.is_empty() {
                sections.push((cur_heading.clone(), cur_body.join("\n")));
                cur_body.clear();
            }
            cur_heading = trimmed.to_string();
        } else {
            cur_body.push(line);
        }
    }
    if !cur_heading.is_empty() || !cur_body.is_empty() {
        sections.push((cur_heading, cur_body.join("\n")));
    }

    let is_priority = |h: &str| {
        let lc = h.to_lowercase();
        lc.contains("决策")
            || lc.contains("待办")
            || lc.contains("结论")
            || lc.contains("行动")
            || lc.contains("decision")
            || lc.contains("action")
            || lc.contains("todo")
    };

    let priority_secs: Vec<String> = sections
        .iter()
        .filter(|(h, b)| is_priority(h) && !b.trim().is_empty())
        .map(|(h, b)| format!("{h}\n{}", b.trim()))
        .collect();
    let other_secs: Vec<String> = sections
        .iter()
        .filter(|(h, b)| !is_priority(h) && !b.trim().is_empty())
        .map(|(h, b)| {
            if h.is_empty() {
                b.trim().to_string()
            } else {
                format!("{h}\n{}", b.trim())
            }
        })
        .collect();

    if priority_secs.is_empty() {
        return truncate_chars(summary, max_chars);
    }

    let priority_joined = priority_secs.join("\n\n");
    let p_len = priority_joined.chars().count();
    // 为决策/待办至少预留 60% 预算，其余给概述与要点
    let p_cap = max_chars.min((max_chars * 65) / 100).max(p_len.min(max_chars));
    let p_part = truncate_chars(&priority_joined, p_cap);
    let left = max_chars.saturating_sub(p_part.chars().count() + 2);
    if left >= 40 && !other_secs.is_empty() {
        let o_part = truncate_chars(&other_secs.join("\n\n"), left);
        format!("{o_part}\n\n{p_part}")
    } else {
        p_part
    }
}

/// 组装项目级多会议精简上下文，供项目滚动总览、场景报告与跨会议问答共用：
/// - 时间加权动态预算（近期 4 场高配额，更早会议自动分层压缩为单行）；
/// - 截断单场纪要时优先保留「决策」与「待办」章节；
/// - 最终输出严格不超过 `max_total_chars`。
pub(crate) fn build_project_context(project: &Project, transcripts: &[Transcript], max_total_chars: usize) -> String {
    let mut header_blocks = Vec::new();
    header_blocks.push(format!("项目名称：{}", project.name));
    if !project.description.trim().is_empty() {
        header_blocks.push(format!("项目背景与目标：{}", truncate_chars(project.description.trim(), 600)));
    }
    if !project.members.is_empty() {
        let m: Vec<String> = project
            .members
            .iter()
            .map(|x| if x.role.is_empty() { x.name.clone() } else { format!("{}（{}）", x.name, x.role) })
            .collect();
        header_blocks.push(format!("常驻成员：{}", m.join("、")));
    }
    if !project.glossary.is_empty() {
        header_blocks.push(format!("专有术语：{}", truncate_chars(&project.glossary.join("、"), 500)));
    }

    // 当前待办台账（控制头部总占比，给会议正文留足空间）
    let open: Vec<String> = project
        .tasks
        .iter()
        .filter(|t| t.status != "done")
        .take(35)
        .map(|t| {
            let who = t.assignee.as_deref().map(|a| format!(" · 负责人：{a}")).unwrap_or_default();
            let due = t.due.as_deref().map(|d| format!(" · 截止：{d}")).unwrap_or_default();
            format!("- [进行中] {}{}{}", t.title, who, due)
        })
        .collect();
    let done: Vec<String> = project
        .tasks
        .iter()
        .filter(|t| t.status == "done")
        .take(12)
        .map(|t| format!("- [已完成] {}", t.title))
        .collect();
    if !open.is_empty() || !done.is_empty() {
        let mut block = vec!["【项目待办台账】".to_string()];
        block.extend(open);
        block.extend(done);
        header_blocks.push(truncate_chars(&block.join("\n"), (max_total_chars * 25) / 100));
    }

    // 关键决策日志
    if !project.decisions.is_empty() {
        let decs: Vec<String> = project
            .decisions
            .iter()
            .take(25)
            .map(|d| {
                let date: String = d.created_at.chars().take(10).collect();
                let why = d.rationale.as_deref().map(|r| format!("（依据：{r}）")).unwrap_or_default();
                format!("- [{date}] {}{}", d.content, why)
            })
            .collect();
        header_blocks.push(truncate_chars(
            &format!("【关键决策日志】\n{}", decs.join("\n")),
            (max_total_chars * 20) / 100,
        ));
    }

    let mut header_str = header_blocks.join("\n\n");
    let header_cap = (max_total_chars * 55) / 100;
    if header_str.chars().count() > header_cap {
        header_str = truncate_chars(&header_str, header_cap);
    }

    // 关联会议按时间正序排列，但预算向近期 4 场倾斜，早期会议自动分层压缩
    let mut chronological: Vec<&Transcript> = transcripts.iter().collect();
    chronological.sort_by(|a, b| a.created_at.cmp(&b.created_at));

    if chronological.is_empty() {
        return truncate_chars(&header_str, max_total_chars);
    }

    let remain = max_total_chars.saturating_sub(header_str.chars().count() + 80);
    if remain < 120 {
        return truncate_chars(&header_str, max_total_chars);
    }

    let recent_count = chronological.len().min(4);
    let split_at = chronological.len() - recent_count;
    let older = &chronological[..split_at];
    let recent = &chronological[split_at..];

    let older_budget = if older.is_empty() { 0 } else { (remain * 30) / 100 };
    let recent_budget = remain.saturating_sub(older_budget);
    let per_recent = (recent_budget / recent.len().max(1)).clamp(200, 2400);

    let mut m_blocks = vec![format!("【关联会议记录（共 {} 场，按时间从早到晚）】", chronological.len())];

    // 1. 早期会议分层压缩
    if !older.is_empty() && older_budget >= 80 {
        let per_old = older_budget / older.len();
        let mut old_lines = Vec::new();
        let mut used_old = 0usize;
        if per_old >= 220 {
            let body_cap = per_old.saturating_sub(60).min(800);
            for t in older {
                let date: String = t.created_at.chars().take(10).collect();
                let note = t
                    .progress_note
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|n| format!(" | 进展：{n}"))
                    .unwrap_or_default();
                let body = if let Some(sum) = t.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    extract_key_summary_excerpt(sum, body_cap)
                } else if !t.segments.is_empty() {
                    truncate_chars(&format_transcript(&t.segments, &t.speakers), body_cap)
                } else {
                    "（暂无转写内容）".into()
                };
                let entry = format!("### [{}] {}{}\n{}", date, t.title, note, body);
                let elen = entry.chars().count() + 2;
                if used_old + elen > older_budget {
                    break;
                }
                used_old += elen;
                old_lines.push(entry);
            }
        } else {
            // 场次极多时：早期会议仅保留 `[日期] 标题 — progress_note` 单行摘要，从最新向更早填充
            let mut rev_kept = Vec::new();
            let mut omitted = 0usize;
            for t in older.iter().rev() {
                let date: String = t.created_at.chars().take(10).collect();
                let note = t
                    .progress_note
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|n| format!(" — {}", truncate_chars(n, 60)))
                    .unwrap_or_default();
                let line = format!("- [{}] {}{}", date, truncate_chars(&t.title, 30), note);
                let llen = line.chars().count() + 1;
                if used_old + llen > older_budget.saturating_sub(30) {
                    omitted += 1;
                    continue;
                }
                used_old += llen;
                rev_kept.push(line);
            }
            rev_kept.reverse();
            if omitted > 0 {
                old_lines.push(format!("（更早 {omitted} 场会议已折叠）"));
            }
            if !rev_kept.is_empty() {
                old_lines.push(format!("### 早期会议脉络\n{}", rev_kept.join("\n")));
            }
        }
        m_blocks.extend(old_lines);
    }

    // 2. 近期核心会议（优先保留决策与待办段落）
    for t in recent {
        let date: String = t.created_at.chars().take(10).collect();
        let body_cap = per_recent.saturating_sub(60).max(120);
        let body = if let Some(sum) = t.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            extract_key_summary_excerpt(sum, body_cap)
        } else if !t.segments.is_empty() {
            truncate_chars(&format_transcript(&t.segments, &t.speakers), body_cap)
        } else {
            "（暂无转写内容）".into()
        };
        let note = t
            .progress_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| format!(" | 进展：{n}"))
            .unwrap_or_default();
        m_blocks.push(format!("### [{}] {}{}\n{}", date, t.title, note, body));
    }

    let combined = format!("{header_str}\n\n{}", m_blocks.join("\n\n"));
    truncate_chars(&combined, max_total_chars)
}

/// 生成或滚动更新「项目当前全貌」Markdown 文档。
pub async fn generate_project_overview(
    settings: &Settings,
    key: Option<String>,
    project: &Project,
    transcripts: &[Transcript],
) -> anyhow::Result<String> {
    if transcripts.is_empty() && project.tasks.is_empty() && project.decisions.is_empty() {
        anyhow::bail!("项目里还没有会议记录或台账内容，先录一场会议或导入文件吧");
    }
    let context = build_project_context(project, transcripts, 18_000);
    let system = "你是一名资深项目总控与知识管理顾问。请综合该项目历次会议纪要、待办台账与决策日志，输出一份清晰、实时反映当前状态的项目滚动总览（Markdown 格式），包含以下四个部分：\n\n## 当前阶段与整体结论\n2～4 句话直击项目当前推进到了哪一步、核心目标状态如何。\n\n## 关键进展脉络\n按时间或主题梳理已取得的重要成果与重要决策演变（尽量注明来源会议名称）。\n\n## 当前焦点与未闭环事项\n归纳最紧急的进行中待办（标明负责人与截止时间）及潜在风险/阻塞点。\n\n## 下一步建议\n给出 2～4 条具体可执行的推进建议。\n\n严格依据已有记录，不要编造事实，语言凝练专业。";
    chat(settings, key, system, &context).await
}

/// 生成项目级场景交付报告（周报 / 阶段复盘 / 待办催办清单 / 自定义报告）。
/// 返回 `(报告标题, Markdown 正文)`。
pub async fn generate_project_report(
    settings: &Settings,
    key: Option<String>,
    project: &Project,
    transcripts: &[Transcript],
    kind: &str,
    custom_instruction: Option<&str>,
) -> anyhow::Result<(String, String)> {
    if transcripts.is_empty() && project.tasks.is_empty() && project.decisions.is_empty() {
        anyhow::bail!("项目里还没有足够的内容可以生成报告");
    }
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let context = build_project_context(project, transcripts, 20_000);
    let (title, prompt) = match kind {
        "weekly" => (
            format!("{} · 项目周报（{}）", project.name, today),
            "请基于本项目资料，撰写一份结构专业、可直接向上汇报或团队同步的【项目周报】（Markdown 格式）：\n1. 本期核心进展与已完成事项\n2. 关键决策与方案确认\n3. 进行中重点事项与下阶段计划（附负责人与截止时间）\n4. 风险、依赖与需要协调的问题\n严禁编造，尽量注明关键事项对应的会议出处。",
        ),
        "retrospective" => (
            format!("{} · 阶段复盘（{}）", project.name, today),
            "请基于本项目历次会议与决策演变，撰写一份深度的【阶段复盘报告】（Markdown 格式）：\n1. 阶段目标与达成情况\n2. 关键里程碑与重要决策回顾（含决策演变原因）\n3. 暴露出的主要瓶颈、反复讨论点或延期事项\n4. 下一阶段行动重点与流程改进建议\n全部结论需基于真实会议内容。",
        ),
        "action_items" => (
            format!("{} · 待办与跟进清单（{}）", project.name, today),
            "请将本项目当前所有未完成待办与近期会议新指派事项，整理成一份可直接复制到群里同步的【待办跟进与催办清单】（Markdown 格式）：\n- 按负责人分组列出待办项、截止时间与背景上下文\n- 单独列出尚未明确负责人的认领项\n- 末尾给出优先跟进提醒（最多 3 条）",
        ),
        _ => {
            let ins = custom_instruction.unwrap_or("").trim();
            if ins.is_empty() {
                anyhow::bail!("请输入自定义报告的生成要求");
            }
            (
                format!("{} · 定制报告（{}）", project.name, today),
                ins,
            )
        }
    };

    let system = format!(
        "你是项目「{}」的专属文档撰写助手。严格基于用户提供的真实项目资料输出 Markdown 正文，不要杜撰不存在的数据或人名。\n\n具体撰写要求：\n{}",
        project.name, prompt
    );
    let content = chat(settings, key, &system, &context).await?;
    Ok((title, content))
}

/// 项目内跨会议多轮 AI 对话：自动融合项目全局上下文 + 升级版 BM25 原话片段，并返回可点击溯源引用列表。
pub async fn ask_project(
    settings: &Settings,
    key: Option<String>,
    project: &Project,
    transcripts: &[Transcript],
    question: &str,
) -> anyhow::Result<(String, Vec<ProjectCitation>)> {
    let q = question.trim();
    if q.is_empty() {
        anyhow::bail!("提问内容不能为空");
    }

    let prev_user_q = project
        .chat_history
        .iter()
        .rev()
        .find(|m| m.role == "user" && !m.content.trim().is_empty())
        .map(|m| m.content.as_str());

    let base_context = build_project_context(project, transcripts, 15_000);
    let snippets = project::retrieve_relevant_snippets_for_project(
        Some(project),
        transcripts,
        q,
        prev_user_q,
        12,
    );
    let citations: Vec<ProjectCitation> = snippets
        .iter()
        .take(6)
        .map(|s| ProjectCitation {
            transcript_id: s.transcript_id.clone(),
            title: s.transcript_title.clone(),
            start_secs: s.start_secs,
            timestamp: s.timestamp.clone(),
            excerpt: s.excerpt.clone(),
        })
        .collect();

    let snippet_block = if snippets.is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = snippets
            .iter()
            .map(|s| format!("- [{} · {} {}] {}", s.transcript_title, s.created_date, s.timestamp, s.text))
            .collect();
        format!("\n\n【与当前问题最相关的原话片段】\n{}", lines.join("\n"))
    };

    let system = format!(
        "你是项目「{}」的专属 AI 助理，熟悉该项目所有历史会议纪要、原话记录、待办清单与决策日志。\n回答要求：\n1. 严格依据下方项目资料与原话片段回答，不要编造未发生过的讨论。\n2. 引用某场会议的结论或原话时，请用「[会议标题]」或「[会议标题 MM:SS]」标明出处，方便用户核对。\n3. 如果资料中没有提到相关信息，直接如实告知，并说明最接近的相关记录。\n\n{}{}",
        project.name, base_context, snippet_block
    );

    // 携带最近 10 条历史对话并严格归一化（防连续双 user 或 assistant 开头引发 Anthropic 400）
    let history_slice = if project.chat_history.len() > 10 {
        &project.chat_history[project.chat_history.len() - 10..]
    } else {
        &project.chat_history[..]
    };
    let mut raw_messages: Vec<ChatMessage> = history_slice
        .iter()
        .map(|m| ChatMessage { role: m.role.clone(), content: m.content.clone() })
        .collect();
    raw_messages.push(ChatMessage { role: "user".into(), content: q.to_string() });
    let messages = sanitize_chat_history(&raw_messages);

    let answer = chat_messages(settings, key, &system, &messages).await?;
    Ok((answer, citations))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_think_handles_paired_orphan_and_unclosed_tags() {
        assert_eq!(strip_think("<think>内部推理</think>正式回复"), "正式回复");
        assert_eq!(strip_think("无开标签推理内容</think>\n{\"ok\": true}"), "{\"ok\": true}");
        assert_eq!(strip_think("正文前段<think>被截断的思考"), "正文前段");
        assert_eq!(strip_think("<think>全被截断"), "");
    }

    #[test]
    fn sanitize_chat_history_enforces_alternating_user_first() {
        let raw = vec![
            ChatMessage { role: "assistant".into(), content: "孤立回复".into() },
            ChatMessage { role: "user".into(), content: "   ".into() },
            ChatMessage { role: "user".into(), content: "问题1".into() },
            ChatMessage { role: "user".into(), content: "问题2".into() },
            ChatMessage { role: "assistant".into(), content: "回答1".into() },
            ChatMessage { role: "assistant".into(), content: "回答2".into() },
            ChatMessage { role: "user".into(), content: "问题3".into() },
        ];
        let clean = sanitize_chat_history(&raw);
        assert_eq!(clean.len(), 3);
        assert_eq!(clean[0].role, "user");
        assert_eq!(clean[0].content, "问题1\n\n问题2");
        assert_eq!(clean[1].role, "assistant");
        assert_eq!(clean[1].content, "回答1\n\n回答2");
        assert_eq!(clean[2].role, "user");
        assert_eq!(clean[2].content, "问题3");
    }

    #[test]
    fn parse_json_object_handles_think_multiple_blocks_and_trailing_commas() {
        let raw = r#"思考过程里先画个示例 {"fake": 1}</think>
下面给出结构化结果（带注释和尾随逗号）：
```json
{
  "progress_note": "确定了新版项目工作流的数据模型。", // 行尾注释
  "new_tasks": [
    { "title": "实现后端项目存储", "assignee": "我", "due": "明天", },
  ],
  "completed_task_ids": ["abcd1234",],
  "new_decisions": [
    { "content": "沿用本地 JSON 存储", "rationale": "零迁移风险", },
  ],
}
```
注：括号 {示例} 不会干扰最终结果！"#;
        let parsed: ExtractedProjectUpdate = parse_json_object(raw).unwrap();
        assert_eq!(parsed.progress_note.as_deref(), Some("确定了新版项目工作流的数据模型。"));
        assert_eq!(parsed.new_tasks.len(), 1);
        assert_eq!(parsed.new_tasks[0].assignee.as_deref(), Some("我"));
        assert_eq!(parsed.completed_task_ids, vec!["abcd1234"]);
        assert_eq!(parsed.new_decisions.len(), 1);
    }

    #[test]
    fn build_project_context_respects_budget_and_preserves_decisions_for_many_meetings() {
        let p = project::new_project("超长周期项目".into(), None, Some("持续一年的项目".into()));
        let mut ts = Vec::new();
        for i in 0..80 {
            let month = (i / 28) + 1;
            let day = (i % 28) + 1;
            ts.push(Transcript {
                id: format!("t-{i:03}"),
                title: format!("第 {i} 次周例会"),
                created_at: format!("2026-{month:02}-{day:02}T10:00:00+08:00"),
                source: "recording".into(),
                audio_path: String::new(),
                duration: 1800.0,
                status: "done".into(),
                error: None,
                engine: "local".into(),
                segments: vec![],
                summary: Some(format!(
                    "## 概述\n{}\n\n## 决策\n- 关键拍板结论第{i}条\n\n## 待办\n- [ ] 核心待办第{i}项",
                    "冗长寒暄背景描述".repeat(120)
                )),
                tracks: vec![],
                speakers: vec![],
                project_id: Some(p.id.clone()),
                workflow_status: "synced".into(),
                workflow_error: None,
                progress_note: Some(format!("完成阶段任务{i}")),
                title_rev: 0,
                summary_rev: 0,
            });
        }
        let ctx = build_project_context(&p, &ts, 6_000);
        // 严格不超过上限（含末尾省略号）
        assert!(ctx.chars().count() <= 6_001, "context len={}", ctx.chars().count());
        // 近期会议的决策与待办必须被保留，而非被开头冗长寒暄挤掉
        assert!(ctx.contains("关键拍板结论第79条"));
        assert!(ctx.contains("核心待办第79项"));
    }

    #[test]
    fn sample_transcript_for_extraction_keeps_tail_decisions_and_keywords() {
        let mut segs = Vec::new();
        for i in 0..120 {
            let text = if i == 60 {
                "这里我们正式决定由张老师负责下周五之前上线新接口。".to_string()
            } else if i == 118 {
                "最后收尾拍板：下周一评审通过后立即发布。".to_string()
            } else {
                format!("第{i}句常规背景同步和日常沟通内容，用来模拟超长会议的中间过程。")
            };
            segs.push(Segment {
                start: (i * 10) as f64,
                end: (i * 10 + 8) as f64,
                text,
                speaker: None,
            });
        }
        let sampled = sample_transcript_for_extraction(&segs, &[], 900);
        assert!(sampled.contains("正式决定由张老师负责下周五之前上线新接口"));
        assert!(sampled.contains("最后收尾拍板：下周一评审通过后立即发布"));
    }

    #[test]
    fn split_transcript_chunks_creates_overlapping_segments() {
        let lines: Vec<String> = (0..40)
            .map(|i| format!("[{:02}:00] 第{i:02}行会议发言内容测试数据。", i))
            .collect();
        let full = lines.join("\n");
        let chunks = split_transcript_chunks(&full, 240, 60, 10);
        assert!(chunks.len() >= 3);
        // 相邻分块之间应有行级重叠，防止边界句上下文断裂
        let first_last_line = chunks[0].lines().last().unwrap();
        assert!(chunks[1].contains(first_last_line));
    }

    #[test]
    fn parse_json_object_ignores_unclosed_quote_before_json() {
        let raw_mixed = "说明：负责人填 \"张三”，屏幕 15\" 配置完成。\n{\"progress_note\":\"ok\",\"new_tasks\":[],\"completed_task_ids\":[],\"new_decisions\":[]}";
        let parsed: ExtractedProjectUpdate = parse_json_object(raw_mixed).unwrap();
        assert_eq!(parsed.progress_note.as_deref(), Some("ok"));
        assert!(parsed.new_tasks.is_empty());

        let raw_single = "注：仅需更新 15\" 设备字段\n```json\n{\"progress_note\":\"单引号前置容错\",\"new_tasks\":[{\"title\":\"核验硬件\",\"assignee\":\"李工\"}]}\n```";
        let parsed2: ExtractedProjectUpdate = parse_json_object(raw_single).unwrap();
        assert_eq!(parsed2.progress_note.as_deref(), Some("单引号前置容错"));
        assert_eq!(parsed2.new_tasks.len(), 1);
    }

    #[test]
    fn parse_json_object_rejects_error_or_unrelated_objects_and_accepts_valid_empty() {
        // 回归测试（P2-3）：纯错误 JSON 与无关 JSON 绝不能被当合法台账结果接受
        assert!(parse_json_object::<ExtractedProjectUpdate>(r#"{"error":"fail"}"#).is_err());
        assert!(parse_json_object::<ExtractedProjectUpdate>(r#"{"error":"模型无法提取","new_tasks":[]}"#).is_err());
        assert!(parse_json_object::<ExtractedProjectUpdate>(r#"{"status":"ok","foo":"bar"}"#).is_err());
        assert!(parse_json_object::<ExtractedProjectUpdate>(r#"{}"#).is_err());

        // 尾部夹带无关 JSON 对象时应自动跳过，命中前面真正包含业务键的台账对象
        let mixed = r#"{"progress_note":"正常提取","new_tasks":[]} 附注：{"meta":"ignored"}"#;
        let parsed: ExtractedProjectUpdate = parse_json_object(mixed).unwrap();
        assert_eq!(parsed.progress_note.as_deref(), Some("正常提取"));

        // 合法的空数组台账结果应当被接受
        let valid_empty = r#"{"progress_note":null,"new_tasks":[],"completed_task_ids":[],"new_decisions":[]}"#;
        let empty_parsed: ExtractedProjectUpdate = parse_json_object(valid_empty).unwrap();
        assert!(empty_parsed.new_tasks.is_empty());
        assert!(empty_parsed.new_decisions.is_empty());
    }
}
