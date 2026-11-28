use crate::audio::{self, TARGET_RATE};
use crate::settings::Settings;
use crate::store::Segment;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// Whisper 在静音/音乐段常见的幻觉输出（训练数据里的字幕署名、片尾语）。
const HALLUCINATIONS: &[&str] = &[
    "字幕", "subtitles by", "amara.org", "请不吝点赞", "請不吝點贊", "订阅", "訂閱", "谢谢观看", "謝謝觀看",
    "感谢观看", "感謝觀看", "明镜与点点", "明鏡與點點", "thank you for watching", "thanks for watching",
    "優優獨播劇場", "优优独播剧场", "yoyo television", "中文字幕", "由 amara",
];

pub fn is_hallucination(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    let core: String = t.chars().filter(|c| c.is_alphanumeric()).collect();
    if core.is_empty() {
        return true; // 只有标点/括号
    }
    // 短句才判定，避免误删正常发言里提到这些词
    t.chars().count() <= 30 && HALLUCINATIONS.iter().any(|h| t.contains(h))
}

/// 缓存已加载的 whisper 模型，避免每次转写都重新加载。
#[derive(Default)]
pub struct WhisperCache(pub Mutex<Option<(String, Arc<WhisperContext>)>>);

/// 一段要转写的音频（16kHz 单声道），offset 是它在整段录音里的起始秒数。
pub struct Piece<'a> {
    pub offset: f64,
    pub samples: &'a [f32],
    pub speaker: Option<String>,
}

pub type Progress = Arc<dyn Fn(i32) + Send + Sync>;

fn piece_secs(p: &Piece) -> f64 {
    p.samples.len() as f64 / TARGET_RATE as f64
}

/// 处理顺序：最长的先转（自动语言时用它检测语言，比短片段可靠），结果最后按时间排序。
fn order(pieces: &[Piece]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..pieces.len()).collect();
    idx.sort_by_key(|&i| std::cmp::Reverse(pieces[i].samples.len()));
    idx
}

pub fn local(
    cache: &WhisperCache,
    model_path: PathBuf,
    model_id: &str,
    settings: &Settings,
    pieces: &[Piece],
    progress: Progress,
) -> anyhow::Result<Vec<Segment>> {
    if !model_path.exists() {
        anyhow::bail!("本地模型「{model_id}」还没下载，请先到「模型」页下载");
    }
    let ctx = {
        let mut guard = cache.0.lock().unwrap();
        match guard.as_ref() {
            Some((id, ctx)) if id == model_id => ctx.clone(),
            _ => {
                let ctx = Arc::new(
                    WhisperContext::new_with_params(&model_path, WhisperContextParameters::default())
                        .map_err(|e| anyhow::anyhow!("加载模型失败：{e}"))?,
                );
                *guard = Some((model_id.to_string(), ctx.clone()));
                ctx
            }
        }
    };
    let mut state = ctx.create_state()?;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8) as i32;
    let total: usize = pieces.iter().map(|p| p.samples.len()).sum::<usize>().max(1);
    let mut done: usize = 0;
    let mut language = settings.language.clone();
    let mut out = vec![];

    for i in order(pieces) {
        let piece = &pieces[i];
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(threads);
        params.set_language(Some(language.as_str()));
        if !settings.initial_prompt.trim().is_empty() {
            params.set_initial_prompt(settings.initial_prompt.trim());
        }
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_suppress_blank(true);
        params.set_no_speech_thold(0.6);
        params.set_no_context(true);
        {
            let (progress, base, len) = (progress.clone(), done, piece.samples.len());
            params.set_progress_callback_safe(move |p: i32| {
                progress(((base as f64 + len as f64 * p as f64 / 100.0) / total as f64 * 100.0) as i32)
            });
        }
        state.full(params, piece.samples)?;
        if language == "auto" {
            if let Some(l) = whisper_rs::get_lang_str(state.full_lang_id_from_state()) {
                language = l.to_string();
            }
        }
        let limit = piece.offset + piece_secs(piece);
        for seg in state.as_iter() {
            let Ok(text) = seg.to_str_lossy() else { continue };
            let text = text.trim().to_string();
            if text.is_empty() || is_hallucination(&text) {
                continue;
            }
            // whisper 时间戳单位是 10ms
            let start = (piece.offset + seg.start_timestamp() as f64 / 100.0).min(limit);
            let end = (piece.offset + seg.end_timestamp() as f64 / 100.0).min(limit).max(start);
            let mut s = Segment::new(start, end, text);
            s.speaker = piece.speaker.clone();
            out.push(s);
        }
        done += piece.samples.len();
        progress((done as f64 / total as f64 * 100.0) as i32);
    }
    out.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    Ok(out)
}

/// OpenAI 兼容的 /audio/transcriptions 接口。长音频按 10 分钟切片（单片约 19MB，低于常见的 25MB 限制）。
pub async fn api(settings: &Settings, key: Option<String>, pieces: &[Piece<'_>], progress: Progress) -> anyhow::Result<Vec<Segment>> {
    let chunk = TARGET_RATE as usize * 600;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()?;
    let url = format!("{}/audio/transcriptions", settings.asr_api_base.trim_end_matches('/'));
    let total: usize = pieces.iter().map(|p| p.samples.len()).sum::<usize>().max(1);
    let mut done = 0usize;
    let mut verbose = true; // 一旦发现不支持 verbose_json，后续请求都用 json
    let mut out = Vec::new();

    for piece in pieces {
        for (ci, part) in piece.samples.chunks(chunk).enumerate() {
            let offset = piece.offset + (ci * chunk) as f64 / TARGET_RATE as f64;
            let part_secs = part.len() as f64 / TARGET_RATE as f64;
            let wav = audio::wav_bytes_16k(part)?;
            let body: serde_json::Value = loop {
                let mut form = reqwest::multipart::Form::new()
                    .part(
                        "file",
                        reqwest::multipart::Part::bytes(wav.clone())
                            .file_name("audio.wav")
                            .mime_str("audio/wav")?,
                    )
                    .text("model", settings.asr_api_model.clone())
                    .text("response_format", if verbose { "verbose_json" } else { "json" });
                if settings.language != "auto" {
                    form = form.text("language", settings.language.clone());
                }
                if !settings.initial_prompt.trim().is_empty() {
                    form = form.text("prompt", settings.initial_prompt.trim().to_string());
                }
                let mut req = client.post(&url).multipart(form);
                if let Some(k) = &key {
                    req = req.bearer_auth(k);
                }
                let resp = req.send().await?;
                let status = resp.status();
                let text = resp.text().await?;
                if status.is_success() {
                    break serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({ "text": text }));
                }
                // 部分模型（如 gpt-4o-transcribe）不支持 verbose_json，退回 json 再试一次。
                if verbose && status.as_u16() == 400 {
                    verbose = false;
                    continue;
                }
                anyhow::bail!("转写接口返回 {status}：{}", text.chars().take(300).collect::<String>());
            };

            let mut push = |start: f64, end: f64, text: String| {
                if !text.is_empty() && !is_hallucination(&text) {
                    let mut s = Segment::new(start, end.max(start), text);
                    s.speaker = piece.speaker.clone();
                    out.push(s);
                }
            };
            match body.get("segments").and_then(|s| s.as_array()) {
                Some(segs) if !segs.is_empty() => {
                    for s in segs {
                        push(
                            offset + s["start"].as_f64().unwrap_or(0.0).min(part_secs),
                            offset + s["end"].as_f64().unwrap_or(0.0).min(part_secs),
                            s["text"].as_str().unwrap_or("").trim().to_string(),
                        );
                    }
                }
                _ => push(offset, offset + part_secs, body["text"].as_str().unwrap_or("").trim().to_string()),
            }
            done += part.len();
            progress((done as f64 / total as f64 * 100.0) as i32);
        }
    }
    out.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::is_hallucination;

    #[test]
    fn filters_common_hallucinations() {
        assert!(is_hallucination("( 字幕:J Chong )"));
        assert!(is_hallucination("请不吝点赞 订阅 转发 打赏支持明镜与点点栏目"));
        assert!(is_hallucination("Thank you for watching!"));
        assert!(is_hallucination("..."));
        assert!(!is_hallucination("大家好，今天我们开会讨论一下下个季度的产品计划"));
        assert!(!is_hallucination("这个视频的字幕需要我们下周之前全部校对完，然后再交给法务部门审核一遍。"));
    }
}
