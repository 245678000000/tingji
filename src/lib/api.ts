import { invoke } from "@tauri-apps/api/core";

export interface Segment {
  start: number;
  end: number;
  text: string;
  speaker?: string | null;
}

export interface Speaker {
  id: string;
  name: string;
}

export type Status = "queued" | "diarizing" | "transcribing" | "summarizing" | "done" | "error";

export interface Transcript {
  id: string;
  title: string;
  created_at: string;
  source: "recording" | "file";
  audio_path: string;
  duration: number;
  status: Status;
  error: string | null;
  engine: string;
  segments: Segment[];
  summary: string | null;
  tracks: string[];
  speakers: Speaker[];
}

export type RecordSource = "both" | "mic" | "system";

export interface LivePartial {
  start: number;
  text: string;
  speaker?: string | null;
}

export interface LiveSnapshot {
  segments: Segment[];
  partials: LivePartial[];
  error: string | null;
}

export interface RecordingStatus {
  paused: boolean;
  source: RecordSource;
  device: string | null;
  seconds: number;
  live: boolean;
  live_snapshot: LiveSnapshot | null;
}

export interface Settings {
  asr_engine: "local" | "api";
  local_model: string;
  language: string;
  initial_prompt: string;
  asr_api_base: string;
  asr_api_model: string;
  llm_provider: "openai" | "anthropic";
  llm_api_base: string;
  llm_model: string;
  auto_summary: boolean;
  auto_title: boolean;
  summary_prompt: string;
  download_mirror: "huggingface" | "hf-mirror";
  diarize: boolean;
  num_speakers: number;
  export_dir: string;
}

export interface ModelStatus {
  id: string;
  kind: "asr" | "diarize";
  name: string;
  description: string;
  size_mb: number;
  ram_gb: number;
  recommended: boolean;
  downloaded: boolean;
  downloading: boolean;
}

export interface DownloadProgress {
  id: string;
  downloaded: number;
  total: number;
  state: "downloading" | "done" | "error" | "cancelled";
  error: string | null;
}

export const api = {
  getSettings: () => invoke<Settings>("get_settings"),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),
  resetSummaryPrompt: () => invoke<string>("reset_summary_prompt"),
  secretStatus: () => invoke<{ asr: boolean; llm: boolean }>("secret_status"),
  setSecret: (name: "asr" | "llm", value: string) => invoke<void>("set_secret", { name, value }),
  testLlm: () => invoke<string>("test_llm"),

  listModels: () => invoke<ModelStatus[]>("list_models"),
  downloadModel: (id: string) => invoke<void>("download_model", { id }),
  cancelDownload: (id: string) => invoke<void>("cancel_download", { id }),
  deleteModel: (id: string) => invoke<void>("delete_model", { id }),
  dataDir: () => invoke<string>("open_data_dir"),
  mcpInfo: () => invoke<{ config_json: string; claude_cmd: string }>("mcp_info"),

  listInputDevices: () => invoke<string[]>("list_input_devices"),
  recordingStatus: () => invoke<RecordingStatus | null>("recording_status"),
  startRecording: (source: RecordSource, device: string | null, live: boolean) =>
    invoke<void>("start_recording", { source, device, live }),
  pauseRecording: (paused: boolean) => invoke<void>("pause_recording", { paused }),
  stopRecording: (discard: boolean, title?: string) =>
    invoke<Transcript | null>("stop_recording", { discard, title: title ?? null }),

  importFiles: (paths: string[]) => invoke<Transcript[]>("import_files", { paths }),
  listTranscripts: () => invoke<Transcript[]>("list_transcripts"),
  deleteTranscript: (id: string) => invoke<void>("delete_transcript", { id }),
  renameTranscript: (id: string, title: string) => invoke<void>("rename_transcript", { id, title }),
  aiRenameTranscript: (id: string) => invoke<string>("ai_rename_transcript", { id }),
  updateSegment: (id: string, index: number, text: string) =>
    invoke<void>("update_segment", { id, index, text }),
  updateSummary: (id: string, summary: string) => invoke<void>("update_summary", { id, summary }),
  renameSpeaker: (id: string, speaker: string, name: string) =>
    invoke<void>("rename_speaker", { id, speaker, name }),
  setSegmentSpeaker: (id: string, index: number, speaker: string) =>
    invoke<void>("set_segment_speaker", { id, index, speaker }),
  retranscribe: (id: string) => invoke<void>("retranscribe", { id }),
  resummarize: (id: string) => invoke<void>("resummarize", { id }),
  saveTextFile: (path: string, content: string) => invoke<void>("save_text_file", { path, content }),
  exportAudio: (srcPath: string, destPath: string) =>
    invoke<void>("export_audio", { srcPath, destPath }),
};

export const AUDIO_EXTENSIONS = ["mp3", "wav", "m4a", "aac", "flac", "ogg", "opus", "mp4", "mov", "mkv", "webm", "caf", "aiff"];

export function fmtClock(sec: number): string {
  const s = Math.max(0, Math.floor(sec));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h ? `${h}:${pad(m)}:${pad(r)}` : `${pad(m)}:${pad(r)}`;
}

export function fmtDuration(sec: number): string {
  if (!sec) return "";
  const m = Math.round(sec / 60);
  if (m < 1) return `${Math.round(sec)} 秒`;
  if (m < 60) return `${m} 分钟`;
  return `${Math.floor(m / 60)} 小时 ${m % 60} 分`;
}

export function fmtDate(iso: string): string {
  const d = new Date(iso);
  const now = new Date();
  const time = d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
  if (d.toDateString() === now.toDateString()) return `今天 ${time}`;
  const y = new Date(now);
  y.setDate(now.getDate() - 1);
  if (d.toDateString() === y.toDateString()) return `昨天 ${time}`;
  return d.toLocaleDateString("zh-CN", { month: "long", day: "numeric" }) + ` ${time}`;
}

export function fmtBytes(n: number): string {
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)} GB`;
  return `${(n / 1e6).toFixed(0)} MB`;
}

export const STATUS_LABEL: Record<Status, string> = {
  queued: "排队中",
  diarizing: "识别说话人",
  transcribing: "转写中",
  summarizing: "总结中",
  done: "完成",
  error: "出错",
};

// ---------- 导出 ----------

function srtTime(sec: number, sep: string) {
  const ms = Math.round(sec * 1000);
  const h = Math.floor(ms / 3600000);
  const m = Math.floor((ms % 3600000) / 60000);
  const s = Math.floor((ms % 60000) / 1000);
  const r = ms % 1000;
  const p = (n: number, l = 2) => String(n).padStart(l, "0");
  return `${p(h)}:${p(m)}:${p(s)}${sep}${p(r, 3)}`;
}

export type ExportFormat = "md" | "srt" | "vtt" | "txt";

export function speakerName(t: Transcript, id?: string | null): string | null {
  if (!id) return null;
  return t.speakers.find((s) => s.id === id)?.name ?? null;
}

export const isBusy = (s: Status) => s === "queued" || s === "diarizing" || s === "transcribing" || s === "summarizing";

export function exportContent(t: Transcript, format: ExportFormat): string {
  const who = (s: Segment) => {
    const n = speakerName(t, s.speaker);
    return n ? `${n}：` : "";
  };
  switch (format) {
    case "srt":
      return t.segments
        .map((s, i) => `${i + 1}\n${srtTime(s.start, ",")} --> ${srtTime(s.end, ",")}\n${who(s)}${s.text}\n`)
        .join("\n");
    case "vtt":
      return (
        "WEBVTT\n\n" +
        t.segments
          .map((s) => {
            const n = speakerName(t, s.speaker);
            return `${srtTime(s.start, ".")} --> ${srtTime(s.end, ".")}\n${n ? `<v ${n}>` : ""}${s.text}\n`;
          })
          .join("\n")
      );
    case "txt": {
      // 同一人连续的话合并成一段
      const out: string[] = [];
      let last: string | null | undefined = undefined;
      for (const s of t.segments) {
        if (s.speaker && s.speaker === last) out[out.length - 1] += s.text;
        else out.push(`${who(s)}${s.text}`);
        last = s.speaker;
      }
      return out.join("\n");
    }
    case "md": {
      const lines = [`# ${t.title}`, "", `> ${new Date(t.created_at).toLocaleString("zh-CN")} · ${fmtDuration(t.duration)}`, ""];
      if (t.summary) lines.push(t.summary.trim(), "", "---", "");
      lines.push("## 转录稿", "");
      for (const s of t.segments) {
        const n = speakerName(t, s.speaker);
        lines.push(`**[${fmtClock(s.start)}]${n ? ` ${n}` : ""}** ${s.text}`, "");
      }
      return lines.join("\n");
    }
  }
}
