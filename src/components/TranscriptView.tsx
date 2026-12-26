import { useEffect, useMemo, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { marked } from "marked";
import DOMPurify from "dompurify";
import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  Copy,
  Download,
  FileAudio,
  FolderKanban,
  FolderOpen,
  GitBranch,
  Loader2,
  Pause,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Sparkles,
  Trash2,
} from "lucide-react";
import type { View } from "../App";
import {
  api,
  ExportFormat,
  exportContent,
  fmtClock,
  fmtDate,
  fmtDuration,
  isBusy,
  isImeComposing,
  JobEnqueueResult,
  Project,
  Segment,
  STATUS_LABEL,
  Transcript,
} from "../lib/api";
import { SpeakerLegend, SpeakerTag } from "./Speakers";
import { toast } from "./Toast";

type Tab = "summary" | "transcript";

function fileExt(p: string): string {
  const m = p.split(/[\\/]/).pop()?.split(".");
  return m && m.length > 1 ? m.pop()!.toLowerCase() : "wav";
}

function safeFileStem(s: string): string {
  return s.replace(/[/\\:*?"<>|]/g, "_").trim() || "录音";
}

/** 根据目标时间（秒）在逐字稿中定位最匹配的段落索引。 */
function findSegmentIndexByTime(segments: Segment[], sec: number): number {
  if (!segments.length) return -1;
  const exact = segments.findIndex((s) => sec >= s.start && sec < s.end);
  if (exact !== -1) return exact;
  let nearest = 0;
  for (let i = 0; i < segments.length; i++) {
    if (segments[i].start <= sec) nearest = i;
    else break;
  }
  return nearest;
}

export default function TranscriptView({
  t,
  seekTo,
  progress,
  onDelete,
  projects,
  setView,
  onOpenCreateProject,
}: {
  t: Transcript;
  seekTo?: number;
  progress?: number;
  onDelete: () => void;
  projects: Project[];
  setView: (v: View) => void;
  onOpenCreateProject: (afterCreate?: (p: Project) => void, submitLabel?: string) => void;
}) {
  const [tab, setTab] = useState<Tab>(seekTo != null ? "transcript" : t.summary ? "summary" : "transcript");
  const [title, setTitle] = useState(t.title);
  const [editingSummary, setEditingSummary] = useState(false);
  const [summaryDraft, setSummaryDraft] = useState("");
  const [savingSummary, setSavingSummary] = useState(false);
  const [editIdx, setEditIdx] = useState<number | null>(null);
  const [draft, setDraft] = useState("");
  const [savingSegment, setSavingSegment] = useState(false);
  const [menu, setMenu] = useState(false);
  const [projMenu, setProjMenu] = useState(false);
  const [confirmDel, setConfirmDel] = useState(false);
  const [playing, setPlaying] = useState(false);
  const [time, setTime] = useState(0);
  const [audioDuration, setAudioDuration] = useState(0);
  const [highlightIdx, setHighlightIdx] = useState<number | null>(null);
  const [aiNaming, setAiNaming] = useState(false);

  const audioRef = useRef<HTMLAudioElement>(null);
  const titleInputRef = useRef<HTMLInputElement>(null);
  const titleFocusedRef = useRef(false);
  const cancelTitleRef = useRef(false);
  const savingTitleRef = useRef(false);
  const skipSegmentBlurRef = useRef(false);
  const savingSegmentRef = useRef(false);
  const editIdxRef = useRef<number | null>(editIdx);
  editIdxRef.current = editIdx;
  const transcriptIdRef = useRef(t.id);
  transcriptIdRef.current = t.id;
  const segmentTextareaRef = useRef<HTMLTextAreaElement>(null);
  const segRefs = useRef<Record<number, HTMLDivElement | null>>({});
  const pendingSeekRef = useRef<number | null>(null);
  const pendingScrollSeekRef = useRef<number | null>(null);

  // 标题输入框聚焦期间暂停外部 t.title 覆盖，避免后台自动命名冲掉正在输入的文字
  useEffect(() => {
    if (!titleFocusedRef.current) setTitle(t.title);
  }, [t.title]);

  // 总结生成后自动切过去（但若本次明确携带 seekTo 跳转，则尊重用户直达逐字稿的意图）
  const hadSummary = useRef(!!t.summary);
  useEffect(() => {
    if (t.summary && !hadSummary.current && seekTo == null) setTab("summary");
    hadSummary.current = !!t.summary;
  }, [t.summary, seekTo]);

  // 导出菜单与项目归属菜单均支持按 Escape 关闭
  useEffect(() => {
    if (!menu && !projMenu) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setMenu(false);
        setProjMenu(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [menu, projMenu]);

  // 删除二次确认 3 秒后自动复位，兼顾键盘操作并避免触控板轻微移出抖动取消
  useEffect(() => {
    if (!confirmDel) return;
    const timer = window.setTimeout(() => setConfirmDel(false), 3000);
    return () => window.clearTimeout(timer);
  }, [confirmDel]);

  // 响应 seekTo：切换至逐字稿、自动滚动并高亮目标段落，同时定位播放器
  useEffect(() => {
    if (seekTo == null || !Number.isFinite(seekTo)) return;
    const targetSec = Math.max(0, seekTo);
    setTab("transcript");
    setTime(targetSec);

    const a = audioRef.current;
    if (a && a.readyState >= 1) {
      a.currentTime = targetSec;
      a.play().catch(() => {});
      pendingSeekRef.current = null;
    } else {
      pendingSeekRef.current = targetSec;
    }

    if (t.segments.length === 0) {
      pendingScrollSeekRef.current = targetSec;
      return;
    }

    pendingScrollSeekRef.current = null;
    const idx = findSegmentIndexByTime(t.segments, targetSec);
    if (idx === -1) return;
    setHighlightIdx(idx);
    const raf1 = requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        segRefs.current[idx]?.scrollIntoView({ behavior: "smooth", block: "center" });
      });
    });
    const clearTimer = window.setTimeout(() => {
      setHighlightIdx((cur) => (cur === idx ? null : cur));
    }, 3500);
    return () => {
      cancelAnimationFrame(raf1);
      window.clearTimeout(clearTimer);
    };
    // 仅随 seekTo 变化触发，段落内容更新时由下方 pendingScrollSeekRef 兜底
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [seekTo]);

  // 若进入页面时段落尚未到达，待 segments 就绪后补做一次滚动与高亮
  useEffect(() => {
    const pendingSec = pendingScrollSeekRef.current;
    if (pendingSec == null || t.segments.length === 0) return;
    pendingScrollSeekRef.current = null;
    const idx = findSegmentIndexByTime(t.segments, pendingSec);
    if (idx === -1) return;
    setHighlightIdx(idx);
    const raf = requestAnimationFrame(() => {
      segRefs.current[idx]?.scrollIntoView({ behavior: "smooth", block: "center" });
    });
    const clearTimer = window.setTimeout(() => {
      setHighlightIdx((cur) => (cur === idx ? null : cur));
    }, 3500);
    return () => {
      cancelAnimationFrame(raf);
      window.clearTimeout(clearTimer);
    };
  }, [t.segments]);

  const project = useMemo(
    () => (t.project_id ? projects.find((p) => p.id === t.project_id) : undefined),
    [t.project_id, projects],
  );
  const activeProjects = useMemo(() => projects.filter((p) => !p.archived), [projects]);

  const busy = isBusy(t.status);
  const extracting = t.workflow_status === "extracting";
  const src = useMemo(() => convertFileSrc(t.audio_path), [t.audio_path]);
  const summaryHtml = useMemo(
    () => (t.summary ? DOMPurify.sanitize(marked.parse(t.summary, { async: false }) as string) : ""),
    [t.summary],
  );
  const activeIdx = useMemo(
    () => t.segments.findIndex((s) => time >= s.start && time < s.end),
    [time, t.segments],
  );

  // 优先使用有效时长，刚导入转写中也能立即根据音频元数据拖动试听
  const effectiveDuration = useMemo(() => {
    if (audioDuration > 0 && Number.isFinite(audioDuration)) {
      return Math.max(t.duration || 0, audioDuration);
    }
    return t.duration || 0;
  }, [t.duration, audioDuration]);

  const seek = (sec: number) => {
    const target = Math.max(0, sec);
    const a = audioRef.current;
    setTime(target);
    if (!a) return;
    if (a.readyState >= 1) {
      a.currentTime = target;
      a.play().catch(() => {});
    } else {
      pendingSeekRef.current = target;
      a.play().catch(() => {});
    }
  };

  const commitTitle = async () => {
    if (savingTitleRef.current) return;
    const v = title.trim();
    const targetId = t.id;
    if (v && v !== t.title) {
      savingTitleRef.current = true;
      try {
        await api.renameTranscript(targetId, v);
        toast("已重命名");
      } catch (e) {
        toast(String(e), "error");
        // 保存失败时保留草稿并恢复焦点，方便重试或按 Esc 取消
        if (transcriptIdRef.current === targetId) {
          requestAnimationFrame(() => {
            titleInputRef.current?.focus();
          });
        }
      } finally {
        savingTitleRef.current = false;
      }
    } else {
      setTitle(t.title);
    }
  };

  const commitSegment = async () => {
    if (editIdx == null || savingSegmentRef.current) return;
    const idx = editIdx;
    const targetId = t.id;
    const nextText = draft.trim();
    if (nextText === (t.segments[idx]?.text ?? "")) {
      skipSegmentBlurRef.current = true;
      setEditIdx(null);
      return;
    }
    savingSegmentRef.current = true;
    setSavingSegment(true);
    try {
      await api.updateSegment(targetId, idx, nextText);
      // 仅确认当前仍编辑同一记录的同一段落时再退出编辑态
      if (transcriptIdRef.current === targetId && editIdxRef.current === idx) {
        skipSegmentBlurRef.current = true;
        setEditIdx(null);
      }
    } catch (e) {
      toast(String(e), "error");
      // 保存失败保留编辑态、用户输入草稿与焦点，方便重试或复制
      if (transcriptIdRef.current === targetId && editIdxRef.current === idx) {
        skipSegmentBlurRef.current = false;
        requestAnimationFrame(() => {
          segmentTextareaRef.current?.focus();
        });
      }
    } finally {
      savingSegmentRef.current = false;
      setSavingSegment(false);
    }
  };

  /** 按后端任务受理状态给出准确反馈，避免重复入队或被拒时误报成功 */
  const notifyJobEnqueue = (res: JobEnqueueResult, queuedMsg: string) => {
    if (res.status === "queued") {
      toast(queuedMsg);
    } else if (res.status === "already_running") {
      toast(res.message || "该记录已有后台任务正在处理中");
    } else {
      toast(res.message || "当前无法提交该后台任务", "error");
    }
  };

  const assignProject = async (pid: string | null) => {
    setProjMenu(false);
    try {
      await api.assignTranscriptProject(t.id, pid);
      const target = projects.find((p) => p.id === pid);
      toast(target ? `已归入项目「${target.name}」` : "已移出到未归类");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const triggerSyncProject = async () => {
    try {
      const res = await api.syncTranscriptToProject(t.id);
      notifyJobEnqueue(res, "正在提取待办、决策与本场进展…");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const triggerRetranscribe = async () => {
    try {
      const res = await api.retranscribe(t.id);
      notifyJobEnqueue(res, "已开始重新转写，请稍候…");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const triggerResummarize = async () => {
    try {
      const res = await api.resummarize(t.id);
      notifyJobEnqueue(res, "正在重新生成总结…");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const saveSummary = async () => {
    if (savingSummary) return;
    setSavingSummary(true);
    try {
      await api.updateSummary(t.id, summaryDraft);
      setEditingSummary(false);
      toast("已保存总结");
    } catch (e) {
      toast(String(e), "error");
    } finally {
      setSavingSummary(false);
    }
  };

  const doExport = async (format: ExportFormat) => {
    setMenu(false);
    try {
      const path = await save({
        defaultPath: `${safeFileStem(t.title)}.${format}`,
        filters: [{ name: format.toUpperCase(), extensions: [format] }],
      });
      if (!path) return;
      await api.saveTextFile(path, exportContent(t, format, project?.name));
      toast("已导出文本");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const doExportAudio = async (srcPath: string, suffix = "") => {
    setMenu(false);
    const ext = fileExt(srcPath);
    try {
      const path = await save({
        defaultPath: `${safeFileStem(t.title)}${suffix}.${ext}`,
        filters: [{ name: `音频 (${ext.toUpperCase()})`, extensions: [ext] }],
      });
      if (!path) return;
      await api.exportAudio(srcPath, path);
      toast("已导出音频文件");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const revealAudio = async () => {
    setMenu(false);
    try {
      await revealItemInDir(t.audio_path);
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const copy = async () => {
    try {
      const text = tab === "summary" && t.summary ? t.summary : exportContent(t, "txt", project?.name);
      await navigator.clipboard.writeText(text);
      toast("已复制");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const hasText = t.segments.length > 0;
  const hasAudio = Boolean(t.audio_path);
  const audioExtLabel = fileExt(t.audio_path).toUpperCase();
  const iconBtn =
    "flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[12.5px] text-muted hover:bg-hover hover:text-text disabled:opacity-40";

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* 头部 */}
      <header className="relative z-20 border-b border-line px-8 pb-0 pt-12">
        {/* 独立窗口拖拽热区：覆盖顶部 40px 留白，恢复 macOS 顶部拖拽能力且不遮挡交互控件 */}
        <div data-tauri-drag-region className="absolute inset-x-0 top-0 h-10" />
        <div className="flex items-start gap-4">
          <div className="min-w-0 flex-1">
            {/* 所属项目胶囊与切换菜单 */}
            <div className="mb-1.5 flex flex-wrap items-center gap-2">
              <div className="relative flex items-center">
                {project ? (
                  <div className="inline-flex items-center overflow-hidden rounded-full border border-line bg-panel text-[12px]">
                    <button
                      type="button"
                      onClick={() => setView({ kind: "project", id: project.id })}
                      className="flex items-center gap-1.5 px-2.5 py-0.5 font-medium text-text hover:bg-hover"
                      title="进入项目工作台"
                    >
                      <span className="h-2 w-2 rounded-full" style={{ background: project.color }} />
                      <span>{project.name}</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => setProjMenu((v) => !v)}
                      title="更换所属项目"
                      aria-label="更换所属项目"
                      className="border-l border-line px-1.5 py-0.5 text-faint hover:bg-hover hover:text-text"
                    >
                      <ChevronDown size={12} />
                    </button>
                  </div>
                ) : (
                  <button
                    type="button"
                    onClick={() => setProjMenu((v) => !v)}
                    className="inline-flex items-center gap-1 rounded-full border border-dashed border-line px-2.5 py-0.5 text-[12px] text-muted hover:border-accent hover:text-accent"
                  >
                    <FolderKanban size={12} />
                    <span>归入项目</span>
                    <ChevronDown size={11} />
                  </button>
                )}

                {projMenu && (
                  <>
                    <div className="fixed inset-0 z-20" onClick={() => setProjMenu(false)} />
                    <div className="absolute left-0 top-7 z-30 w-56 rounded-xl border border-line bg-panel p-1 shadow-xl">
                      <div className="px-2.5 py-1 text-[11px] font-medium text-faint">选择所属项目</div>
                      <div className="max-h-60 overflow-y-auto">
                        {activeProjects.map((p) => (
                          <button
                            key={p.id}
                            type="button"
                            onClick={() => assignProject(p.id)}
                            className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12.5px] hover:bg-hover ${
                              project?.id === p.id ? "bg-hover font-medium text-text" : "text-muted"
                            }`}
                          >
                            <span className="h-2 w-2 shrink-0 rounded-full" style={{ background: p.color }} />
                            <span className="truncate">{p.name}</span>
                          </button>
                        ))}
                      </div>
                      {project && (
                        <button
                          type="button"
                          onClick={() => assignProject(null)}
                          className="mt-0.5 flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12.5px] text-faint hover:bg-hover hover:text-text"
                        >
                          移出到未归类
                        </button>
                      )}
                      <div className="my-1 border-t border-line" />
                      <button
                        type="button"
                        onClick={() => {
                          setProjMenu(false);
                          onOpenCreateProject((p) => assignProject(p.id), "创建并关联");
                        }}
                        className="flex w-full items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-left text-[12.5px] text-accent hover:bg-hover"
                      >
                        <Plus size={12.5} /> 新建项目并归入
                      </button>
                    </div>
                  </>
                )}
              </div>

              {project && hasText && (
                <button
                  type="button"
                  disabled={busy || extracting}
                  onClick={triggerSyncProject}
                  title="将本场会议的进展、待办和决策同步沉淀到项目台账"
                  className={`inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11.5px] transition-colors disabled:opacity-50 ${
                    t.workflow_status === "synced"
                      ? "bg-ok/10 text-ok hover:bg-ok/15"
                      : t.workflow_status === "error"
                        ? "bg-danger/10 text-danger hover:bg-danger/15"
                        : "bg-accent-soft text-accent hover:opacity-85"
                  }`}
                >
                  {extracting ? (
                    <>
                      <Loader2 size={11.5} className="animate-spin" /> 正在沉淀台账…
                    </>
                  ) : t.workflow_status === "synced" ? (
                    <>
                      <CheckCircle2 size={11.5} /> 已沉淀至台账 · 重新同步
                    </>
                  ) : t.workflow_status === "error" ? (
                    <>
                      <AlertCircle size={11.5} /> 沉淀失败 · 点击重试
                    </>
                  ) : (
                    <>
                      <GitBranch size={11.5} /> 沉淀到项目台账
                    </>
                  )}
                </button>
              )}
            </div>

            <div className="group flex items-center gap-1.5">
              <input
                ref={titleInputRef}
                value={title}
                onFocus={() => {
                  titleFocusedRef.current = true;
                  cancelTitleRef.current = false;
                }}
                onChange={(e) => setTitle(e.target.value)}
                onBlur={() => {
                  titleFocusedRef.current = false;
                  // 按 Escape 取消编辑时同步触发 blur，直接跳过提交并重置标记
                  if (cancelTitleRef.current) {
                    cancelTitleRef.current = false;
                    return;
                  }
                  void commitTitle();
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !isImeComposing(e)) {
                    (e.target as HTMLInputElement).blur();
                  } else if (e.key === "Escape") {
                    cancelTitleRef.current = true;
                    setTitle(t.title);
                    titleFocusedRef.current = false;
                    (e.target as HTMLInputElement).blur();
                  }
                }}
                title="点击可修改标题"
                className="-ml-1.5 min-w-0 flex-1 truncate rounded-lg border border-transparent bg-transparent px-1.5 py-0.5 text-[22px] font-semibold outline-none transition-colors hover:border-line hover:bg-hover/40 focus:border-accent focus:bg-panel"
              />
              <button
                type="button"
                onClick={() => {
                  titleInputRef.current?.focus();
                  titleInputRef.current?.select();
                }}
                title="手动修改标题"
                aria-label="手动修改标题"
                className="shrink-0 rounded-md p-1.5 text-faint opacity-70 transition-opacity hover:bg-hover hover:text-text group-hover:opacity-100"
              >
                <Pencil size={14} />
              </button>
              {hasText && (
                <button
                  type="button"
                  disabled={aiNaming}
                  onClick={async () => {
                    setAiNaming(true);
                    try {
                      const next = await api.aiRenameTranscript(t.id);
                      setTitle(next);
                      toast(`已自动命名为「${next}」`);
                    } catch (e) {
                      toast(String(e), "error");
                    } finally {
                      setAiNaming(false);
                    }
                  }}
                  title="让 AI 根据录音内容自动生成标题"
                  aria-label="让 AI 根据录音内容自动生成标题"
                  className="shrink-0 rounded-md p-1.5 text-faint opacity-70 transition-opacity hover:bg-hover hover:text-accent group-hover:opacity-100 disabled:opacity-50"
                >
                  {aiNaming ? <Loader2 size={14} className="animate-spin text-accent" /> : <Sparkles size={14} />}
                </button>
              )}
            </div>
            <div className="mt-1 flex flex-wrap items-center gap-x-2 text-[12.5px] text-faint">
              <span>{fmtDate(t.created_at)}</span>
              {effectiveDuration > 0 && <span>· {fmtDuration(effectiveDuration)}</span>}
              {t.engine && <span>· {t.engine}</span>}
            </div>
          </div>
          <div className="flex shrink-0 items-center gap-0.5 pt-1">
            <button onClick={copy} className={iconBtn} disabled={!hasText} title="复制文本" aria-label="复制文本">
              <Copy size={14} />
            </button>
            <div className="relative">
              <button onClick={() => setMenu((m) => !m)} className={iconBtn} disabled={!hasText && !hasAudio}>
                <Download size={14} /> 导出
              </button>
              {menu && (
                <>
                  <div className="fixed inset-0 z-20" onClick={() => setMenu(false)} />
                  <div className="absolute right-0 top-9 z-30 w-56 rounded-xl border border-line bg-panel p-1 shadow-xl">
                    <div className="px-3 py-1 text-[11px] font-medium text-faint">文稿与字幕</div>
                    {(
                      [
                        ["md", "Markdown（含总结）"],
                        ["srt", "SRT 字幕"],
                        ["vtt", "VTT 字幕"],
                        ["txt", "纯文本"],
                      ] as [ExportFormat, string][]
                    ).map(([f, label]) => (
                      <button
                        key={f}
                        disabled={!hasText}
                        onClick={() => doExport(f)}
                        className="block w-full rounded-lg px-3 py-1.5 text-left text-[13px] hover:bg-hover disabled:pointer-events-none disabled:opacity-40"
                      >
                        {label}
                      </button>
                    ))}
                    {hasAudio && (
                      <>
                        <div className="my-1 border-t border-line" />
                        <div className="px-3 py-1 text-[11px] font-medium text-faint">原始音频</div>
                        <button
                          onClick={() => doExportAudio(t.audio_path)}
                          className="flex w-full items-center gap-2 rounded-lg px-3 py-1.5 text-left text-[13px] hover:bg-hover"
                        >
                          <FileAudio size={13.5} className="text-muted" />
                          <span>导出音频（{audioExtLabel}）</span>
                        </button>
                        {t.tracks.length === 2 && (
                          <>
                            <button
                              onClick={() => doExportAudio(t.tracks[0], " - 麦克风")}
                              className="flex w-full items-center gap-2 rounded-lg px-3 py-1.5 text-left text-[13px] hover:bg-hover"
                            >
                              <FileAudio size={13.5} className="text-muted" />
                              <span>导出分轨：麦克风（我）</span>
                            </button>
                            <button
                              onClick={() => doExportAudio(t.tracks[1], " - 系统声音")}
                              className="flex w-full items-center gap-2 rounded-lg px-3 py-1.5 text-left text-[13px] hover:bg-hover"
                            >
                              <FileAudio size={13.5} className="text-muted" />
                              <span>导出分轨：系统声音（对方）</span>
                            </button>
                          </>
                        )}
                        <button
                          onClick={revealAudio}
                          className="flex w-full items-center gap-2 rounded-lg px-3 py-1.5 text-left text-[13px] text-muted hover:bg-hover hover:text-text"
                        >
                          <FolderOpen size={13.5} />
                          <span>在访达中显示原音频</span>
                        </button>
                      </>
                    )}
                  </div>
                </>
              )}
            </div>
            <button
              onClick={triggerRetranscribe}
              className={iconBtn}
              disabled={busy}
              title="用当前设置重新转写并识别说话人（会覆盖手动修改）"
              aria-label="重新转写"
            >
              <RefreshCw size={14} />
            </button>
            {confirmDel ? (
              <button onClick={onDelete} className={`${iconBtn} !text-danger`}>
                确认删除
              </button>
            ) : (
              <button onClick={() => setConfirmDel(true)} className={iconBtn} title="删除" aria-label="删除会议记录">
                <Trash2 size={14} />
              </button>
            )}
          </div>
        </div>

        {/* 本场项目进展条 */}
        {project && t.progress_note && !busy && (
          <div className="mt-3 flex items-center gap-2 rounded-xl border border-line bg-panel px-3.5 py-2 text-[12.5px]">
            <span className="h-2 w-2 shrink-0 rounded-full" style={{ background: project.color }} />
            <span className="shrink-0 font-medium text-muted">阶段进展</span>
            <span className="selectable min-w-0 flex-1 text-text">{t.progress_note}</span>
            <button
              type="button"
              onClick={() => setView({ kind: "project", id: project.id, tab: "ledger" })}
              className="shrink-0 text-[12px] text-accent hover:underline"
            >
              查看台账 →
            </button>
          </div>
        )}

        {/* 状态条 */}
        {busy && (
          <div className="mt-4 flex items-center gap-3 rounded-xl bg-accent-soft px-4 py-2.5 text-[13px] text-accent">
            <Loader2 size={15} className="animate-spin" />
            <span>
              {STATUS_LABEL[t.status]}
              {t.status === "transcribing" && progress != null ? ` · ${progress}%` : "…"}
              {t.status === "diarizing" && <span className="ml-2 text-[12px] opacity-70">先找出谁在什么时候说话，再逐段转写</span>}
            </span>
            {t.status === "transcribing" && (
              <div className="ml-2 h-1 flex-1 overflow-hidden rounded-full bg-accent/15">
                <div className="h-full bg-accent transition-all" style={{ width: `${progress ?? 2}%` }} />
              </div>
            )}
          </div>
        )}
        {t.error && !busy && (
          <div className="selectable mt-4 flex items-start gap-2.5 rounded-xl bg-danger/10 px-4 py-2.5 text-[13px] text-danger">
            <AlertCircle size={15} className="mt-0.5 shrink-0" />
            <span className="break-all">{t.error}</span>
          </div>
        )}
        {t.workflow_error && !extracting && (
          <div className="selectable mt-3 flex items-start gap-2.5 rounded-xl bg-danger/10 px-4 py-2 text-[12.5px] text-danger">
            <AlertCircle size={14} className="mt-0.5 shrink-0" />
            <span className="break-all">{t.workflow_error}</span>
          </div>
        )}

        <nav className="mt-4 flex gap-5 text-[13px]">
          {(
            [
              ["summary", "总结"],
              ["transcript", `转录稿${t.segments.length ? ` · ${t.segments.length}` : ""}`],
            ] as [Tab, string][]
          ).map(([k, label]) => (
            <button
              key={k}
              onClick={() => setTab(k)}
              className={`-mb-px border-b-2 pb-2.5 transition-colors ${
                tab === k ? "border-accent font-medium text-text" : "border-transparent text-muted hover:text-text"
              }`}
            >
              {label}
            </button>
          ))}
        </nav>
      </header>

      {/* 内容 */}
      <div className="min-h-0 flex-1 overflow-y-auto px-8 py-6">
        <div className="mx-auto max-w-3xl">
          {tab === "summary" &&
            (editingSummary ? (
              <div>
                <textarea
                  value={summaryDraft}
                  onChange={(e) => setSummaryDraft(e.target.value)}
                  className="field min-h-[420px] font-mono text-[13px] leading-relaxed"
                  autoFocus
                />
                <div className="mt-3 flex justify-end gap-2">
                  <button
                    disabled={savingSummary}
                    onClick={() => setEditingSummary(false)}
                    className="rounded-lg px-3 py-1.5 text-[13px] text-muted hover:bg-hover disabled:opacity-45"
                  >
                    取消
                  </button>
                  <button
                    disabled={savingSummary}
                    onClick={() => void saveSummary()}
                    className="flex items-center gap-1.5 rounded-lg bg-accent px-3 py-1.5 text-[13px] font-medium text-accent-fg disabled:opacity-50"
                  >
                    {savingSummary && <Loader2 size={13} className="animate-spin" />}
                    保存
                  </button>
                </div>
              </div>
            ) : t.summary ? (
              <div>
                <div className="mb-3 flex justify-end gap-1">
                  <button
                    onClick={() => {
                      setSummaryDraft(t.summary ?? "");
                      setEditingSummary(true);
                    }}
                    className={iconBtn}
                  >
                    <Pencil size={13} /> 编辑
                  </button>
                  <button onClick={triggerResummarize} disabled={busy} className={iconBtn}>
                    <Sparkles size={13} /> 重新生成
                  </button>
                </div>
                <article className="prose-summary selectable text-[14.5px]" dangerouslySetInnerHTML={{ __html: summaryHtml }} />
              </div>
            ) : (
              <div className="flex flex-col items-center py-16 text-center">
                <Sparkles size={28} className="text-faint" />
                <p className="mt-3 text-[13px] text-muted">
                  {t.status === "summarizing" ? "正在生成总结…" : busy ? "转写完成后生成总结" : "还没有总结"}
                </p>
                {!busy && t.segments.length > 0 && (
                  <button
                    onClick={triggerResummarize}
                    className="mt-4 flex items-center gap-1.5 rounded-lg bg-accent px-4 py-2 text-[13px] font-medium text-accent-fg shadow-sm"
                  >
                    <Sparkles size={14} /> 生成总结
                  </button>
                )}
              </div>
            ))}

          {tab === "transcript" && (
            <div>
              <SpeakerLegend t={t} project={project} />
              {t.segments.length === 0 && (
                <p className="py-16 text-center text-[13px] text-muted">{busy ? "正在转写…" : "没有识别到语音"}</p>
              )}
              {t.segments.map((s, i) => {
                const prev = t.segments[i - 1];
                const newSpeaker = !!s.speaker && (!prev || prev.speaker !== s.speaker);
                const isHighlighted = i === highlightIdx;
                return (
                  <div
                    key={i}
                    ref={(el) => {
                      segRefs.current[i] = el;
                    }}
                    className={newSpeaker && i > 0 ? "mt-4" : ""}
                  >
                    {newSpeaker && (
                      <div className="mb-0.5 pl-[84px]">
                        <SpeakerTag t={t} index={i} project={project} />
                      </div>
                    )}
                    <div
                      className={`group flex gap-4 rounded-lg px-3 py-1.5 transition-colors ${
                        isHighlighted
                          ? "bg-accent-soft ring-1 ring-accent/50"
                          : i === activeIdx
                            ? "bg-accent-soft"
                            : "hover:bg-hover/50"
                      }`}
                    >
                      <button
                        onClick={() => seek(s.start)}
                        className="w-14 shrink-0 pt-0.5 text-left font-mono text-[12px] tabular-nums text-faint hover:text-accent"
                      >
                        {fmtClock(s.start)}
                      </button>
                      {editIdx === i ? (
                        <div className="-my-1 flex flex-1 items-start gap-2">
                          <textarea
                            ref={segmentTextareaRef}
                            value={draft}
                            autoFocus
                            readOnly={savingSegment}
                            onFocus={() => {
                              skipSegmentBlurRef.current = false;
                            }}
                            onChange={(e) => setDraft(e.target.value)}
                            onBlur={() => {
                              if (savingSegmentRef.current) return;
                              if (skipSegmentBlurRef.current) {
                                skipSegmentBlurRef.current = false;
                                return;
                              }
                              void commitSegment();
                            }}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" && !e.shiftKey && !isImeComposing(e)) {
                                e.preventDefault();
                                if (!savingSegmentRef.current) {
                                  void commitSegment();
                                }
                              } else if (e.key === "Escape") {
                                if (savingSegmentRef.current) return;
                                skipSegmentBlurRef.current = true;
                                setEditIdx(null);
                              }
                            }}
                            className={`field flex-1 resize-none text-[14.5px] leading-relaxed ${savingSegment ? "opacity-70" : ""}`}
                            rows={Math.max(1, Math.ceil(draft.length / 40))}
                          />
                          {savingSegment && (
                            <Loader2 size={14} className="mt-2 shrink-0 animate-spin text-accent" />
                          )}
                        </div>
                      ) : (
                        <p
                          onDoubleClick={() => {
                            if (savingSegmentRef.current) return;
                            setEditIdx(i);
                            setDraft(s.text);
                          }}
                          title="双击编辑"
                          className="selectable flex-1 text-[14.5px] leading-relaxed"
                        >
                          {s.text}
                        </p>
                      )}
                      {s.speaker && !newSpeaker && (
                        <SpeakerTag t={t} index={i} project={project} align="right" revealOnGroupHover />
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>

      {/* 播放器 */}
      <footer className="flex items-center gap-3 border-t border-line px-8 py-2.5">
        <button
          onClick={() => {
            const a = audioRef.current;
            if (!a) return;
            if (a.paused) a.play().catch(() => {});
            else a.pause();
          }}
          aria-label={playing ? "暂停播放" : "播放录音"}
          className="flex h-8 w-8 items-center justify-center rounded-full bg-text text-bg"
        >
          {playing ? <Pause size={14} fill="currentColor" /> : <Play size={14} fill="currentColor" className="ml-0.5" />}
        </button>
        <span className="w-12 font-mono text-[12px] tabular-nums text-muted">{fmtClock(time)}</span>
        <input
          type="range"
          min={0}
          max={effectiveDuration || 1}
          step={0.1}
          value={Math.min(time, effectiveDuration || time || 0)}
          onChange={(e) => {
            const v = Number(e.target.value);
            if (audioRef.current) audioRef.current.currentTime = v;
            setTime(v);
          }}
          className="flex-1 accent-[var(--accent)]"
        />
        <span className="w-12 text-right font-mono text-[12px] tabular-nums text-faint">
          {fmtClock(effectiveDuration)}
        </span>
        {hasAudio && (
          <button
            onClick={() => doExportAudio(t.audio_path)}
            title="导出原始音频文件"
            aria-label="导出原始音频文件"
            className="rounded-lg p-1.5 text-muted hover:bg-hover hover:text-text"
          >
            <Download size={14} />
          </button>
        )}
        <audio
          ref={audioRef}
          src={src}
          preload="metadata"
          onLoadedMetadata={(e) => {
            const a = e.currentTarget;
            if (Number.isFinite(a.duration) && a.duration > 0) {
              setAudioDuration(a.duration);
            }
            if (pendingSeekRef.current != null) {
              const target = pendingSeekRef.current;
              pendingSeekRef.current = null;
              a.currentTime = target;
              a.play().catch(() => {});
            }
          }}
          onPlay={() => setPlaying(true)}
          onPause={() => setPlaying(false)}
          onEnded={() => setPlaying(false)}
          onTimeUpdate={(e) => setTime(e.currentTarget.currentTime)}
          onError={() => setPlaying(false)}
        />
      </footer>
    </div>
  );
}
