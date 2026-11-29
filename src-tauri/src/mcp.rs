//! 内置 MCP (Model Context Protocol) stdio 服务端。
//! 启动方式：`tingji --mcp`（可选 `--data-dir <PATH>` 或环境变量 `TINGJI_DATA_DIR`）。
//! 使用标准 JSON-RPC 2.0 over stdio，零外部运行时依赖，供 Claude / Cursor / Claude Code / Antigravity 等直接读取会议记录。

use crate::settings;
use crate::store::{self, Transcript};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

const APP_IDENTIFIER: &str = "dev.tingji.app";

/// 解析与 Tauri `app_data_dir()` 完全一致的数据目录路径（无需初始化 GUI 环境）。
pub fn resolve_data_dir(custom: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    if let Some(p) = custom {
        return Ok(p);
    }
    if let Ok(env_dir) = std::env::var("TINGJI_DATA_DIR") {
        if !env_dir.trim().is_empty() {
            return Ok(PathBuf::from(env_dir));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").map_err(|_| anyhow::anyhow!("无法读取 HOME 环境变量"))?;
        return Ok(PathBuf::from(home).join("Library/Application Support").join(APP_IDENTIFIER));
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var("APPDATA").map_err(|_| anyhow::anyhow!("无法读取 APPDATA 环境变量"))?;
        return Ok(PathBuf::from(appdata).join(APP_IDENTIFIER));
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.trim().is_empty() {
                return Ok(PathBuf::from(xdg).join(APP_IDENTIFIER));
            }
        }
        let home = std::env::var("HOME").map_err(|_| anyhow::anyhow!("无法读取 HOME 环境变量"))?;
        Ok(PathBuf::from(home).join(".local/share").join(APP_IDENTIFIER))
    }
}

/// 生成供用户在设置页一键复制的標準 mcpServers JSON 配置。
pub fn client_config_json() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "/Applications/听记.app/Contents/MacOS/tingji".into());
    serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "tingji": {
                "command": exe,
                "args": ["--mcp"]
            }
        }
    }))
    .unwrap_or_default()
}

/// 生成供 Claude Code 一键注册的 CLI 命令。
pub fn claude_code_cmd() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "/Applications/听记.app/Contents/MacOS/tingji".into());
    format!("claude mcp add --scope user tingji -- \"{exe}\" --mcp")
}

fn find_transcript(base: &PathBuf, id_or_prefix: &str) -> anyhow::Result<Transcript> {
    let q = id_or_prefix.trim();
    if q.is_empty() {
        anyhow::bail!("参数 id 不能为空");
    }
    if let Ok(t) = store::load(base, q) {
        return Ok(t);
    }
    let matches: Vec<Transcript> = store::list(base)
        .into_iter()
        .filter(|t| t.id.starts_with(q))
        .collect();
    match matches.len() {
        0 => anyhow::bail!("未找到 ID 为「{q}」的会议记录"),
        1 => Ok(matches.into_iter().next().unwrap()),
        n => anyhow::bail!("ID 前缀「{q}」匹配到了 {n} 条记录，请传入完整 ID"),
    }
}

fn fmt_mmss(sec: f64) -> String {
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

fn speaker_label(t: &Transcript, spk_id: &Option<String>) -> String {
    spk_id
        .as_ref()
        .and_then(|id| t.speakers.iter().find(|s| &s.id == id))
        .map(|s| format!("{}：", s.name))
        .unwrap_or_default()
}

fn tools_schema() -> Value {
    json!({
        "tools": [
            {
                "name": "list_transcripts",
                "description": "按时间倒序列出「听记」中的会议与录音记录（返回 ID、标题、创建时间、时长、状态、说话人列表及纪要预览）。适合先了解有哪些录音。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "limit": {
                            "type": "integer",
                            "description": "最多返回条数，默认 20，最大 100",
                            "default": 20
                        },
                        "query": {
                            "type": "string",
                            "description": "可选过滤词（匹配标题或总结纪要）"
                        }
                    }
                }
            },
            {
                "name": "search_transcripts",
                "description": "按关键词跨所有会议全文搜索标题、AI 纪要与逐字稿原话，返回命中的会议、说话人及 [MM:SS] 时间戳原话片段。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "搜索关键词（多个词可用空格分隔）"
                        },
                        "limit": {
                            "type": "integer",
                            "description": "最多返回命中片段数，默认 20，最大 50",
                            "default": 20
                        }
                    },
                    "required": ["query"]
                }
            },
            {
                "name": "get_transcript",
                "description": "获取指定会议记录的完整信息，包含元信息、Markdown 会议纪要与带时间戳和说话人的完整逐字稿。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "description": "会议记录 ID（支持完整 UUID 或唯一前缀）"
                        },
                        "include_segments": {
                            "type": "boolean",
                            "description": "是否包含完整逐字稿（默认 true；若只需读取纪要可传 false）",
                            "default": true
                        }
                    },
                    "required": ["id"]
                }
            },
            {
                "name": "save_summary",
                "description": "将整理好的 Markdown 会议纪要写回「听记」指定记录中（可选同时更新会议标题）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "description": "会议记录 ID"
                        },
                        "summary": {
                            "type": "string",
                            "description": "Markdown 格式的会议纪要正文"
                        },
                        "title": {
                            "type": "string",
                            "description": "可选：顺便重命名该会议的标题"
                        }
                    },
                    "required": ["id", "summary"]
                }
            },
            {
                "name": "rename_transcript",
                "description": "修改「听记」中指定会议记录的标题。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "description": "会议记录 ID"
                        },
                        "title": {
                            "type": "string",
                            "description": "新标题"
                        }
                    },
                    "required": ["id", "title"]
                }
            }
        ]
    })
}

fn call_tool(base: &PathBuf, name: &str, args: &Value) -> anyhow::Result<String> {
    match name {
        "list_transcripts" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 100) as usize;
            let q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let items: Vec<Transcript> = store::list(base)
                .into_iter()
                .filter(|t| {
                    if q.is_empty() {
                        return true;
                    }
                    t.title.to_lowercase().contains(&q)
                        || t.summary.as_deref().unwrap_or("").to_lowercase().contains(&q)
                })
                .take(limit)
                .collect();

            if items.is_empty() {
                return Ok("当前没有匹配的录音或会议记录。".into());
            }
            let mut out = format!("共返回 {} 条记录：\n\n", items.len());
            for t in items {
                let spks: Vec<&str> = t.speakers.iter().map(|s| s.name.as_str()).collect();
                let spk_str = if spks.is_empty() { String::new() } else { format!(" · 说话人：{}", spks.join("、")) };
                out.push_str(&format!(
                    "- **{}** (`id`: `{}`)\n  时间：{} · 时长：{} · 状态：{} · 段落数：{}{}\n",
                    t.title,
                    t.id,
                    t.created_at,
                    fmt_mmss(t.duration),
                    t.status,
                    t.segments.len(),
                    spk_str
                ));
                if let Some(sum) = &t.summary {
                    let preview: String = sum
                        .lines()
                        .map(|l| l.trim())
                        .filter(|l| !l.is_empty() && !l.starts_with('#'))
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(120)
                        .collect();
                    if !preview.is_empty() {
                        out.push_str(&format!("  纪要预览：{preview}…\n"));
                    }
                }
            }
            Ok(out)
        }

        "search_transcripts" => {
            let raw_q = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if raw_q.is_empty() {
                anyhow::bail!("搜索词 query 不能为空");
            }
            let terms: Vec<String> = raw_q.split_whitespace().map(|s| s.to_lowercase()).collect();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 50) as usize;
            let all = store::list(base);
            let mut hits = Vec::new();

            'outer: for t in &all {
                let title_lc = t.title.to_lowercase();
                let sum_lc = t.summary.as_deref().unwrap_or("").to_lowercase();
                if terms.iter().all(|k| title_lc.contains(k) || sum_lc.contains(k)) {
                    let snippet: String = t.summary.as_deref().unwrap_or("").chars().take(160).collect();
                    hits.push(format!(
                        "- **{}** (`{}` · {}) [命中标题/纪要]\n  {}",
                        t.title, t.id, t.created_at, snippet.replace('\n', " ")
                    ));
                    if hits.len() >= limit {
                        break 'outer;
                    }
                }
                for (idx, seg) in t.segments.iter().enumerate() {
                    let text_lc = seg.text.to_lowercase();
                    if terms.iter().all(|k| text_lc.contains(k)) {
                        let prev = idx.checked_sub(1).and_then(|i| t.segments.get(i));
                        let next = t.segments.get(idx + 1);
                        let mut ctx = String::new();
                        if let Some(p) = prev {
                            ctx.push_str(&format!("  [{}] {}{}\n", fmt_mmss(p.start), speaker_label(t, &p.speaker), p.text));
                        }
                        ctx.push_str(&format!("  ▶ [{}] {}{}\n", fmt_mmss(seg.start), speaker_label(t, &seg.speaker), seg.text));
                        if let Some(n) = next {
                            ctx.push_str(&format!("  [{}] {}{}\n", fmt_mmss(n.start), speaker_label(t, &n.speaker), n.text));
                        }
                        hits.push(format!("- **{}** (`{}` · {})\n{}", t.title, t.id, t.created_at, ctx.trim_end()));
                        if hits.len() >= limit {
                            break 'outer;
                        }
                    }
                }
            }

            if hits.is_empty() {
                Ok(format!("未找到包含「{raw_q}」的会议或对话内容。"))
            } else {
                Ok(format!("搜索「{raw_q}」共命中 {} 处：\n\n{}", hits.len(), hits.join("\n\n")))
            }
        }

        "get_transcript" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let include_segments = args.get("include_segments").and_then(|v| v.as_bool()).unwrap_or(true);
            let t = find_transcript(base, id)?;
            Ok(store::format_markdown(&t, include_segments))
        }

        "save_summary" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("缺少参数 summary"))?;
            let mut t = find_transcript(base, id)?;
            if let Some(title) = args.get("title").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                t.title = title.to_string();
            }
            t.summary = Some(summary.trim().to_string());
            save_with_export(base, &t)?;
            Ok(format!("已将会议纪要保存到「{}」（`{}`）。", t.title, t.id))
        }

        "rename_transcript" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("新标题 title 不能为空"))?;
            let mut t = find_transcript(base, id)?;
            t.title = title.to_string();
            save_with_export(base, &t)?;
            Ok(format!("已重命名为「{}」（`{}`）。", t.title, t.id))
        }

        other => anyhow::bail!("未知的工具：{other}"),
    }
}

fn save_with_export(base: &PathBuf, t: &Transcript) -> anyhow::Result<()> {
    store::save(base, t)?;
    let s = settings::load(base);
    store::sync_export_markdown(&s.export_dir, t);
    Ok(())
}

fn handle_request(base: &PathBuf, req: &Value) -> Option<Value> {
    let id = req.get("id").cloned();
    // Notification（无 id）不回包
    let id = id?;
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let ok = |result: Value| json!({ "jsonrpc": "2.0", "id": id.clone(), "result": result });
    let err = |code: i32, msg: String| {
        json!({
            "jsonrpc": "2.0",
            "id": id.clone(),
            "error": { "code": code, "message": msg }
        })
    };

    Some(match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            let negotiated = match client_ver {
                "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                _ => "2024-11-05",
            };
            ok(json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "tingji",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "听记（Tingji）本地会议录音与转写库。可调用 list_transcripts 查看最近会议，search_transcripts 搜索某句话，get_transcript 读取完整纪要与逐字稿，或用 save_summary 写回整理后的纪要。"
            }))
        }

        "ping" => ok(json!({})),

        "tools/list" => ok(tools_schema()),

        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match call_tool(base, name, &args) {
                Ok(text) => ok(json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": false
                })),
                Err(e) => ok(json!({
                    "content": [{ "type": "text", "text": format!("错误：{e}") }],
                    "isError": true
                })),
            }
        }

        "resources/list" => {
            let resources: Vec<Value> = store::list(base)
                .into_iter()
                .filter(|t| t.status == "done")
                .take(30)
                .map(|t| {
                    json!({
                        "uri": format!("tingji://transcript/{}", t.id),
                        "name": t.title,
                        "description": format!("{} · {}", t.created_at, fmt_mmss(t.duration)),
                        "mimeType": "text/markdown"
                    })
                })
                .collect();
            ok(json!({ "resources": resources }))
        }

        "resources/templates/list" => ok(json!({
            "resourceTemplates": [{
                "uriTemplate": "tingji://transcript/{id}",
                "name": "听记会议记录",
                "description": "根据会议 ID 读取 Markdown 格式的纪要与逐字稿",
                "mimeType": "text/markdown"
            }]
        })),

        "resources/read" => {
            let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            let tid = uri.strip_prefix("tingji://transcript/").unwrap_or(uri);
            match find_transcript(base, tid) {
                Ok(t) => ok(json!({
                    "contents": [{
                        "uri": format!("tingji://transcript/{}", t.id),
                        "mimeType": "text/markdown",
                        "text": store::format_markdown(&t, true)
                    }]
                })),
                Err(e) => err(-32602, e.to_string()),
            }
        }

        "prompts/list" => ok(json!({ "prompts": [] })),

        _ => err(-32601, format!("Method not found: {method}")),
    })
}

enum Framing {
    Line,
    ContentLength,
}

fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<(Value, Framing)>> {
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None); // EOF
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:").or_else(|| trimmed.strip_prefix("content-length:")) {
            let len: usize = rest
                .trim()
                .parse()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            // 读完剩余头部直到空行
            loop {
                let mut hdr = String::new();
                if reader.read_line(&mut hdr)? == 0 || hdr.trim().is_empty() {
                    break;
                }
            }
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf)?;
            let val: Value = serde_json::from_slice(&buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            return Ok(Some((val, Framing::ContentLength)));
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        return Ok(Some((val, Framing::Line)));
    }
}

fn write_message<W: Write>(writer: &mut W, msg: &Value, framing: Framing) -> io::Result<()> {
    let payload = serde_json::to_string(msg)?;
    match framing {
        Framing::Line => {
            writer.write_all(payload.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        Framing::ContentLength => {
            write!(writer, "Content-Length: {}\r\n\r\n{}", payload.len(), payload)?;
        }
    }
    writer.flush()
}

/// 运行阻塞式 stdio MCP 循环，直到标准输入关闭。
pub fn serve(data_dir: Option<PathBuf>) -> anyhow::Result<()> {
    let base = resolve_data_dir(data_dir)?;
    std::fs::create_dir_all(&base)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    while let Some((req, framing)) = read_message(&mut reader)? {
        if let Some(resp) = handle_request(&base, &req) {
            write_message(&mut writer, &resp, framing)?;
        }
    }
    Ok(())
}

/// 检查进程启动参数：若传入 `--mcp` 或子命令 `mcp`，直接以 MCP 模式运行并返回 `true`。
pub fn try_run_from_args<I: IntoIterator<Item = String>>(args: I) -> bool {
    let list: Vec<String> = args.into_iter().collect();
    let is_mcp = list.iter().skip(1).any(|a| a == "--mcp" || a == "mcp");
    if !is_mcp {
        return false;
    }
    let mut custom_dir: Option<PathBuf> = None;
    let mut it = list.iter().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--data-dir" {
            if let Some(v) = it.next() {
                custom_dir = Some(PathBuf::from(v));
            }
        } else if let Some(v) = arg.strip_prefix("--data-dir=") {
            custom_dir = Some(PathBuf::from(v));
        }
    }
    if let Err(e) = serve(custom_dir) {
        eprintln!("tingji mcp error: {e}");
        std::process::exit(1);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_lifecycle_and_tools_work() {
        let tmp = std::env::temp_dir().join(format!("tingji-mcp-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let mut t = Transcript {
            id: "12345678-aaaa-bbbb-cccc-000000000001".into(),
            title: "产品评审会".into(),
            created_at: "2026-11-28T22:00:00+08:00".into(),
            source: "recording".into(),
            audio_path: String::new(),
            duration: 125.0,
            status: "done".into(),
            error: None,
            engine: "本地 · sense-voice-small".into(),
            segments: vec![
                store::Segment { start: 3.0, end: 8.0, text: "今天我们确定加入 MCP 协议支持。".into(), speaker: Some("me".into()) },
            ],
            summary: None,
            tracks: vec![],
            speakers: vec![store::Speaker { id: "me".into(), name: "我".into() }],
        };
        store::save(&tmp, &t).unwrap();

        // 1. initialize
        let init = handle_request(&tmp, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}})).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "tingji");

        // 2. notification returns None
        assert!(handle_request(&tmp, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());

        // 3. search_transcripts
        let search = handle_request(&tmp, &json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"search_transcripts","arguments":{"query":"MCP"}}
        })).unwrap();
        let text = search["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("产品评审会") && text.contains("确定加入 MCP 协议支持"));

        // 4. save_summary & get_transcript
        let _ = handle_request(&tmp, &json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"save_summary","arguments":{"id":"12345678","summary":"## 结论\n- 支持内置 MCP"}}
        })).unwrap();
        t = store::load(&tmp, &t.id).unwrap();
        assert_eq!(t.summary.as_deref(), Some("## 结论\n- 支持内置 MCP"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
