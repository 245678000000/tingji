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
export type WorkflowStatus = "" | "extracting" | "synced" | "error";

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
  project_id?: string | null;
  workflow_status?: WorkflowStatus;
  workflow_error?: string | null;
  progress_note?: string | null;
}

export interface ProjectMember {
  id: string;
  name: string;
  role: string;
  /** 是否为当前用户本人（双路录音时可将「我」映射为该成员） */
  is_self?: boolean;
  /** 常见别名或昵称列表，用于台账负责人规范化 */
  aliases?: string[];
}

export interface ProjectTask {
  id: string;
  title: string;
  assignee?: string | null;
  due?: string | null;
  status: "todo" | "done";
  source_transcript_id?: string | null;
  source_title?: string | null;
  /** 来源原话所在时间戳（秒），用于跳转回放 */
  source_timestamp?: number | null;
  /** 自动勾完该待办的会议记录 ID */
  completed_by_transcript_id?: string | null;
  /** 自动勾完该待办的会议标题 */
  completed_by_title?: string | null;
  created_at: string;
  updated_at: string;
}

export interface ProjectDecision {
  id: string;
  content: string;
  rationale?: string | null;
  source_transcript_id?: string | null;
  source_title?: string | null;
  /** 来源原话所在时间戳（秒），用于跳转回放 */
  source_timestamp?: number | null;
  created_at: string;
}

export interface ProjectReport {
  id: string;
  kind: "weekly" | "retrospective" | "action_items" | "custom" | string;
  title: string;
  content: string;
  created_at: string;
}

/** 跨会议问答引用的原话证据条目 */
export interface ProjectCitation {
  transcript_id: string;
  title: string;
  start_secs: number;
  timestamp: string;
  excerpt: string;
}

export interface ProjectChatMessage {
  id: string;
  role: "user" | "assistant";
  content: string;
  /** 助手回答关联的原话证据列表 */
  citations?: ProjectCitation[];
  created_at: string;
}

/** 后台任务入队受理结果 */
export interface JobEnqueueResult {
  status: "queued" | "already_running" | "rejected";
  message?: string | null;
}

/** 批量沉淀项目会议的入队统计结果 */
export interface BatchSyncResult {
  queued: number;
  skipped_running: number;
  skipped_ineligible: number;
}

/** 单次会议沉淀到项目台账的批次记录（用于支持一键撤销沉淀） */
export interface ProjectSyncBatch {
  id: string;
  transcript_id: string;
  transcript_title: string;
  added_task_ids: string[];
  completed_task_ids: string[];
  added_decision_ids: string[];
  created_at: string;
}

/** 台账沉淀完成后后端推送的增量摘要事件载荷 */
export interface ProjectSyncSummaryEvent {
  project_id: string;
  project_name: string;
  transcript_id: string;
  transcript_title: string;
  added_tasks: number;
  completed_tasks: number;
  added_decisions: number;
}

export interface ProjectWorkflowConfig {
  auto_extract: boolean;
  auto_update_overview: boolean;
  summary_prompt: string;
  export_subdir: string;
}

/** 项目工作流局部补丁，避免并发修改不同配置开关时互相覆盖 */
export interface ProjectWorkflowPatch {
  auto_extract?: boolean;
  auto_update_overview?: boolean;
  summary_prompt?: string;
  export_subdir?: string;
}

export interface Project {
  id: string;
  name: string;
  color: string;
  description: string;
  glossary: string[];
  members: ProjectMember[];
  workflow: ProjectWorkflowConfig;
  overview?: string | null;
  overview_updated_at?: string | null;
  tasks: ProjectTask[];
  decisions: ProjectDecision[];
  reports: ProjectReport[];
  chat_history: ProjectChatMessage[];
  /** 各场会议沉淀批次记录，用于支持撤销 */
  sync_batches?: ProjectSyncBatch[];
  archived: boolean;
  created_at: string;
  updated_at: string;
}

export interface ProjectMetaPatch {
  name?: string;
  color?: string;
  description?: string;
  glossary?: string[];
  members?: ProjectMember[];
  workflow?: ProjectWorkflowPatch;
  archived?: boolean;
}

export const PROJECT_COLORS = [
  "#c2410c",
  "#0284c7",
  "#059669",
  "#7c3aed",
  "#d97706",
  "#be185d",
  "#0f766e",
  "#4f46e5",
];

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
  project_id: string | null;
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
  startRecording: (source: RecordSource, device: string | null, live: boolean, projectId?: string | null) =>
    invoke<void>("start_recording", { source, device, live, projectId: projectId ?? null }),
  pauseRecording: (paused: boolean) => invoke<void>("pause_recording", { paused }),
  stopRecording: (discard: boolean, title?: string, projectId?: string | null) =>
    invoke<Transcript | null>("stop_recording", {
      discard,
      title: title ?? null,
      projectId: projectId ?? null,
    }),
  forceExitApp: () => invoke<void>("force_exit_app"),

  importFiles: (paths: string[], projectId?: string | null) =>
    invoke<Transcript[]>("import_files", { paths, projectId: projectId ?? null }),
  listTranscripts: () => invoke<Transcript[]>("list_transcripts"),
  deleteTranscript: (id: string) => invoke<void>("delete_transcript", { id }),
  renameTranscript: (id: string, title: string) => invoke<void>("rename_transcript", { id, title }),
  assignTranscriptProject: (id: string, projectId: string | null) =>
    invoke<Transcript>("assign_transcript_project", { id, projectId }),
  aiRenameTranscript: (id: string) => invoke<string>("ai_rename_transcript", { id }),
  updateSegment: (id: string, index: number, text: string) =>
    invoke<void>("update_segment", { id, index, text }),
  updateSummary: (id: string, summary: string) => invoke<void>("update_summary", { id, summary }),
  renameSpeaker: (id: string, speaker: string, name: string) =>
    invoke<number>("rename_speaker", { id, speaker, name }),
  setSegmentSpeaker: (id: string, index: number, speaker: string) =>
    invoke<void>("set_segment_speaker", { id, index, speaker }),
  retranscribe: (id: string) => invoke<JobEnqueueResult>("retranscribe", { id }),
  resummarize: (id: string) => invoke<JobEnqueueResult>("resummarize", { id }),
  syncTranscriptToProject: (id: string) => invoke<JobEnqueueResult>("sync_transcript_to_project", { id }),
  syncAllProjectTranscripts: (projectId: string) =>
    invoke<BatchSyncResult>("sync_all_project_transcripts", { projectId }),
  undoProjectSync: (projectId: string, transcriptId: string) =>
    invoke<Project>("undo_project_sync", { projectId, transcriptId }),
  saveTextFile: (path: string, content: string) => invoke<void>("save_text_file", { path, content }),
  exportAudio: (srcPath: string, destPath: string) =>
    invoke<void>("export_audio", { srcPath, destPath }),

  // ---------- 项目工作流 ----------
  listProjects: () => invoke<Project[]>("list_projects"),
  getProject: (id: string) => invoke<Project>("get_project", { id }),
  createProject: (name: string, color?: string, description?: string) =>
    invoke<Project>("create_project", { name, color: color ?? null, description: description ?? null }),
  updateProjectMeta: (id: string, patch: ProjectMetaPatch) =>
    invoke<Project>("update_project_meta", { id, patch }),
  deleteProject: (id: string) => invoke<void>("delete_project", { id }),
  refreshProjectOverview: (id: string) => invoke<Project>("refresh_project_overview", { id }),
  updateProjectOverview: (id: string, overview: string) =>
    invoke<Project>("update_project_overview", { id, overview }),
  addProjectTask: (projectId: string, title: string, assignee?: string | null, due?: string | null) =>
    invoke<Project>("add_project_task", {
      projectId,
      title,
      assignee: assignee ?? null,
      due: due ?? null,
    }),
  updateProjectTask: (
    projectId: string,
    taskId: string,
    patch: { title?: string; assignee?: string; due?: string; status?: "todo" | "done" },
  ) =>
    invoke<Project>("update_project_task", {
      projectId,
      taskId,
      title: patch.title ?? null,
      assignee: patch.assignee ?? null,
      due: patch.due ?? null,
      status: patch.status ?? null,
    }),
  deleteProjectTask: (projectId: string, taskId: string) =>
    invoke<Project>("delete_project_task", { projectId, taskId }),
  addProjectDecision: (projectId: string, content: string, rationale?: string | null) =>
    invoke<Project>("add_project_decision", {
      projectId,
      content,
      rationale: rationale ?? null,
    }),
  updateProjectDecision: (
    projectId: string,
    decisionId: string,
    patch: { content?: string; rationale?: string },
  ) =>
    invoke<Project>("update_project_decision", {
      projectId,
      decisionId,
      content: patch.content ?? null,
      rationale: patch.rationale ?? null,
    }),
  deleteProjectDecision: (projectId: string, decisionId: string) =>
    invoke<Project>("delete_project_decision", { projectId, decisionId }),
  askProject: (projectId: string, question: string) =>
    invoke<Project>("ask_project", { projectId, question }),
  clearProjectChat: (projectId: string) => invoke<Project>("clear_project_chat", { projectId }),
  generateProjectReport: (projectId: string, kind: string, customInstruction?: string | null) =>
    invoke<Project>("generate_project_report", {
      projectId,
      kind,
      customInstruction: customInstruction ?? null,
    }),
  deleteProjectReport: (projectId: string, reportId: string) =>
    invoke<Project>("delete_project_report", { projectId, reportId }),
  exportProjectMarkdown: (projectId: string) =>
    invoke<string>("export_project_markdown", { projectId }),
};

export const AUDIO_EXTENSIONS = ["mp3", "wav", "m4a", "aac", "flac", "ogg", "opus", "mp4", "mov", "mkv", "webm", "caf", "aiff"];

/** 判断当前按键事件是否处于输入法（IME）组字阶段，防止中文拼字敲回车时误触发提交。 */
export function isImeComposing(e: { nativeEvent?: { isComposing?: boolean }; keyCode?: number }): boolean {
  const nativeKeyCode = (e.nativeEvent as { keyCode?: number } | undefined)?.keyCode;
  return Boolean(e.nativeEvent?.isComposing || e.keyCode === 229 || nativeKeyCode === 229);
}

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

export function fmtShortDate(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 10);
  return d.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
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

export function exportContent(t: Transcript, format: ExportFormat, projectName?: string): string {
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
      const meta = [
        new Date(t.created_at).toLocaleString("zh-CN"),
        projectName ? `项目：${projectName}` : "",
        fmtDuration(t.duration),
      ]
        .filter(Boolean)
        .join(" · ");
      const lines = [`# ${t.title}`, "", `> ${meta}`, ""];
      if (t.progress_note?.trim()) lines.push(`> 阶段进展：${t.progress_note.trim()}`, "");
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
