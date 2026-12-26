use crate::audio::{self, TARGET_RATE};
use crate::settings::{Settings, LEGACY_INITIAL_PROMPT};
use crate::store::Segment;
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult, OfflineSenseVoiceModelConfig};
use std::collections::{HashMap, HashSet};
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

/// 计算两个归一化字符串的字符 bigram Dice 相似度（范围 0.0 ~ 1.0）。
fn char_bigram_dice(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    if ca.len() < 2 || cb.len() < 2 {
        return if !ca.is_empty() && ca == cb { 1.0 } else { 0.0 };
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

/// 从 initial_prompt 中拆解去重后的词表项。
fn split_prompt_terms(prompt: &str) -> Vec<String> {
    let raw = prompt.trim();
    if raw.is_empty() || raw == LEGACY_INITIAL_PROMPT {
        return vec![];
    }
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split([',', '，', '、', '\n', ';', '；', '。']) {
        let t = part.trim();
        if t.chars().count() < 2 {
            continue;
        }
        let key = t.to_lowercase();
        if seen.insert(key) {
            terms.push(t.to_string());
        }
    }
    terms
}

#[cfg(test)]
pub fn is_hallucination(text: &str) -> bool {
    is_hallucination_with_prompt(text, "")
}

/// 判定一段转写文本是否为 Whisper/API 静音幻觉或整段复读 initial_prompt。
/// 不再误杀会议中正常说出的单个专有术语短句（如 "AlphaFold。"、"TensorFlow"、"单细胞测序。"）
/// 或包含普通逗号及多个成员名的正常业务发言。
pub fn is_hallucination_with_prompt(text: &str, prompt: &str) -> bool {
    let t = text.trim().to_lowercase();
    let core = normalize_core(&t);
    if core.is_empty() {
        return true; // 只有标点/括号
    }

    // 拦截 Whisper 在弱音/静音段连续复读词表或整段 prompt 的幻觉行为
    let p_core = normalize_core(prompt);
    if !p_core.is_empty() {
        let terms = split_prompt_terms(prompt);
        let core_chars: Vec<char> = core.chars().collect();
        let core_len = core_chars.len();
        let mut covered = vec![false; core_len];
        let mut matched_count = 0usize;
        let mut seen_matched = HashSet::new();

        for term in &terms {
            let tc = normalize_core(term);
            let tc_chars: Vec<char> = tc.chars().collect();
            let tc_len = tc_chars.len();
            if tc_len < 2 || !seen_matched.insert(tc) {
                continue;
            }
            let mut hit_this_term = false;
            if tc_len <= core_len {
                for start in 0..=(core_len - tc_len) {
                    if core_chars[start..start + tc_len] == tc_chars[..] {
                        hit_this_term = true;
                        for flag in &mut covered[start..start + tc_len] {
                            *flag = true;
                        }
                    }
                }
            }
            if hit_this_term {
                matched_count += 1;
            }
        }

        // 按非重叠匹配区间计算词表真实覆盖率
        let covered_chars = covered.iter().filter(|&&b| b).count();
        // 普通中英文逗号 `,` / `，` 不再作为词表复读充分条件，仅顿号/分号等纯列表分隔符才算
        let has_pure_list_sep = text.contains(['、', '；', ';']);
        // 含疑问语气词或问号的短句（如「张三，李四呢？」「AlphaFold，PyTorch呢？」）为正常业务提问，绝不按列表复读误杀（P1-R8）
        let trimmed_text = text.trim();
        let core_ends_question = trimmed_text
            .trim_end_matches(|c: char| matches!(c, '？' | '?' | '。' | '.' | '！' | '!'))
            .ends_with(['呢', '吗']);
        let is_question_utterance = trimmed_text.contains(['？', '?']) || core_ends_question;

        // 规则 1：单句命中 >= 2 个不同词表项，且非疑问句，且非重叠词表覆盖率 >= 75%（纯列表分隔形态也需覆盖率 >= 65%）
        if !is_question_utterance
            && matched_count >= 2
            && (covered_chars * 100 >= core_len * 75
                || (has_pure_list_sep && covered_chars * 100 >= core_len * 65))
        {
            return true;
        }
        // 规则 2：prompt 包含 >= 2 个词表项且总长足够，输出整段与 prompt 高度相似
        if !is_question_utterance && terms.len() >= 2 && p_core.chars().count() >= 8 && core_len >= 6 {
            let dice = char_bigram_dice(&core, &p_core);
            if dice >= 0.75 {
                return true;
            }
        }
        // 规则 3：仅针对多词/带标点分句的长句型提示词；任意无分隔符的单项专有词表（含长中文机构名、TensorFlow 等）均豁免（P1-R8）
        if terms.len() == 1 && p_core.chars().count() >= 14 && core_len >= 12 {
            let single = terms[0].trim();
            let has_internal_sentence_sep = single.split_whitespace().count() >= 3
                || prompt.contains([',', '，', '、', ';', '；', '。', '\n']);
            if has_internal_sentence_sep {
                let dice = char_bigram_dice(&core, &p_core);
                if dice >= 0.85 {
                    return true;
                }
            }
        }
    }

    // 短句才判定内置幻觉词（中文按 30 字以内，英文/混合按有效词长折算），避免误删正常长发言里偶然提到的词
    let cjk = t.chars().filter(|&c| ('\u{4e00}'..='\u{9fff}').contains(&c)).count();
    let short_enough = if cjk > 0 { t.chars().count() <= 30 } else { t.chars().count() <= 64 };
    short_enough && HALLUCINATIONS.iter().any(|h| t.contains(h))
}

/// 拆分驼峰英文词以便匹配 SenseVoice 常产生的空格分词形式（例如 `AlphaFold` -> `alpha fold`）。
fn split_camel_parts(term: &str) -> Option<String> {
    if !term.is_ascii() || !term.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let chars: Vec<char> = term.chars().collect();
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_ascii_uppercase() && chars[i - 1].is_ascii_lowercase() {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.len() >= 2 && parts.len() <= 3 {
        Some(parts.join(" "))
    } else {
        None
    }
}

/// 在保持英文单词边界安全的前提下，执行 ASCII 大小写无关的精确词表替换（不误伤单词内部子串，如 `mail` 中的 `ai`）。
fn replace_ascii_term_ci(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || !needle.is_ascii() {
        return input.to_string();
    }
    let needle_lc: Vec<u8> = needle.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let nlen = needle_lc.len();
    let bytes = input.as_bytes();
    if bytes.len() < nlen {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if i + nlen <= bytes.len()
            && bytes[i..i + nlen]
                .iter()
                .zip(needle_lc.iter())
                .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            // 边界检查：确保匹配起止均落在 UTF-8 字符边界上，且左右不紧贴其他 ASCII 字母或数字
            let left_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let right_ok = i + nlen == bytes.len() || !bytes[i + nlen].is_ascii_alphanumeric();
            if left_ok && right_ok && input.is_char_boundary(i) && input.is_char_boundary(i + nlen) {
                out.push_str(replacement);
                i += nlen;
                continue;
            }
        }
        // 前进一个完整 UTF-8 字符
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 轻量词表后处理（面向 SenseVoice 等不支持原生 initial_prompt 的引擎）：
/// 对项目术语与成员名执行英文大小写规范化、驼峰空格合并与精确匹配纠偏，不影响任何时间戳。
pub fn apply_glossary_postprocess(text: &str, prompt: &str) -> String {
    if text.trim().is_empty() {
        return text.to_string();
    }
    let mut terms = split_prompt_terms(prompt);
    if terms.is_empty() {
        return text.to_string();
    }
    // 长词优先，防止短词先替换破坏长专有词
    terms.sort_by_key(|t| std::cmp::Reverse(t.chars().count()));

    let mut out = text.to_string();
    for term in terms {
        // 仅对包含 ASCII 字母的术语/英文名/缩写执行大小写与空格规范化
        if term.chars().any(|c| c.is_ascii_alphabetic()) {
            if term.is_ascii() {
                if let Some(spaced) = split_camel_parts(&term) {
                    out = replace_ascii_term_ci(&out, &spaced, &term);
                }
                out = replace_ascii_term_ci(&out, &term, &term);
            } else {
                // 中英混合术语（如 "Qwen3模型"、"A中"）：严格使用 to_ascii_lowercase() 保持 UTF-8 字节布局完全一致，
                // 并对全部偏移执行 is_char_boundary 与 .get() 防御，彻底杜绝非 ASCII 大小写变长字符（如 İ/ẞ）触发切片崩溃。
                let t_lc = term.to_ascii_lowercase();
                let o_lc = out.to_ascii_lowercase();
                if !t_lc.is_empty() && o_lc.contains(&t_lc) && !out.contains(&term) {
                    let t_bytes = t_lc.as_bytes();
                    let o_bytes = out.as_bytes();
                    let first_is_ascii_alnum = t_bytes.first().is_some_and(|b| b.is_ascii_alphanumeric());
                    let last_is_ascii_alnum = t_bytes.last().is_some_and(|b| b.is_ascii_alphanumeric());

                    let mut rebuilt = String::with_capacity(out.len());
                    let mut cursor = 0usize;
                    let mut search_from = 0usize;
                    let mut ok = true;

                    while search_from < o_lc.len() {
                        let Some(tail_lc) = o_lc.get(search_from..) else {
                            ok = false;
                            break;
                        };
                        let Some(rel_pos) = tail_lc.find(&t_lc) else {
                            break;
                        };
                        let abs = search_from + rel_pos;
                        let end = abs + t_lc.len();

                        if !out.is_char_boundary(cursor) || !out.is_char_boundary(abs) || !out.is_char_boundary(end) {
                            ok = false;
                            break;
                        }

                        // 若术语首尾为 ASCII 字母数字，确保不误伤紧邻的英文单词内部子串
                        let left_ok = !first_is_ascii_alnum
                            || abs == 0
                            || !o_bytes[abs - 1].is_ascii_alphanumeric();
                        let right_ok = !last_is_ascii_alnum
                            || end == o_bytes.len()
                            || !o_bytes[end].is_ascii_alphanumeric();

                        if left_ok && right_ok {
                            if let Some(prefix) = out.get(cursor..abs) {
                                rebuilt.push_str(prefix);
                                rebuilt.push_str(&term);
                                cursor = end;
                                search_from = end;
                            } else {
                                ok = false;
                                break;
                            }
                        } else if let Some(ch) = o_lc.get(abs..).and_then(|s| s.chars().next()) {
                            search_from = abs + ch.len_utf8();
                        } else {
                            ok = false;
                            break;
                        }
                    }

                    if ok {
                        if let Some(rest) = out.get(cursor..) {
                            rebuilt.push_str(rest);
                            out = rebuilt;
                        }
                    }
                }
            }
        }
    }
    out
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
            let text = apply_glossary_postprocess(&text, &prompt);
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

/// SenseVoice 分句：彻底移除 initial_prompt 复读拦截（仅保留内置字幕尾语过滤），
/// 并应用轻量词表后处理规范化专有术语大小写，完整保留原始时间戳。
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
        // SenseVoice 不接收 initial_prompt，仅传空 prompt 做内置尾语过滤，绝不误杀词表术语
        if !t.is_empty() && !is_hallucination_with_prompt(&t, "") {
            let normalized = apply_glossary_postprocess(&t, prompt);
            let start = s0.clamp(offset, limit);
            let end = s1.clamp(start, limit);
            let mut seg = Segment::new(start, end, normalized);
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
    let is_sense_voice_api = settings.asr_api_model.to_lowercase().contains("sensevoice");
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

        let filter_prompt = if is_sense_voice_api { "" } else { prompt.as_str() };
        let mut push = |start: f64, end: f64, speaker: Option<String>, text: String| {
            if !text.is_empty() && !is_hallucination_with_prompt(&text, filter_prompt) {
                let normalized = apply_glossary_postprocess(&text, &prompt);
                let mut s = Segment::new(start, end.max(start), normalized);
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
    use super::{apply_glossary_postprocess, is_hallucination, is_hallucination_with_prompt};

    #[test]
    fn filters_common_hallucinations_without_killing_glossary_terms() {
        assert!(is_hallucination("( 字幕:J Chong )"));
        assert!(is_hallucination("请不吝点赞 订阅 转发 打赏支持明镜与点点栏目"));
        assert!(is_hallucination("Thank you for watching!"));
        assert!(is_hallucination("MING PAO CANADA // MING PAO TORONTO"));
        assert!(is_hallucination("使用简体中文。"));
        assert!(is_hallucination("..."));

        // 连续复读整段 prompt 或多个词表项应当拦截
        assert!(is_hallucination_with_prompt(
            "讨论项目进度、技术方案与日常安排。",
            "会议纪要，讨论项目进度、技术方案与日常安排。"
        ));
        assert!(is_hallucination_with_prompt(
            "AlphaFold、PyTorch、单细胞测序",
            "AlphaFold、PyTorch、单细胞测序、张老师"
        ));

        // 单个专有术语短句绝不能被误杀！
        let glossary_prompt = "AlphaFold、PyTorch、单细胞测序、SenseVoice、张老师";
        assert!(!is_hallucination_with_prompt("AlphaFold。", glossary_prompt));
        assert!(!is_hallucination_with_prompt("PyTorch", glossary_prompt));
        assert!(!is_hallucination_with_prompt("单细胞测序。", glossary_prompt));
        assert!(!is_hallucination_with_prompt("SenseVoice", glossary_prompt));

        // 回归测试（P1-11）：含普通逗号与多成员名的正常业务发言绝不能被误杀，单项英文术语如 TensorFlow 亦不被规则 3 误杀
        assert!(!is_hallucination_with_prompt(
            "张三负责整理本周实验数据，李四下周三之前提交最终报告。",
            "张三、李四"
        ));
        assert!(!is_hallucination_with_prompt("TensorFlow", "TensorFlow"));
        assert!(!is_hallucination_with_prompt("TensorFlow。", "TensorFlow"));
        // 含顿号的正常长发言（词表覆盖率低）也不应被误杀
        assert!(!is_hallucination_with_prompt(
            "张三、李四明天上午一起参加架构评审并提交测试报告。",
            "张三、李四"
        ));
        // 回归测试（P1-R8）：带疑问语气词的高覆盖率业务短句、以及无分隔符的长中文单项专有名词均不被误杀
        assert!(!is_hallucination_with_prompt("张三，李四呢？", "张三、李四"));
        assert!(!is_hallucination_with_prompt("AlphaFold，PyTorch呢？", "AlphaFold、PyTorch"));
        assert!(!is_hallucination_with_prompt("张三，李四来了吗", "张三、李四"));
        assert!(!is_hallucination_with_prompt(
            "中华人民共和国国家发展和改革委员会",
            "中华人民共和国国家发展和改革委员会"
        ));

        assert!(!is_hallucination("大家好，今天我们开会讨论一下下个季度的产品计划"));
        assert!(!is_hallucination("这个视频的字幕需要我们下周之前全部校对完，然后再交给法务部门审核一遍。"));
    }

    #[test]
    fn glossary_postprocess_normalizes_case_and_camel_without_false_matches() {
        let prompt = "AlphaFold、PyTorch、SenseVoice、AI、MCP";
        assert_eq!(
            apply_glossary_postprocess("我们用 alphafold 和 py torch 跑了实验", prompt),
            "我们用 AlphaFold 和 PyTorch 跑了实验"
        );
        assert_eq!(
            apply_glossary_postprocess("请发送 mail 确认 mcp 接入 ai 能力", prompt),
            "请发送 mail 确认 MCP 接入 AI 能力"
        );
        assert_eq!(
            apply_glossary_postprocess("sense voice 效果不错", prompt),
            "SenseVoice 效果不错"
        );
    }

    #[test]
    fn glossary_postprocess_mixed_unicode_case_expansion_never_panics() {
        // 回归测试（P0-3）：Codex 反例 İa中ẞ 配词表 A中，UTF-8 大小写字节长度变化绝不可触发切片 panic
        assert_eq!(apply_glossary_postprocess("İa中ẞ", "A中"), "İA中ẞ");
        assert_eq!(apply_glossary_postprocess("我们部署了 qwen3模型 来做总结", "Qwen3模型"), "我们部署了 Qwen3模型 来做总结");
    }
}
