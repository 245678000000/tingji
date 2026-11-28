//! 说话人区分。
//!
//! - 两路录音（麦克风 + 系统声音）：按两路音量逐帧判断「我 / 对方」，并估计扬声器回声的增益，
//!   避免对方声音从扬声器漏进麦克风时被误判成「我」。装了说话人模型时，再在系统声音轨上
//!   做聚类，把「对方」细分成多人。
//! - 单路录音 / 导入文件：装了说话人模型时，直接对整段音频聚类，得到「说话人 1、2…」。
//!
//! 得到每个人的发言时段后，再逐段送去转写（见 lib.rs）。这样说话人归属不依赖转写时间戳的精度，
//! 两路录音时「我」的话从麦克风轨转写、「对方」的话从系统声音轨转写，双方同时说话也互不干扰。
use crate::store::{Segment, Speaker};
use sherpa_onnx::{
    FastClusteringConfig, OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig,
    OfflineSpeakerSegmentationModelConfig, OfflineSpeakerSegmentationPyannoteModelConfig,
    SpeakerEmbeddingExtractorConfig,
};
use std::path::Path;

pub const SAMPLE_RATE: usize = 16_000;
/// 能量分析帧长：50ms
const FRAME: usize = SAMPLE_RATE / 20;

/// 转写一个发言时段时用哪条音轨
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    Mixed,
    Mic,
    System,
}

/// 一段时间内的说话人
#[derive(Debug, Clone)]
pub struct Turn {
    pub start: f64,
    pub end: f64,
    pub speaker: String,
    pub source: Source,
}

// ---------------- 模型聚类（sherpa-onnx） ----------------

pub struct Models<'a> {
    pub segmentation: &'a Path,
    pub embedding: &'a Path,
}

/// 返回 (开始秒, 结束秒, 说话人编号)，按时间排序。
pub fn cluster(models: &Models, samples: &[f32], num_speakers: i32) -> anyhow::Result<Vec<(f64, f64, i32)>> {
    if samples.len() < SAMPLE_RATE {
        return Ok(vec![]);
    }
    let threads = std::thread::available_parallelism().map(|n| n.get().min(4) as i32).unwrap_or(2);
    let config = OfflineSpeakerDiarizationConfig {
        segmentation: OfflineSpeakerSegmentationModelConfig {
            pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                model: Some(models.segmentation.to_string_lossy().to_string()),
                ..Default::default()
            },
            num_threads: threads,
            ..Default::default()
        },
        embedding: SpeakerEmbeddingExtractorConfig {
            model: Some(models.embedding.to_string_lossy().to_string()),
            num_threads: threads,
            ..Default::default()
        },
        clustering: FastClusteringConfig {
            num_clusters: if num_speakers > 0 { num_speakers } else { -1 },
            threshold: 0.5,
            ..Default::default()
        },
        min_duration_on: 0.3,
        min_duration_off: 0.5,
    };
    let sd = OfflineSpeakerDiarization::create(&config)
        .ok_or_else(|| anyhow::anyhow!("加载说话人模型失败，请到「模型」页重新下载"))?;
    if sd.sample_rate() as usize != SAMPLE_RATE {
        anyhow::bail!("说话人模型采样率不匹配：{}", sd.sample_rate());
    }
    let result = sd.process(samples).ok_or_else(|| anyhow::anyhow!("说话人区分失败"))?;
    Ok(result
        .sort_by_start_time()
        .into_iter()
        .map(|s| (s.start as f64, s.end as f64, s.speaker))
        .collect())
}

// ---------------- 两路能量判断 ----------------

fn frame_rms(x: &[f32]) -> Vec<f32> {
    x.chunks(FRAME)
        .map(|c| (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt())
        .collect()
}

fn percentile(v: &[f32], p: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[((s.len() - 1) as f32 * p) as usize]
}

/// 每帧的判断
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Who {
    Silent,
    Me,
    Other,
    Both,
}

pub fn dual_frames(mic: &[f32], sys: &[f32]) -> Vec<Who> {
    let m = frame_rms(mic);
    let s = frame_rms(sys);
    let n = m.len().max(s.len());
    let get = |v: &Vec<f32>, i: usize| v.get(i).copied().unwrap_or(0.0);

    // 系统声音是干净的数字信号，固定阈值即可；麦克风有底噪，按底噪自适应。
    let sys_thr = 0.008f32;
    let mic_floor = percentile(&m, 0.2);
    let mic_thr = (mic_floor * 3.0).max(0.01);

    // 估计回声增益：对方说话、而麦克风只有回声时，mic ≈ gain × sys。取较低分位数，
    // 避免把「双方同时说话」的帧算进去。戴耳机时增益接近 0。
    let ratios: Vec<f32> = (0..n)
        .filter(|&i| get(&s, i) > sys_thr * 2.0)
        .map(|i| get(&m, i) / get(&s, i))
        .collect();
    let echo_gain = if ratios.len() >= 10 { percentile(&ratios, 0.3) } else { 0.0 };

    (0..n)
        .map(|i| {
            let (mv, sv) = (get(&m, i), get(&s, i));
            let other = sv > sys_thr;
            // 麦克风比「回声预期」明显更大才算我在说话
            let me = mv > mic_thr && mv > echo_gain * sv * 2.5;
            match (me, other) {
                (true, true) => Who::Both,
                (true, false) => Who::Me,
                (false, true) => Who::Other,
                _ => Who::Silent,
            }
        })
        .collect()
}

/// 把逐帧判断合并成「我 / 对方」时间段（Both 帧两边都算）。
pub fn dual_turns(frames: &[Who]) -> Vec<Turn> {
    let mut turns: Vec<Turn> = vec![];
    let secs = |i: usize| i as f64 * FRAME as f64 / SAMPLE_RATE as f64;
    for (who, label) in [(Who::Me, "me"), (Who::Other, "other")] {
        let mut start: Option<usize> = None;
        for (i, f) in frames.iter().chain(std::iter::once(&Who::Silent)).enumerate() {
            let on = *f == who || *f == Who::Both;
            match (on, start) {
                (true, None) => start = Some(i),
                (false, Some(s0)) => {
                    let source = if label == "me" { Source::Mic } else { Source::System };
                    turns.push(Turn { start: secs(s0), end: secs(i), speaker: label.into(), source });
                    start = None;
                }
                _ => {}
            }
        }
    }
    turns.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    turns
}

// ---------------- 合并到转写分段 ----------------

fn overlap(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

/// 区间内与各说话人重叠最多的那个；没有重叠时取时间上最近的。
fn speaker_at(turns: &[Turn], start: f64, end: f64) -> Option<String> {
    if turns.is_empty() {
        return None;
    }
    let (s, e) = if end > start { (start, end) } else { (start - 0.05, start + 0.05) };
    let mut score: Vec<(&str, f64)> = vec![];
    for t in turns {
        let o = overlap(s, e, t.start, t.end);
        if o > 0.0 {
            match score.iter_mut().find(|(k, _)| *k == t.speaker) {
                Some((_, v)) => *v += o,
                None => score.push((&t.speaker, o)),
            }
        }
    }
    if let Some((k, _)) = score.iter().max_by(|a, b| a.1.partial_cmp(&b.1).unwrap()) {
        return Some(k.to_string());
    }
    let mid = (s + e) / 2.0;
    turns
        .iter()
        .min_by(|a, b| {
            let da = (a.start - mid).abs().min((a.end - mid).abs());
            let db = (b.start - mid).abs().min((b.end - mid).abs());
            da.partial_cmp(&db).unwrap()
        })
        .map(|t| t.speaker.clone())
}

/// 整理成适合逐段转写的时段：同一人间隔 < 1 秒的合并，去掉 < 0.4 秒的碎片，两端各留 0.2 秒余量。
pub fn plan(mut turns: Vec<Turn>, total_secs: f64) -> Vec<Turn> {
    turns.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    let mut out: Vec<Turn> = vec![];
    for t in turns {
        // 与最近一个同说话人、同音轨的时段合并（中间可能夹着别人的时段，交叠说话时常见）
        if let Some(prev) = out
            .iter_mut()
            .rev()
            .take(3)
            .find(|p| p.speaker == t.speaker && p.source == t.source)
        {
            if t.start - prev.end < 1.0 {
                prev.end = prev.end.max(t.end);
                continue;
            }
        }
        out.push(t);
    }
    out.retain(|t| t.end - t.start >= 0.4);
    const PADDING: f64 = 0.2;
    let mut padded = out.clone();
    for (i, t) in out.iter().enumerate() {
        padded[i].start = (t.start - PADDING).max(0.0);
        padded[i].end = (t.end + PADDING).min(total_secs);
    }
    for (i, left) in out.iter().enumerate() {
        for (j, right) in out.iter().enumerate().skip(i + 1) {
            if right.start >= left.end + 2.0 * PADDING {
                break;
            }
            if left.source == right.source && left.end <= right.start {
                // 只平分同轨的空隙，不裁掉原始发言，也不限制另一条音轨。
                let boundary = (left.end + right.start) * 0.5;
                padded[i].end = padded[i].end.min(boundary);
                padded[j].start = padded[j].start.max(boundary);
            }
        }
    }
    padded.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    padded
}

/// 按首次出现顺序整理说话人列表，并重新编号（「对方 1、对方 2」「说话人 1、2」）。
pub fn finalize(segments: &mut [Segment]) -> Vec<Speaker> {
    let mut order: Vec<String> = vec![];
    for s in segments.iter() {
        if let Some(sp) = &s.speaker {
            if !order.contains(sp) {
                order.push(sp.clone());
            }
        }
    }
    let others: Vec<&String> = order.iter().filter(|k| k.starts_with("other-")).collect();
    let mut rename: Vec<(String, String, String)> = vec![]; // (旧 id, 新 id, 名字)
    let mut n_other = 0;
    let mut n_spk = 0;
    for k in &order {
        let (id, name) = if k == "me" {
            ("me".to_string(), "我".to_string())
        } else if k == "other" || (k.starts_with("other-") && others.len() == 1) {
            ("other".to_string(), "对方".to_string())
        } else if k.starts_with("other-") {
            n_other += 1;
            (format!("other-{n_other}"), format!("对方 {n_other}"))
        } else {
            n_spk += 1;
            (format!("s{n_spk}"), format!("说话人 {n_spk}"))
        };
        rename.push((k.clone(), id, name));
    }
    for s in segments.iter_mut() {
        if let Some(sp) = &s.speaker {
            if let Some((_, id, _)) = rename.iter().find(|(old, _, _)| old == sp) {
                s.speaker = Some(id.clone());
            }
        }
    }
    let mut speakers: Vec<Speaker> = vec![];
    for (_, id, name) in rename {
        if !speakers.iter().any(|s| s.id == id) {
            speakers.push(Speaker { id, name });
        }
    }
    speakers
}

/// 两路：先能量判断我/对方，再（可选）把对方细分。
pub fn dual(
    mic: &[f32],
    sys: &[f32],
    models: Option<&Models>,
    num_speakers: i32,
) -> anyhow::Result<Vec<Turn>> {
    let frames = dual_frames(mic, sys);
    let mut turns = dual_turns(&frames);
    if let Some(m) = models {
        // 对方人数 = 总人数 - 1（我）
        let n_other = if num_speakers > 1 { num_speakers - 1 } else { -1 };
        let clusters = cluster(m, sys, n_other)?;
        let distinct: std::collections::BTreeSet<i32> = clusters.iter().map(|c| c.2).collect();
        if distinct.len() > 1 {
            let sub: Vec<Turn> = clusters
                .iter()
                .map(|(s, e, k)| Turn { start: *s, end: *e, speaker: format!("other-{k}"), source: Source::System })
                .collect();
            // 每个「对方」时间段再按聚类结果细分
            let mut refined = vec![];
            for t in turns.drain(..) {
                if t.speaker != "other" {
                    refined.push(t);
                    continue;
                }
                let mut cursor = t.start;
                for c in sub.iter().filter(|c| overlap(t.start, t.end, c.start, c.end) > 0.0) {
                    let (s, e) = (c.start.max(t.start), c.end.min(t.end));
                    if s > cursor {
                        refined.push(Turn { start: cursor, end: s, speaker: "other".into(), source: Source::System });
                    }
                    refined.push(Turn { start: s, end: e, speaker: c.speaker.clone(), source: Source::System });
                    cursor = cursor.max(e);
                }
                if cursor < t.end {
                    refined.push(Turn { start: cursor, end: t.end, speaker: "other".into(), source: Source::System });
                }
            }
            // 未被聚类覆盖的「other」碎片，归到时间上最近的具体对方
            let concrete: Vec<Turn> = refined.iter().filter(|t| t.speaker.starts_with("other-")).cloned().collect();
            for t in refined.iter_mut().filter(|t| t.speaker == "other") {
                if let Some(sp) = speaker_at(&concrete, t.start, t.end) {
                    t.speaker = sp;
                }
            }
            refined.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
            turns = refined;
        }
    }
    Ok(turns)
}

/// 单路：模型聚类
pub fn single(samples: &[f32], models: &Models, num_speakers: i32) -> anyhow::Result<Vec<Turn>> {
    Ok(cluster(models, samples, num_speakers)?
        .into_iter()
        .map(|(s, e, k)| Turn { start: s, end: e, speaker: format!("spk-{k}"), source: Source::Mixed })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(secs: f64, amp: f32) -> Vec<f32> {
        (0..(secs * SAMPLE_RATE as f64) as usize)
            .map(|i| amp * (i as f32 * 0.07).sin())
            .collect()
    }
    fn silence(secs: f64) -> Vec<f32> {
        vec![0.0; (secs * SAMPLE_RATE as f64) as usize]
    }
    fn cat(parts: &[Vec<f32>]) -> Vec<f32> {
        parts.concat()
    }

    #[test]
    fn dual_labels_with_echo() {
        // 0-2s 我说话；2-4s 对方说话（麦克风里有 15% 的扬声器回声）；4-5s 静音
        let mic = cat(&[tone(2.0, 0.3), tone(2.0, 0.3 * 0.15), silence(1.0)]);
        let sys = cat(&[silence(2.0), tone(2.0, 0.3), silence(1.0)]);
        let turns = dual_turns(&dual_frames(&mic, &sys));
        let me: f64 = turns.iter().filter(|t| t.speaker == "me").map(|t| t.end - t.start).sum();
        let other: f64 = turns.iter().filter(|t| t.speaker == "other").map(|t| t.end - t.start).sum();
        assert!((me - 2.0).abs() < 0.15, "me={me} turns={turns:?}");
        assert!((other - 2.0).abs() < 0.15, "other={other}");
    }

    fn turn(s: f64, e: f64, sp: &str) -> Turn {
        Turn { start: s, end: e, speaker: sp.into(), source: Source::Mixed }
    }

    #[test]
    fn plan_merges_short_turns_without_padding_across_same_track_boundaries() {
        let turns = vec![
            turn(0.0, 2.0, "a"),
            turn(2.5, 4.0, "a"), // 间隔 0.5 秒，并入上一段
            turn(4.2, 4.4, "b"), // 虽然很短，但可并入同一说话人的下一段
            turn(5.0, 8.0, "b"),
            turn(8.5, 8.7, "c"), // 无法合并的短碎片，丢掉
            turn(10.0, 12.0, "a"),
        ];
        let p = plan(turns, 12.0);
        let got: Vec<(f64, f64, &str)> = p.iter().map(|t| (t.start, t.end, t.speaker.as_str())).collect();
        assert_eq!(got, vec![(0.0, 4.1, "a"), (4.1, 8.2, "b"), (9.8, 12.0, "a")]);
    }

    #[test]
    fn plan_preserves_overlapping_turns_on_separate_tracks() {
        let p = plan(vec![
            Turn { source: Source::Mic, ..turn(1.0, 4.0, "me") },
            Turn { source: Source::System, ..turn(3.0, 6.0, "other") },
        ], 7.0);
        assert_eq!((p[0].start, p[0].end, p[0].source), (0.8, 4.2, Source::Mic));
        assert_eq!((p[1].start, p[1].end, p[1].source), (2.8, 6.2, Source::System));
    }

    #[test]
    fn finalize_names_speakers() {
        let seg = |sp: &str| Segment { start: 0.0, end: 1.0, text: "x".into(), speaker: Some(sp.into()) };
        let mut segs = vec![seg("other-1"), seg("me"), seg("other-0"), seg("other-1")];
        let speakers = finalize(&mut segs);
        let names: Vec<&str> = speakers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["对方 1", "我", "对方 2"]);
        assert_eq!(segs[3].speaker.as_deref(), Some("other-1"));

        let mut single = vec![seg("other-3"), seg("me")];
        let speakers = finalize(&mut single);
        assert_eq!(speakers[0].name, "对方");

        let mut spk = vec![seg("spk-1"), seg("spk-0")];
        let speakers = finalize(&mut spk);
        assert_eq!(speakers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["说话人 1", "说话人 2"]);
        assert_eq!(spk[0].speaker.as_deref(), Some("s1"));
    }

    /// 需要模型：TINGJI_DIARIZE_DIR=<models>/diarize TINGJI_TEST_AUDIO=two_speakers.wav
    #[test]
    #[ignore]
    fn cluster_two_speakers() {
        let dir = std::path::PathBuf::from(std::env::var("TINGJI_DIARIZE_DIR").unwrap());
        let audio = std::env::var("TINGJI_TEST_AUDIO").unwrap();
        let samples = crate::audio::decode_to_16k_mono(Path::new(&audio)).unwrap();
        let seg = dir.join("segmentation.onnx");
        let emb = dir.join("embedding.onnx");
        let models = Models { segmentation: &seg, embedding: &emb };
        let t = std::time::Instant::now();
        let turns = cluster(&models, &samples, -1).unwrap();
        println!("{:.1}s audio, {} ms", samples.len() as f64 / 16000.0, t.elapsed().as_millis());
        for (s, e, k) in &turns {
            println!("{s:6.2} - {e:6.2}  speaker {k}");
        }
        let distinct: std::collections::BTreeSet<i32> = turns.iter().map(|c| c.2).collect();
        assert_eq!(distinct.len(), 2);
    }
}
