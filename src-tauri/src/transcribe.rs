use crate::audio::{self, TARGET_RATE};
use crate::settings::{Settings, LEGACY_INITIAL_PROMPT};
use crate::store::Segment;
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult, OfflineSenseVoiceModelConfig};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// Whisper 在静音/音乐/低信噪比段常见的幻觉输出（训练数据里的字幕署名、片尾语、电视台台标）。
const HALLUCINATIONS: &[&str] = &[
    "字幕", "subtitles by", "amara.org", "请不吝点赞", "請不吝點贊", "订阅", "訂閱", "谢谢观看", "謝謝觀看",
    "感谢观看", "感謝觀看", "感谢您的收看", "感謝您的收看", "感谢收看", "明镜与点点", "明鏡與點點",
    "thank you for watching", "thanks for watching", "優優獨播劇場", "优优独播剧场", "yoyo television",
    "中文字幕", "由 amara", "ming pao", "明報", "明报", "使用简体中文", "以下是普通话的句子",
];

fn normalize_core(s: &str) -> String {
    s.trim().to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

#[cfg(test)]
pub fn is_hallucination(text: &str) -> bool {
    is_hallucination_with_prompt(text, "")
}

pub fn is_hallucination_with_prompt(text: &str, prompt: &str) -> bool {
    let t = text.trim().to_lowercase();
    let core = normalize_core(&t);
    if core.is_empty() {
        return true; // 只有标点/括号
    }
    // 拦截 Whisper 在弱音/静音段直接复读 initial_prompt（整句或后半句）的行为
    let p_core = normalize_core(prompt);
    if !p_core.is_empty() && core.chars().count() >= 4 && core.chars().count() <= p_core.chars().count() && p_core.contains(&core) {
        return true;
    }
    // 短句才判定内置幻觉词（中文按 30 字以内，英文/混合按有效词长折算），避免误删正常长发言里偶然提到的词
    let cjk = t.chars().filter(|&c| ('\u{4e00}'..='\u{9fff}').contains(&c)).count();
    let short_enough = if cjk > 0 { t.chars().count() <= 30 } else { t.chars().count() <= 64 };
    short_enough && HALLUCINATIONS.iter().any(|h| t.contains(h))
}

/// 清理旧版默认祈使句提示词，避免 Whisper 在键盘声或环境噪音上将其当作前文续写复读。
fn effective_prompt(settings: &Settings) -> String {
    let raw = settings.initial_prompt.trim();
    if raw == LEGACY_INITIAL_PROMPT {
        return String::new();
    }
    raw.to_string()
}

/// 缓存已加载的 whisper 模型，避免每次转写都重新加载。
#[derive(Default)]
pub struct WhisperCache(pub Mutex<Option<(String, Arc<WhisperContext>)>>);

/// 缓存已加载的 SenseVoice 识别器（按语言配置缓存）。
#[derive(Default)]
pub struct SenseVoiceCache(pub Mutex<Option<(String, Arc<OfflineRecognizer>)>>);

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
    if pieces.is_empty() {
        progress(100);
        return Ok(vec![]);
    }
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
    let prompt = effective_prompt(settings);
    let mut out = vec![];

    for i in order(pieces) {
        let piece = &pieces[i];
        let mut params = FullParams::new(SamplingStrategy::BeamSearch { beam_size: 5, patience: 1.0 });
        params.set_n_threads(threads);
        params.set_language(Some(language.as_str()));
        if !prompt.is_empty() {
            params.set_initial_prompt(&prompt);
        }
        params.set_temperature(0.0);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_suppress_blank(true);
        params.set_no_speech_thold(0.65);
        params.set_entropy_thold(2.4);
        params.set_logprob_thold(-1.0);
        params.set_no_context(true);
        {
            let (progress, base, len) = (progress.clone(), done, piece.samples.len());
            params.set_progress_callback_safe(move |p: i32| {
                progress(((base as f64 + len as f64 * p as f64 / 100.0) / total as f64 * 100.0) as i32)
            });
        }
        state.full(params, piece.samples)?;
        // 仅在足够长的片段（>= 5 秒）上锁定自动检测出的语言，防止短噪声片误判传染全局
        if language == "auto" && piece_secs(piece) >= 5.0 {
            if let Some(l) = whisper_rs::get_lang_str(state.full_lang_id_from_state()) {
                language = l.to_string();
            }
        }
        let limit = piece.offset + piece_secs(piece);
        for seg in state.as_iter() {
            // 跳过高无语音概率的静音幻觉段
            if seg.no_speech_probability() > 0.8 {
                continue;
            }
            let Ok(text) = seg.to_str_lossy() else { continue };
            let text = text.trim().to_string();
            if text.is_empty() || is_hallucination_with_prompt(&text, &prompt) {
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
    out.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out)
}

fn sense_voice_lang(lang: &str) -> &'static str {
    match lang {
        "zh" => "zh",
        "en" => "en",
        "ja" => "ja",
        "ko" => "ko",
        "yue" => "yue",
        _ => "auto",
    }
}

fn split_sense_voice_segments(
    offset: f64,
    limit: f64,
    speaker: &Option<String>,
    res: OfflineRecognizerResult,
    prompt: &str,
) -> Vec<Segment> {
    let mut out = Vec::new();
    let push_seg = |out: &mut Vec<Segment>, s0: f64, s1: f64, text: String| {
        let t = text.trim().to_string();
        if !t.is_empty() && !is_hallucination_with_prompt(&t, prompt) {
            let start = s0.clamp(offset, limit);
            let end = s1.clamp(start, limit);
            let mut seg = Segment::new(start, end, t);
            seg.speaker = speaker.clone();
            out.push(seg);
        }
    };

    if let Some(ts) = res.timestamps.as_ref().filter(|ts| ts.len() == res.tokens.len() && !ts.is_empty()) {
        let mut buf = String::new();
        let mut seg_start: Option<f64> = None;
        let mut last_t = 0.0f64;
        for (tok, &t_rel) in res.tokens.iter().zip(ts.iter()) {
            let t_sec = t_rel as f64;
            // 若两个词之间间隔超过 1.2s 且已有一定字数，先断句
            if let Some(s0) = seg_start {
                if t_sec - last_t > 1.2 && buf.chars().count() >= 4 {
                    push_seg(&mut out, offset + s0, offset + last_t + 0.18, std::mem::take(&mut buf));
                    seg_start = None;
                }
            }
            if seg_start.is_none() && !tok.trim().is_empty() {
                seg_start = Some((t_sec - 0.06).max(0.0));
            }
            buf.push_str(tok);
            last_t = t_sec;

            let is_end_punct = tok.contains(['。', '！', '？', '!', '?', '；', ';', '\n']);
            let is_long_comma = buf.chars().count() >= 28 && tok.contains(['，', ',']);
            if is_end_punct || is_long_comma {
                if let Some(s0) = seg_start.take() {
                    push_seg(&mut out, offset + s0, offset + last_t + 0.15, std::mem::take(&mut buf));
                }
            }
        }
        if !buf.trim().is_empty() {
            let s0 = seg_start.unwrap_or(0.0);
            push_seg(&mut out, offset + s0, (offset + last_t + 0.2).min(limit), buf);
        }
        if !out.is_empty() {
            return out;
        }
    }

    push_seg(&mut out, offset, limit, res.text);
    out
}

/// 使用本地 SenseVoice Small（ONNX int8）进行离线语音识别。
pub fn sense_voice(
    cache: &SenseVoiceCache,
    model_path: PathBuf,
    tokens_path: PathBuf,
    settings: &Settings,
    pieces: &[Piece],
    progress: Progress,
) -> anyhow::Result<Vec<Segment>> {
    if pieces.is_empty() {
        progress(100);
        return Ok(vec![]);
    }
    if !model_path.exists() || !tokens_path.exists() {
        anyhow::bail!("本地模型「SenseVoice Small」还没下载，请先到「模型」页下载");
    }
    let lang = sense_voice_lang(&settings.language);
    let cache_key = format!("{}:{lang}", model_path.display());
    let recognizer = {
        let mut guard = cache.0.lock().unwrap();
        match guard.as_ref() {
            Some((k, r)) if k == &cache_key => r.clone(),
            _ => {
                let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(6) as i32;
                let mut config = OfflineRecognizerConfig::default();
                config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
                    model: Some(model_path.to_string_lossy().to_string()),
                    language: Some(lang.into()),
                    use_itn: true,
                };
                config.model_config.tokens = Some(tokens_path.to_string_lossy().to_string());
                config.model_config.num_threads = threads;
                let rec = Arc::new(
                    OfflineRecognizer::create(&config)
                        .ok_or_else(|| anyhow::anyhow!("加载 SenseVoice 模型失败，请到「模型」页重新下载"))?,
                );
                *guard = Some((cache_key, rec.clone()));
                rec
            }
        }
    };

    let total: usize = pieces.iter().map(|p| p.samples.len()).sum::<usize>().max(1);
    let mut done = 0usize;
    let prompt = effective_prompt(settings);
    let mut out = Vec::new();

    for piece in pieces {
        if !piece.samples.is_empty() {
            let stream = recognizer.create_stream();
            stream.accept_waveform(TARGET_RATE as i32, piece.samples);
            recognizer.decode(&stream);
            if let Some(res) = stream.get_result() {
                let limit = piece.offset + piece_secs(piece);
                out.extend(split_sense_voice_segments(piece.offset, limit, &piece.speaker, res, &prompt));
            }
        }
        done += piece.samples.len();
        progress((done as f64 / total as f64 * 100.0) as i32);
    }
    out.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out)
}

struct PackedSpan {
    packed_start: f64,
    packed_end: f64,
    orig_offset: f64,
    speaker: Option<String>,
}

struct PackedBatch {
    samples: Vec<f32>,
    spans: Vec<PackedSpan>,
}

/// 将多段语音切片紧凑打包（段间留 0.35s 静音间隔，每包最长约 8 分钟 < 25MB），
/// 既剔除了长静音以防云端 Whisper 抑制或复读，又避免几十次零碎 HTTP 请求丢失上下文。
fn pack_for_api(pieces: &[Piece<'_>]) -> Vec<PackedBatch> {
    const MAX_BATCH_SAMPLES: usize = TARGET_RATE as usize * 480; // 8 分钟 ≈ 15.3 MB WAV
    const GAP_SAMPLES: usize = (TARGET_RATE as usize * 35) / 100; // 0.35s 静音分隔
    let mut batches: Vec<PackedBatch> = Vec::new();
    let mut cur_samples: Vec<f32> = Vec::new();
    let mut cur_spans: Vec<PackedSpan> = Vec::new();

    for p in pieces {
        if p.samples.is_empty() {
            continue;
        }
        // 单段本身超过 8 分钟时按 8 分钟拆片
        for (ci, part) in p.samples.chunks(MAX_BATCH_SAMPLES).enumerate() {
            let part_orig_offset = p.offset + (ci * MAX_BATCH_SAMPLES) as f64 / TARGET_RATE as f64;
            if !cur_samples.is_empty() && cur_samples.len() + GAP_SAMPLES + part.len() > MAX_BATCH_SAMPLES {
                batches.push(PackedBatch {
                    samples: std::mem::take(&mut cur_samples),
                    spans: std::mem::take(&mut cur_spans),
                });
            }
            if !cur_samples.is_empty() {
                cur_samples.resize(cur_samples.len() + GAP_SAMPLES, 0.0);
            }
            let packed_start = cur_samples.len() as f64 / TARGET_RATE as f64;
            cur_samples.extend_from_slice(part);
            let packed_end = cur_samples.len() as f64 / TARGET_RATE as f64;
            cur_spans.push(PackedSpan {
                packed_start,
                packed_end,
                orig_offset: part_orig_offset,
                speaker: p.speaker.clone(),
            });
        }
    }
    if !cur_samples.is_empty() {
        batches.push(PackedBatch { samples: cur_samples, spans: cur_spans });
    }
    batches
}

fn map_packed_segment(spans: &[PackedSpan], s0: f64, s1: f64) -> (f64, f64, Option<String>) {
    let (q0, q1) = if s1 > s0 { (s0, s1) } else { (s0 - 0.05, s0 + 0.05) };
    // 找重叠最大的原始切片；无重叠时找中心点最近的切片
    let best = spans
        .iter()
        .max_by(|a, b| {
            let oa = (a.packed_end.min(q1) - a.packed_start.max(q0)).max(0.0);
            let ob = (b.packed_end.min(q1) - b.packed_start.max(q0)).max(0.0);
            oa.partial_cmp(&ob).unwrap_or(std::cmp::Ordering::Equal)
        })
        .filter(|sp| (sp.packed_end.min(q1) - sp.packed_start.max(q0)) > 0.0)
        .or_else(|| {
            let mid = (q0 + q1) * 0.5;
            spans.iter().min_by(|a, b| {
                let da = (a.packed_start - mid).abs().min((a.packed_end - mid).abs());
                let db = (b.packed_start - mid).abs().min((b.packed_end - mid).abs());
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
        });

    match best {
        Some(sp) => {
            let dur = sp.packed_end - sp.packed_start;
            let rel0 = (s0 - sp.packed_start).clamp(0.0, dur);
            let rel1 = (s1 - sp.packed_start).clamp(rel0, dur);
            (sp.orig_offset + rel0, sp.orig_offset + rel1, sp.speaker.clone())
        }
        None => (s0, s1.max(s0), None),
    }
}

/// OpenAI 兼容的 /audio/transcriptions 接口。
pub async fn api(settings: &Settings, key: Option<String>, pieces: &[Piece<'_>], progress: Progress) -> anyhow::Result<Vec<Segment>> {
    let batches = pack_for_api(pieces);
    if batches.is_empty() {
        progress(100);
        return Ok(vec![]);
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()?;
    let url = format!("{}/audio/transcriptions", settings.asr_api_base.trim_end_matches('/'));
    let total: usize = batches.iter().map(|b| b.samples.len()).sum::<usize>().max(1);
    let mut done = 0usize;
    let mut verbose = true; // 一旦发现不支持 verbose_json，后续请求都用 json
    let prompt = effective_prompt(settings);
    let mut out = Vec::new();

    for batch in &batches {
        let wav = audio::wav_bytes_16k(&batch.samples)?;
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
            if !prompt.is_empty() {
                form = form.text("prompt", prompt.clone());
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
            // 部分模型（如 gpt-4o-transcribe / SenseVoiceSmall）不支持 verbose_json，退回 json 再试一次。
            if verbose && status.as_u16() == 400 {
                verbose = false;
                continue;
            }
            anyhow::bail!("转写接口返回 {status}：{}", text.chars().take(300).collect::<String>());
        };

        let mut push = |start: f64, end: f64, speaker: Option<String>, text: String| {
            if !text.is_empty() && !is_hallucination_with_prompt(&text, &prompt) {
                let mut s = Segment::new(start, end.max(start), text);
                s.speaker = speaker;
                out.push(s);
            }
        };

        match body.get("segments").and_then(|s| s.as_array()) {
            Some(segs) if !segs.is_empty() => {
                for s in segs {
                    if s.get("no_speech_prob").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.85 {
                        continue;
                    }
                    let ps = s["start"].as_f64().unwrap_or(0.0);
                    let pe = s["end"].as_f64().unwrap_or(ps);
                    let (orig_s, orig_e, spk) = map_packed_segment(&batch.spans, ps, pe);
                    push(orig_s, orig_e, spk, s["text"].as_str().unwrap_or("").trim().to_string());
                }
            }
            _ => {
                // 接口只返回整段 text（如 SenseVoiceSmall / gpt-4o-transcribe）
                let full_text = body["text"].as_str().unwrap_or("").trim().to_string();
                let first = batch.spans.first();
                let last = batch.spans.last();
                if let (Some(f), Some(l)) = (first, last) {
                    let end = l.orig_offset + (l.packed_end - l.packed_start);
                    let spk = (batch.spans.len() == 1).then(|| f.speaker.clone()).flatten();
                    push(f.orig_offset, end, spk, full_text);
                }
            }
        }
        done += batch.samples.len();
        progress((done as f64 / total as f64 * 100.0) as i32);
    }
    out.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{is_hallucination, is_hallucination_with_prompt};

    #[test]
    fn filters_common_hallucinations() {
        assert!(is_hallucination("( 字幕:J Chong )"));
        assert!(is_hallucination("请不吝点赞 订阅 转发 打赏支持明镜与点点栏目"));
        assert!(is_hallucination("Thank you for watching!"));
        assert!(is_hallucination("MING PAO CANADA // MING PAO TORONTO"));
        assert!(is_hallucination("使用简体中文。"));
        assert!(is_hallucination("..."));
        assert!(is_hallucination_with_prompt(
            "讨论项目进度、技术方案与日常安排。",
            "会议纪要，讨论项目进度、技术方案与日常安排。"
        ));
        assert!(!is_hallucination("大家好，今天我们开会讨论一下下个季度的产品计划"));
        assert!(!is_hallucination("这个视频的字幕需要我们下周之前全部校对完，然后再交给法务部门审核一遍。"));
    }
}
