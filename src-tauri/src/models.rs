use futures_util::StreamExt;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Serialize)]
pub struct ModelFile {
    /// Hugging Face 上的 "仓库/resolve/main/文件"
    pub repo_path: &'static str,
    /// 相对 models 目录的保存路径
    pub dest: &'static str,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelInfo {
    pub id: &'static str,
    /// "asr" | "diarize"
    pub kind: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub size_mb: u32,
    pub ram_gb: u32,
    pub recommended: bool,
    #[serde(skip)]
    pub files: &'static [ModelFile],
}

macro_rules! whisper {
    ($id:literal, $name:literal, $desc:literal, $mb:literal, $ram:literal, $rec:literal) => {
        ModelInfo {
            id: $id,
            kind: "asr",
            name: $name,
            description: $desc,
            size_mb: $mb,
            ram_gb: $ram,
            recommended: $rec,
            files: &[ModelFile {
                repo_path: concat!("ggerganov/whisper.cpp/resolve/main/ggml-", $id, ".bin"),
                dest: concat!("ggml-", $id, ".bin"),
                bytes: $mb * 1_000_000,
            }],
        }
    };
}

pub const SENSE_VOICE_ID: &str = "sense-voice-small";
pub const SENSE_VOICE_MODEL: &str = "sense-voice/model.int8.onnx";
pub const SENSE_VOICE_TOKENS: &str = "sense-voice/tokens.txt";

pub const DIARIZE_ID: &str = "diarize-3dspeaker";
pub const DIARIZE_SEGMENTATION: &str = "diarize/segmentation.onnx";
pub const DIARIZE_EMBEDDING: &str = "diarize/embedding.onnx";

pub const CATALOG: &[ModelInfo] = &[
    ModelInfo {
        id: SENSE_VOICE_ID,
        kind: "asr",
        name: "SenseVoice Small（中文增强）",
        description: "中文首选：针对普通话、中英混杂与远场轻声优化，速度极快且无静音幻觉（支持中/英/粤/日/韩）",
        size_mb: 240,
        ram_gb: 1,
        recommended: true,
        files: &[
            ModelFile {
                repo_path: "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main/model.int8.onnx",
                dest: SENSE_VOICE_MODEL,
                bytes: 239_233_841,
            },
            ModelFile {
                repo_path: "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main/tokens.txt",
                dest: SENSE_VOICE_TOKENS,
                bytes: 315_894,
            },
        ],
    },
    whisper!("base", "Whisper Base", "最小最快，适合试用或配置较低的电脑，中文准确率一般", 148, 1, false),
    whisper!("small", "Whisper Small", "速度和质量较均衡", 488, 2, false),
    whisper!(
        "large-v3-turbo-q5_0",
        "Whisper Large v3 Turbo（量化）",
        "推荐：接近最高质量，体积小、速度快，中英文都好",
        574,
        3,
        true
    ),
    whisper!("large-v3-turbo", "Whisper Large v3 Turbo", "未量化版本，质量略高，体积更大", 1624, 4, false),
    ModelInfo {
        id: DIARIZE_ID,
        kind: "diarize",
        name: "说话人区分",
        description: "pyannote 分段 + 3D-Speaker 声纹（中英文），识别「谁在什么时候说话」",
        size_mb: 34,
        ram_gb: 1,
        recommended: true,
        files: &[
            ModelFile {
                repo_path: "csukuangfj/sherpa-onnx-pyannote-segmentation-3-0/resolve/main/model.onnx",
                dest: DIARIZE_SEGMENTATION,
                bytes: 5_992_913,
            },
            ModelFile {
                repo_path: "csukuangfj/speaker-embedding-models/resolve/main/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
                dest: DIARIZE_EMBEDDING,
                bytes: 28_281_165,
            },
        ],
    },
];

#[derive(Debug, Clone, Serialize)]
pub struct ModelStatus {
    #[serde(flatten)]
    pub info: ModelInfo,
    pub downloaded: bool,
    pub downloading: bool,
}

#[derive(Debug, Clone, Serialize)]
struct Progress {
    id: String,
    downloaded: u64,
    total: u64,
    /// "downloading" | "done" | "error" | "cancelled"
    state: String,
    error: Option<String>,
}

#[derive(Default)]
pub struct Downloads(pub Mutex<HashMap<String, Arc<AtomicBool>>>);

pub fn models_dir(base: &PathBuf) -> PathBuf {
    base.join("models")
}

fn find(id: &str) -> Option<&'static ModelInfo> {
    CATALOG.iter().find(|m| m.id == id)
}

pub fn is_downloaded(base: &PathBuf, id: &str) -> bool {
    find(id).is_some_and(|m| m.files.iter().all(|f| models_dir(base).join(f.dest).exists()))
}

/// whisper 模型文件路径
pub fn model_path(base: &PathBuf, id: &str) -> PathBuf {
    models_dir(base).join(format!("ggml-{id}.bin"))
}

pub fn file_path(base: &PathBuf, dest: &str) -> PathBuf {
    models_dir(base).join(dest)
}

pub fn status(base: &PathBuf, downloads: &Downloads) -> Vec<ModelStatus> {
    let active = downloads.0.lock().unwrap();
    CATALOG
        .iter()
        .map(|m| ModelStatus {
            info: m.clone(),
            downloaded: is_downloaded(base, m.id),
            downloading: active.contains_key(m.id),
        })
        .collect()
}

pub fn delete(base: &PathBuf, id: &str) -> anyhow::Result<()> {
    let m = find(id).ok_or_else(|| anyhow::anyhow!("未知模型：{id}"))?;
    for f in m.files {
        let p = file_path(base, f.dest);
        if p.exists() {
            std::fs::remove_file(p)?;
        }
    }
    Ok(())
}

fn url(repo_path: &str, mirror: &str) -> String {
    let host = if mirror == "hf-mirror" { "https://hf-mirror.com" } else { "https://huggingface.co" };
    format!("{host}/{repo_path}")
}

pub async fn download(
    app: AppHandle,
    base: PathBuf,
    id: String,
    mirror: String,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let m = find(&id).ok_or_else(|| anyhow::anyhow!("未知模型：{id}"))?;
    let emit = |downloaded, total, state: &str, error: Option<String>| {
        let _ = app.emit("model-download", Progress { id: id.clone(), downloaded, total, state: state.into(), error });
    };

    let result: anyhow::Result<bool> = async {
        let client = reqwest::Client::new();
        let mut total: u64 = m.files.iter().map(|f| f.bytes).sum();
        let mut done_prev: u64 = 0;
        let mut last_emit = std::time::Instant::now();
        for f in m.files {
            let dest = file_path(&base, f.dest);
            if dest.exists() {
                done_prev += f.bytes;
                continue;
            }
            if let Some(dir) = dest.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            let resp = client.get(url(f.repo_path, &mirror)).send().await?.error_for_status()?;
            let len = resp.content_length().unwrap_or(0);
            if len > 0 {
                total = total - f.bytes + len;
            }
            let part = dest.with_extension("part");
            let mut file = tokio::fs::File::create(&part).await?;
            let mut stream = resp.bytes_stream();
            let mut got: u64 = 0;
            while let Some(chunk) = stream.next().await {
                if cancel.load(Ordering::Relaxed) {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part).await;
                    return Ok(false);
                }
                let chunk = chunk?;
                file.write_all(&chunk).await?;
                got += chunk.len() as u64;
                if last_emit.elapsed().as_millis() > 200 {
                    emit(done_prev + got, total, "downloading", None);
                    last_emit = std::time::Instant::now();
                }
            }
            file.flush().await?;
            drop(file);
            if len > 0 && got != len {
                let _ = tokio::fs::remove_file(&part).await;
                anyhow::bail!("下载不完整（{got}/{len} 字节），请重试");
            }
            tokio::fs::rename(&part, &dest).await?;
            done_prev += got;
        }
        emit(total, total, "done", None);
        Ok(true)
    }
    .await;

    match result {
        Ok(true) => Ok(()),
        Ok(false) => {
            emit(0, 0, "cancelled", None);
            Ok(())
        }
        Err(e) => {
            emit(0, 0, "error", Some(e.to_string()));
            Err(e)
        }
    }
}
