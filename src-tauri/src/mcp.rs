//! 内置 MCP (Model Context Protocol) stdio 服务端。
//! 启动方式：`tingji --mcp`（可选 `--data-dir <PATH>` 或环境变量 `TINGJI_DATA_DIR`）。
//! 使用标准 JSON-RPC 2.0 over stdio，零外部运行时依赖，供 Claude / Cursor / Claude Code / Antigravity 等直接读取会议记录。

use crate::project;
use crate::settings;
use crate::store::{self, Transcript};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

const APP_IDENTIFIER: &str = "dev.tingji.app";
/// 单条 MCP 报文体与单行 JSON 硬上限（16 MiB），防止畸形或超长无换行输入导致 OOM/abort。
const MAX_CONTENT_LENGTH: usize = 16 * 1024 * 1024;
/// Content-Length 模式下 HTTP 风格头部累计上限（64 KiB），同样严格受限防 OOM。
const MAX_HEADER_BYTES: usize = 64 * 1024;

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

/// 生成供用户在设置页一键复制的标准 mcpServers JSON 配置。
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

/// 安全查找会议记录（先校验 ID 白名单再直接读盘，杜绝路径穿越）。
fn find_transcript(base: &PathBuf, id_or_prefix: &str) -> anyhow::Result<Transcript> {
    let q = id_or_prefix.trim();
    if q.is_empty() {
        anyhow::bail!("参数 id 不能为空");
    }
    if store::validate_id(q).is_ok() {
        if let Ok(t) = store::load(base, q) {
            return Ok(t);
        }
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
                        },
                        "project_id": {
                            "type": "string",
                            "description": "可选：只列出指定项目下的会议（支持项目 ID、前缀或名称）"
                        }
                    }
                }
            },
            {
                "name": "list_projects",
                "description": "列出「听记」中的所有项目空间，包含项目简介、会议数量、待办进度与关键决策数。",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            },
            {
                "name": "get_project_overview",
                "description": "获取指定项目的完整工作流全景（Markdown 格式），包含项目背景、常驻成员、专有词表、滚动总览、待办清单、决策日志与历次会议时间线。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "description": "项目 ID（支持完整 UUID、唯一前缀或项目名称）"
                        }
                    },
                    "required": ["id"]
                }
            },
            {
                "name": "search_transcripts",
                "description": "按关键词跨会议（可限定项目）全文搜索标题、AI 纪要与逐字稿原话，返回命中的会议、说话人及 [MM:SS] 时间戳原话片段。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "搜索关键词（多个词可用空格分隔）"
                        },
                        "project_id": {
                            "type": "string",
                            "description": "可选：限定只搜索指定项目下的会议（支持项目 ID、前缀或名称）"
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
                "description": "获取指定会议记录的完整信息，包含元信息、所属项目、Markdown 会议纪要与带时间戳和说话人的完整逐字稿。",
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
                            "description": "Markdown 格式的会议纪要正文（不可为空）"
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
            let project_filter = args
                .get("project_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let target_pid = match project_filter {
                Some(pf) => Some(project::find_by_id_or_prefix(base, pf)?.id),
                None => None,
            };
            let projects_map: std::collections::HashMap<String, String> = project::list(base)
                .into_iter()
                .map(|p| (p.id, p.name))
                .collect();
            let items: Vec<Transcript> = store::list(base)
                .into_iter()
                .filter(|t| {
                    if let Some(ref pid) = target_pid {
                        if t.project_id.as_deref() != Some(pid.as_str()) {
                            return false;
                        }
                    }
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
                let proj_str = t
                    .project_id
                    .as_ref()
                    .and_then(|pid| projects_map.get(pid))
                    .map(|n| format!(" · 项目：{n}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- **{}** (`id`: `{}`)\n  时间：{} · 时长：{} · 状态：{} · 段落数：{}{}{}\n",
                    t.title,
                    t.id,
                    t.created_at,
                    fmt_mmss(t.duration),
                    t.status,
                    t.segments.len(),
                    proj_str,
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

        "list_projects" => {
            let projects = project::list(base);
            if projects.is_empty() {
                return Ok("当前还没有创建项目。".into());
            }
            let all_ts = store::list_meta(base);
            let mut out = format!("共 {} 个项目：\n\n", projects.len());
            for p in projects {
                let m_count = all_ts
                    .iter()
                    .filter(|t| t.project_id.as_deref() == Some(p.id.as_str()))
                    .count();
                let todo = p.tasks.iter().filter(|t| t.status != "done").count();
                let done = p.tasks.iter().filter(|t| t.status == "done").count();
                let archived_tag = if p.archived { " [已归档]" } else { "" };
                out.push_str(&format!(
                    "- **{}**{} (`id`: `{}`)\n  会议：{} 场 · 待办：{} 进行中 / {} 已完成 · 决策：{} 条\n",
                    p.name,
                    archived_tag,
                    p.id,
                    m_count,
                    todo,
                    done,
                    p.decisions.len()
                ));
                if !p.description.trim().is_empty() {
                    let desc: String = p.description.trim().chars().take(120).collect();
                    out.push_str(&format!("  简介：{desc}\n"));
                }
            }
            Ok(out)
        }

        "get_project_overview" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let p = project::find_by_id_or_prefix(base, id)?;
            let ts: Vec<store::TranscriptMeta> = store::list_meta(base)
                .into_iter()
                .filter(|t| t.project_id.as_deref() == Some(p.id.as_str()))
                .collect();
            Ok(project::format_project_markdown_with_meta(&p, &ts))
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
            let project_filter = args
                .get("project_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let target_pid = match project_filter {
                Some(pf) => Some(project::find_by_id_or_prefix(base, pf)?.id),
                None => None,
            };

            let terms: Vec<String> = raw_q.split_whitespace().map(|s| s.to_lowercase()).collect();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 50) as usize;
            let all: Vec<Transcript> = store::list(base)
                .into_iter()
                .filter(|t| {
                    target_pid
                        .as_deref()
                        .is_none_or(|pid| t.project_id.as_deref() == Some(pid))
                })
                .collect();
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
            let proj_name = t
                .project_id
                .as_deref()
                .and_then(|pid| project::load(base, pid).ok())
                .map(|p| p.name);
            Ok(store::format_markdown_with_project(&t, proj_name.as_deref(), include_segments))
        }

        "save_summary" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("参数 summary 不能为空"))?
                .to_string();
            let new_title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let resolved_id = find_transcript(base, id)?.id;
            // 在跨进程文件锁内重读最新记录并仅打字段补丁，防止覆盖桌面端同时修改的归属/逐字稿/台账状态（P1-10）
            let (updated, ()) = store::update_transcript_locked(base, &resolved_id, |latest| {
                if let Some(ref title) = new_title {
                    latest.title = title.clone();
                    latest.title_rev = latest.title_rev.saturating_add(1);
                }
                latest.summary = Some(summary.clone());
                latest.summary_rev = latest.summary_rev.saturating_add(1);
                Ok(())
            })?;
            sync_export_after_save(base, &updated)?;
            Ok(format!("已将会议纪要保存到「{}」（`{}`）。", updated.title, updated.id))
        }

        "rename_transcript" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("新标题 title 不能为空"))?
                .to_string();
            let resolved_id = find_transcript(base, id)?.id;
            let (updated, ()) = store::update_transcript_locked(base, &resolved_id, |latest| {
                latest.title = title.clone();
                latest.title_rev = latest.title_rev.saturating_add(1);
                Ok(())
            })?;
            sync_export_after_save(base, &updated)?;
            Ok(format!("已重命名为「{}」（`{}`）。", updated.title, updated.id))
        }

        other => anyhow::bail!("未知的工具：{other}"),
    }
}

/// 同步自动导出目录（若归属项目仅只读刷新项目总览 Markdown，绝不无锁覆写 project.json）。
fn sync_export_after_save(base: &PathBuf, t: &Transcript) -> anyhow::Result<()> {
    let s = settings::load(base);
    if s.export_dir.trim().is_empty() {
        return Ok(());
    }
    if let Some(pid) = t.project_id.as_deref() {
        if let Ok(p) = project::load(base, pid) {
            let sub = project::export_subdir_name_unique(base, &p);
            let _ = store::sync_export_markdown_in_subdir(&s.export_dir, Some(&sub), Some(&p.name), t);
            let metas: Vec<store::TranscriptMeta> = store::list_meta(base)
                .into_iter()
                .filter(|m| m.project_id.as_deref() == Some(pid))
                .collect();
            let _ = project::sync_project_overview_markdown_readonly(&s.export_dir, &sub, &p, &metas);
            return Ok(());
        }
    }
    let _ = store::sync_export_markdown(&s.export_dir, t);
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
                "instructions": "听记（Tingji）本地会议录音、项目工作流与转写库。可调用 list_projects 查看所有项目空间，get_project_overview 读取项目滚动总览/待办/决策全景，list_transcripts 按项目或关键词查看会议，search_transcripts（支持 project_id 过滤）跨会议搜索原话，get_transcript 读取完整纪要与逐字稿，或用 save_summary / rename_transcript 写回整理结果。也支持直接读取资源 tingji://transcript/{id} 与 tingji://project/{id}。"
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
            let mut resources: Vec<Value> = project::list(base)
                .into_iter()
                .take(20)
                .map(|p| {
                    json!({
                        "uri": format!("tingji://project/{}", p.id),
                        "name": format!("项目：{}", p.name),
                        "description": format!("待办 {} · 决策 {}", p.tasks.len(), p.decisions.len()),
                        "mimeType": "text/markdown"
                    })
                })
                .collect();
            resources.extend(
                store::list(base)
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
                    }),
            );
            ok(json!({ "resources": resources }))
        }

        "resources/templates/list" => ok(json!({
            "resourceTemplates": [
                {
                    "uriTemplate": "tingji://transcript/{id}",
                    "name": "听记会议记录",
                    "description": "根据会议 ID 读取 Markdown 格式的纪要与逐字稿",
                    "mimeType": "text/markdown"
                },
                {
                    "uriTemplate": "tingji://project/{id}",
                    "name": "听记项目全景",
                    "description": "根据项目 ID 或名称读取 Markdown 格式的项目总览、待办与决策日志",
                    "mimeType": "text/markdown"
                }
            ]
        })),

        "resources/read" => {
            let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(pid) = uri.strip_prefix("tingji://project/") {
                match project::find_by_id_or_prefix(base, pid) {
                    Ok(p) => {
                        let metas: Vec<store::TranscriptMeta> = store::list_meta(base)
                            .into_iter()
                            .filter(|t| t.project_id.as_deref() == Some(p.id.as_str()))
                            .collect();
                        ok(json!({
                            "contents": [{
                                "uri": format!("tingji://project/{}", p.id),
                                "mimeType": "text/markdown",
                                "text": project::format_project_markdown_with_meta(&p, &metas)
                            }]
                        }))
                    }
                    Err(e) => err(-32602, e.to_string()),
                }
            } else {
                let tid = uri.strip_prefix("tingji://transcript/").unwrap_or(uri);
                match find_transcript(base, tid) {
                    Ok(t) => {
                        let proj_name = t
                            .project_id
                            .as_deref()
                            .and_then(|pid| project::load(base, pid).ok())
                            .map(|p| p.name);
                        ok(json!({
                            "contents": [{
                                "uri": format!("tingji://transcript/{}", t.id),
                                "mimeType": "text/markdown",
                                "text": store::format_markdown_with_project(&t, proj_name.as_deref(), true)
                            }]
                        }))
                    }
                    Err(e) => err(-32602, e.to_string()),
                }
            }
        }

        "prompts/list" => ok(json!({ "prompts": [] })),

        _ => err(-32601, format!("Method not found: {method}")),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    Line,
    ContentLength,
}

enum ReadOutcome {
    Message(Value, Framing),
    ParseError(String, Framing),
    Eof,
}

/// 有界行读取：严格限制单行读取字节数不超过 `max_bytes`，
/// 防止客户端发送超长单行 JSON 或无换行连续流导致内存耗尽（P2-2）。
fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("输入单行长度超出上限（> {max_bytes} 字节）"),
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let avail_len = available.len();
        if buf.len().saturating_add(avail_len) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("输入单行长度超出上限（> {max_bytes} 字节）"),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(avail_len);
    }
    String::from_utf8(buf).map(Some).map_err(|e| {
        io::Error::new(io::ErrorKind::InvalidData, format!("输入包含非法 UTF-8 字节序列：{e}"))
    })
}

/// 读取一条 JSON-RPC 报文（带显式首行/头部总量/正文上限）：
/// - 首行、后续全部头部累计与单行 JSON 均使用有界行读取，杜绝无换行流 OOM；
/// - 完整大小写无关解析 `Content-Length` 头并限制 ≤ 16MB；
/// - 单条非法 JSON 返回 `ParseError`，由主循环回复 `-32700` 后继续服务。
fn read_message<R: BufRead>(reader: &mut R) -> io::Result<ReadOutcome> {
    read_message_with_limits(reader, MAX_CONTENT_LENGTH, MAX_HEADER_BYTES)
}

fn read_message_with_limits<R: BufRead>(
    reader: &mut R,
    max_content_len: usize,
    max_header_bytes: usize,
) -> io::Result<ReadOutcome> {
    loop {
        let Some(line) = read_bounded_line(reader, max_content_len)? else {
            return Ok(ReadOutcome::Eof);
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest_lc) = lower.strip_prefix("content-length:") {
            let mut header_bytes = line.len();
            if header_bytes > max_header_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("请求头累计长度超出上限（> {max_header_bytes} 字节）"),
                ));
            }
            let len: usize = match rest_lc.trim().parse() {
                Ok(v) => v,
                Err(e) => {
                    return Ok(ReadOutcome::ParseError(
                        format!("无效的 Content-Length: {e}"),
                        Framing::ContentLength,
                    ));
                }
            };
            // 有界读取剩余头部直到空行
            loop {
                let remain = max_header_bytes.saturating_sub(header_bytes);
                if remain == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("请求头累计长度超出上限（> {max_header_bytes} 字节）"),
                    ));
                }
                match read_bounded_line(reader, remain)? {
                    None => break,
                    Some(hdr) => {
                        header_bytes = header_bytes.saturating_add(hdr.len());
                        if hdr.trim().is_empty() {
                            break;
                        }
                    }
                }
            }
            if len > max_content_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Content-Length 超出上限（{len} > {max_content_len}）"),
                ));
            }
            let mut buf = vec![0u8; len];
            if let Err(e) = reader.read_exact(&mut buf) {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    return Ok(ReadOutcome::Eof);
                }
                return Err(e);
            }
            return match serde_json::from_slice::<Value>(&buf) {
                Ok(val) => Ok(ReadOutcome::Message(val, Framing::ContentLength)),
                Err(e) => Ok(ReadOutcome::ParseError(
                    format!("JSON 解析失败: {e}"),
                    Framing::ContentLength,
                )),
            };
        }
        return match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => Ok(ReadOutcome::Message(val, Framing::Line)),
            Err(e) => Ok(ReadOutcome::ParseError(format!("JSON 解析失败: {e}"), Framing::Line)),
        };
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

fn serve_io<R: BufRead, W: Write>(base: &PathBuf, reader: &mut R, writer: &mut W) -> io::Result<()> {
    loop {
        match read_message(reader)? {
            ReadOutcome::Eof => break,
            ReadOutcome::ParseError(msg, framing) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": msg }
                });
                write_message(writer, &err_resp, framing)?;
            }
            ReadOutcome::Message(req, framing) => {
                if let Some(resp) = handle_request(base, &req) {
                    write_message(writer, &resp, framing)?;
                }
            }
        }
    }
    Ok(())
}

/// 运行阻塞式 stdio MCP 循环，直到标准输入关闭。
pub fn serve(data_dir: Option<PathBuf>) -> anyhow::Result<()> {
    let base = resolve_data_dir(data_dir)?;
    std::fs::create_dir_all(&base)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    serve_io(&base, &mut reader, &mut writer)?;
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
    fn mcp_lifecycle_projects_resources_and_security_work() {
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
            project_id: None,
            workflow_status: String::new(),
            workflow_error: None,
            progress_note: None,
            title_rev: 0,
            summary_rev: 0,
        };
        store::save(&tmp, &t).unwrap();

        let proj = project::new_project("听记工作流".into(), None, Some("升级为项目闭环".into()));
        project::save(&tmp, &proj).unwrap();
        t.project_id = Some(proj.id.clone());
        store::save(&tmp, &t).unwrap();

        // 1. initialize 包含项目能力说明
        let init = handle_request(&tmp, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}})).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "tingji");
        assert!(init["result"]["instructions"].as_str().unwrap().contains("list_projects"));

        // 2. search_transcripts 支持 project_id 过滤
        let search = handle_request(&tmp, &json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"search_transcripts","arguments":{"query":"MCP","project_id":"听记工作流"}}
        })).unwrap();
        let text = search["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("产品评审会") && text.contains("确定加入 MCP 协议支持"));

        // 3. resources/read 支持携带项目名与 tingji://project/{id}
        let read_t = handle_request(&tmp, &json!({
            "jsonrpc":"2.0","id":3,"method":"resources/read",
            "params":{"uri": format!("tingji://transcript/{}", t.id)}
        })).unwrap();
        assert!(read_t["result"]["contents"][0]["text"].as_str().unwrap().contains("项目：听记工作流"));

        let read_p = handle_request(&tmp, &json!({
            "jsonrpc":"2.0","id":4,"method":"resources/read",
            "params":{"uri": format!("tingji://project/{}", proj.id)}
        })).unwrap();
        assert!(read_p["result"]["contents"][0]["text"].as_str().unwrap().contains("升级为项目闭环"));

        // 4. save_summary 拒绝空白 summary
        let bad_sum = handle_request(&tmp, &json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{"name":"save_summary","arguments":{"id":"12345678","summary":"   "}}
        })).unwrap();
        assert_eq!(bad_sum["result"]["isError"], true);

        // 5. 路径穿越被拒绝
        let trav = handle_request(&tmp, &json!({
            "jsonrpc":"2.0","id":6,"method":"tools/call",
            "params":{"name":"get_transcript","arguments":{"id":"../settings"}}
        })).unwrap();
        assert_eq!(trav["result"]["isError"], true);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_framing_handles_parse_error_case_insensitive_header_and_size_limit() {
        let tmp = std::env::temp_dir().join(format!("tingji-mcp-frame-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        // 1. 混合大小写头 + 非法 JSON 应返回 -32700 且不中断后续 ping 请求
        let bad_line = "{bad json}\n";
        let good_ping = r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#;
        let framed_ping = format!("CONTENT-LENGTH: {}\r\n\r\n{}", good_ping.len(), good_ping);
        let input = format!("{bad_line}{framed_ping}");
        let mut cursor = io::Cursor::new(input.as_bytes());
        let mut out = Vec::new();
        serve_io(&tmp, &mut cursor, &mut out).unwrap();
        let out_str = String::from_utf8(out).unwrap();
        assert!(out_str.contains("-32700"));
        assert!(out_str.contains("\"id\":9"));

        // 2. 超大 Content-Length（> 16MB）必须被直接拒绝而不分配内存
        let huge = format!("Content-Length: {}\r\n\r\n", MAX_CONTENT_LENGTH + 1);
        let mut huge_cursor = io::Cursor::new(huge.as_bytes());
        assert!(read_message(&mut huge_cursor).is_err());

        // 3. 回归测试（P2-2）：超长单行 JSON 与超长无换行头部均被有界行读取直接拒绝
        let over_limit_line = format!("{{\"jsonrpc\":\"2.0\",\"data\":\"{}\"}}\n", "a".repeat(256));
        let mut bounded_cursor = io::Cursor::new(over_limit_line.as_bytes());
        assert!(read_message_with_limits(&mut bounded_cursor, 128, 64).is_err());

        let huge_no_nl = vec![b'x'; MAX_CONTENT_LENGTH + 64];
        let mut no_nl_cursor = io::Cursor::new(huge_no_nl);
        assert!(read_message(&mut no_nl_cursor).is_err());

        let huge_headers = format!(
            "Content-Length: 2\r\nX-Pad: {}\r\n\r\n{{}}",
            "h".repeat(128)
        );
        let mut hdr_cursor = io::Cursor::new(huge_headers.as_bytes());
        assert!(read_message_with_limits(&mut hdr_cursor, 1024, 64).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_cross_process_patch_preserves_concurrent_desktop_fields() {
        // 回归测试（P1-10）：MCP save_summary / rename_transcript 在跨进程锁内只打字段补丁，不覆盖其他字段
        let tmp = std::env::temp_dir().join(format!("tingji-mcp-patch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let id = "11111111-2222-3333-4444-555555555555";
        let t = Transcript {
            id: id.into(),
            title: "初始标题".into(),
            created_at: "2026-12-26T10:00:00+08:00".into(),
            source: "recording".into(),
            audio_path: String::new(),
            duration: 30.0,
            status: "done".into(),
            error: None,
            engine: "local".into(),
            segments: vec![store::Segment::new(0.0, 3.0, "第一句原话".into())],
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
        store::save(&tmp, &t).unwrap();

        // 模拟桌面端持有跨进程锁正在修改 project_id 与 segments，MCP 线程并发调用 save_summary
        let lock = store::acquire_file_lock(&tmp, &format!("transcript_{id}"), std::time::Duration::from_secs(5)).unwrap();
        let tmp_mcp = tmp.clone();
        let handle = std::thread::spawn(move || {
            handle_request(
                &tmp_mcp,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 10,
                    "method": "tools/call",
                    "params": {
                        "name": "save_summary",
                        "arguments": { "id": id, "summary": "## 纪要\nMCP 写入的纪要" }
                    }
                }),
            )
            .unwrap()
        });

        // 桌面端在锁内完成归属与逐字稿修改并落盘，随后释放锁
        std::thread::sleep(std::time::Duration::from_millis(60));
        let mut desktop_t = store::load(&tmp, id).unwrap();
        desktop_t.project_id = Some("proj-desktop-001".into());
        desktop_t.segments[0].text = "桌面端刚校对好的原话".into();
        desktop_t.workflow_status = "synced".into();
        store::save(&tmp, &desktop_t).unwrap();
        drop(lock);

        let resp = handle.join().unwrap();
        assert_eq!(resp["result"]["isError"], false);

        // 最终结果同时保留桌面端修改的 project_id/segments/workflow_status 与 MCP 写入的 summary
        let final_t = store::load(&tmp, id).unwrap();
        assert_eq!(final_t.project_id.as_deref(), Some("proj-desktop-001"));
        assert_eq!(final_t.segments[0].text, "桌面端刚校对好的原话");
        assert_eq!(final_t.workflow_status, "synced");
        assert_eq!(final_t.summary.as_deref(), Some("## 纪要\nMCP 写入的纪要"));
        assert_eq!(final_t.summary_rev, 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
