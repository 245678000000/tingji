use crate::settings::Settings;
use crate::store::{Segment, Speaker};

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

/// 去掉推理模型（如 Qwen3、DeepSeek-R1）输出的 <think>…</think>。
fn strip_think(s: &str) -> String {
    let mut out = s.to_string();
    while let (Some(a), Some(b)) = (out.find("<think>"), out.find("</think>")) {
        if b < a {
            break;
        }
        out.replace_range(a..b + "</think>".len(), "");
    }
    out.trim().to_string()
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

pub async fn chat(
    settings: &Settings,
    key: Option<String>,
    system: &str,
    user: &str,
) -> anyhow::Result<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(900))
        .build()?;
    let base = settings.llm_api_base.trim_end_matches('/');

    let (status, text) = if settings.llm_provider == "anthropic" {
        let url = if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };
        let resp = client
            .post(url)
            .header("x-api-key", key.unwrap_or_default())
            .header("anthropic-version", "2023-06-01")
            .json(&serde_json::json!({
                "model": settings.llm_model,
                "max_tokens": 8192,
                "system": system,
                "messages": [{ "role": "user", "content": user }],
            }))
            .send()
            .await
            .map_err(|e| friendly(e, base))?;
        (resp.status(), resp.text().await?)
    } else {
        let mut req = client.post(format!("{base}/chat/completions")).json(&serde_json::json!({
            "model": settings.llm_model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
        }));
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
    if content.trim().is_empty() {
        anyhow::bail!("AI 返回了空内容");
    }
    Ok(strip_think(&content))
}

pub async fn summarize(
    settings: &Settings,
    key: Option<String>,
    segments: &[Segment],
    speakers: &[Speaker],
) -> anyhow::Result<String> {
    if segments.is_empty() {
        anyhow::bail!("转录稿为空，无法总结");
    }
    let mut system = settings.summary_prompt.clone();
    if !speakers.is_empty() {
        system.push_str("\n\n转录稿每行开头是说话人名字（如「我：」「对方：」）；归纳要点和待办时请注明是谁说的、谁负责。");
    }
    chat(settings, key, &system, &format_transcript(segments, speakers)).await
}
