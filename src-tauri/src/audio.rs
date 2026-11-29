//! 音频解码、语音增强与重采样：任意常见音频/视频文件 -> 16kHz 单声道 f32。
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

pub const TARGET_RATE: u32 = 16_000;

pub fn decode_to_16k_mono(path: &Path) -> anyhow::Result<Vec<f32>> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| anyhow::anyhow!("无法识别的音频格式：{e}"))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow::anyhow!("文件中没有音频轨道"))?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| anyhow::anyhow!("不支持的音频编码：{e}"))?;

    let mut rate = track.codec_params.sample_rate.unwrap_or(0);
    let mut mono: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) => continue, // 跳过损坏的帧
            Err(e) => return Err(e.into()),
        };
        let spec = *decoded.spec();
        rate = spec.rate;
        let channels = spec.channels.count().max(1);
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            mono.push(frame.iter().sum::<f32>() / channels as f32);
        }
    }
    if rate == 0 {
        anyhow::bail!("无法确定采样率");
    }
    Ok(resample(&mono, rate, TARGET_RATE))
}

/// 有状态的二阶 Butterworth 高通滤波器（16kHz 采样率下截止约 95Hz），支持跨块连续处理无边界爆音。
pub struct Highpass95 {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Highpass95 {
    pub fn new() -> Self {
        let fc = 95.0f64;
        let sr = TARGET_RATE as f64;
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let w0 = 2.0 * std::f64::consts::PI * fc / sr;
        let cosw = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cosw) * 0.5) / a0,
            b1: -(1.0 + cosw) / a0,
            b2: ((1.0 + cosw) * 0.5) / a0,
            a1: (-2.0 * cosw) / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        let mut out = Vec::with_capacity(samples.len());
        for &s in samples {
            let x0 = s as f64;
            let y0 = self.b0 * x0 + self.b1 * self.x1 + self.b2 * self.x2 - self.a1 * self.y1 - self.a2 * self.y2;
            self.x2 = self.x1;
            self.x1 = x0;
            self.y2 = self.y1;
            self.y1 = y0;
            out.push(y0 as f32);
        }
        out
    }
}

/// 增量流式重采样器（任意设备采样率如 48kHz / 44.1kHz -> 16kHz），跨批次保持相位连续无咔嗒声。
pub struct StreamResampler {
    from: u32,
    to: u32,
    ratio: f64,
    pos: f64,
    carry: Vec<f32>,
}

impl StreamResampler {
    pub fn new(from: u32, to: u32) -> Self {
        let from = from.max(1);
        let to = to.max(1);
        Self { from, to, ratio: from as f64 / to as f64, pos: 0.0, carry: Vec::new() }
    }

    pub fn push(&mut self, input: &[f32]) -> Vec<f32> {
        if input.is_empty() {
            return Vec::new();
        }
        if self.from == self.to {
            return input.to_vec();
        }
        self.carry.extend_from_slice(input);
        let len = self.carry.len();
        if len < 2 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let w = (self.ratio.round() as usize).max(1);
        while self.pos + (w as f64) <= len as f64 {
            if self.from > self.to && w > 1 {
                let start = self.pos as usize;
                let end = (start + w).min(len);
                let avg = self.carry[start..end].iter().sum::<f32>() / (end - start) as f32;
                out.push(avg);
            } else {
                let idx = self.pos as usize;
                let frac = (self.pos - idx as f64) as f32;
                let a = self.carry[idx];
                let b = self.carry[(idx + 1).min(len - 1)];
                out.push(a + (b - a) * frac);
            }
            self.pos += self.ratio;
        }
        let drop_n = (self.pos.floor() as usize).min(self.carry.len());
        if drop_n > 0 {
            self.carry.drain(..drop_n);
            self.pos -= drop_n as f64;
        }
        out
    }
}

/// 二阶 Butterworth 高通滤波器（16kHz 采样率下截止约 95Hz），去除直流偏置与桌面/空调/风扇低频轰鸣。
pub fn highpass_speech(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    Highpass95::new().process(samples)
}

fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.8 {
        x
    } else {
        x.signum() * (0.8 + 0.19 * ((a - 0.8) / 0.2).tanh())
    }
}

fn sorted_percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f32 * p.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// 针对远场/轻声录音的语音增强：先高通滤除低频底噪，再将有效语音段 RMS 自适应拉升至约 -19 dBFS，
/// 同时限制底噪放大上限并使用软限幅避免削波失真。已是正常音量的音频几乎不改变幅度。
pub fn enhance_speech(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mut hp = highpass_speech(samples);
    let peak = hp.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
    if peak < 1e-4 {
        return hp;
    }

    // 按 50ms（800 采样点）统计非静音填充帧的 RMS
    const FRAME: usize = (TARGET_RATE as usize) / 20;
    let mut frame_rms: Vec<f32> = hp
        .chunks(FRAME)
        .filter_map(|c| {
            let e = (c.iter().map(|&v| v * v).sum::<f32>() / c.len() as f32).sqrt();
            (e > 1e-5).then_some(e)
        })
        .collect();
    if frame_rms.is_empty() {
        return hp;
    }
    frame_rms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let floor = sorted_percentile(&frame_rms, 0.20);
    let p95 = sorted_percentile(&frame_rms, 0.95);
    let p98 = sorted_percentile(&frame_rms, 0.98);

    // 明显高于底噪的候选人声帧
    let active_thr = (floor * 1.55).max(0.0022);
    let active: Vec<f32> = frame_rms.iter().copied().filter(|&r| r >= active_thr).collect();
    if active.is_empty() && p98 < 0.003 {
        // 整段几乎只有均匀极微弱底噪，不做大幅拉升以免诱发 Whisper 幻觉
        return hp;
    }

    let speech_rms = if !active.is_empty() {
        sorted_percentile(&active, 0.75)
    } else {
        p95.max(1e-4)
    };

    // 目标人声 RMS 0.11（约 -19 dBFS），最大增益 18x（约 +25 dB），同时约束底噪不超过 0.032（约 -30 dBFS）
    let target_rms = 0.11f32;
    let mut gain = (target_rms / speech_rms.max(1e-4)).clamp(1.0, 18.0);
    if floor > 1e-4 {
        gain = gain.min((0.032 / floor).max(1.0));
    }

    if (gain - 1.0).abs() > 0.05 {
        for s in &mut hp {
            *s = soft_limit(*s * gain);
        }
    }
    hp
}

/// 线性插值重采样；降采样时先做盒式抗混叠滤波。
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let src: Vec<f32> = if from > to {
        let w = (from as f32 / to as f32).round().max(1.0) as usize;
        if w > 1 {
            let mut acc = 0.0f32;
            let mut out = Vec::with_capacity(input.len());
            for i in 0..input.len() {
                acc += input[i];
                if i >= w {
                    acc -= input[i - w];
                }
                out.push(acc / (i + 1).min(w) as f32);
            }
            out
        } else {
            input.to_vec()
        }
    } else {
        input.to_vec()
    };
    let ratio = from as f64 / to as f64;
    let out_len = (src.len() as f64 / ratio) as usize;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * ratio;
            let idx = pos as usize;
            let frac = (pos - idx as f64) as f32;
            let a = src[idx.min(src.len() - 1)];
            let b = src[(idx + 1).min(src.len() - 1)];
            a + (b - a) * frac
        })
        .collect()
}

pub fn write_wav_16k(path: &Path, samples: &[f32]) -> anyhow::Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    w.finalize()?;
    Ok(())
}

pub fn wav_bytes_16k(samples: &[f32]) -> anyhow::Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cur = std::io::Cursor::new(Vec::new());
    {
        let mut w = hound::WavWriter::new(&mut cur, spec)?;
        for &s in samples {
            w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
        }
        w.finalize()?;
    }
    Ok(cur.into_inner())
}
