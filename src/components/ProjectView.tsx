import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  AlertCircle,
  Archive,
  ArrowRight,
  Bot,
  CalendarClock,
  Check,
  CheckCircle2,
  CheckSquare,
  ChevronDown,
  ChevronRight,
  Circle,
  Copy,
  Download,
  FileAudio,
  FileText,
  GitBranch,
  Layers,
  Loader2,
  MessageSquareText,
  Mic,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Send,
  Settings2,
  Sparkles,
  Trash2,
  Undo2,
  Upload,
  UserCheck,
  UserPlus,
  Users,
  X,
} from "lucide-react";
import type { View } from "../App";
import {
  api,
  AUDIO_EXTENSIONS,
  fmtClock,
  fmtDate,
  fmtDuration,
  fmtShortDate,
  isBusy,
  isImeComposing,
  Project,
  PROJECT_COLORS,
  ProjectCitation,
  ProjectDecision,
  ProjectMember,
  ProjectMetaPatch,
  ProjectReport,
  ProjectSyncBatch,
  ProjectTask,
  Settings,
  STATUS_LABEL,
  Transcript,
} from "../lib/api";
import MarkdownBlock, { CiteTarget } from "./MarkdownBlock";
import { toast } from "./Toast";

export type ProjectTab = "overview" | "ledger" | "assistant" | "config";

/** 清洗导出文件名中的非法路径字符 */
function safeStem(s: string): string {
  return s.replace(/[/\\:*?"<>|]/g, "_").trim() || "项目";
}

/** 解析逗号/顿号/分号分隔的成员别名列表并去重 */
function parseAliases(raw: string): string[] {
  const parts = raw
    .split(/[,，、;；\n]+/)
    .map((s) => s.trim())
    .filter(Boolean);
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of parts) {
    const key = part.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(part);
    }
  }
  return out;
}

/** 3 秒自动复位的轻确认状态 Hook（兼容键盘与触控板，无悬停抖动） */
function useAutoResetConfirm<T = string>(delayMs = 3000) {
  const [armed, setArmed] = useState<T | null>(null);
  const timerRef = useRef<number | null>(null);

  const clear = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    setArmed(null);
  }, []);

  const arm = useCallback(
    (value: T) => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
      setArmed(value);
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        setArmed(null);
      }, delayMs);
    },
    [delayMs],
  );

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  return { armed, arm, clear };
}

/** 来源会议徽章：校验会议是否仍存在，避免点击已删除会议导致白屏，并支持时间戳直跳 */
function SourceBadge({
  transcriptId,
  title,
  timestamp,
  allTranscriptIds,
  setView,
  compact = false,
}: {
  transcriptId?: string | null;
  title?: string | null;
  timestamp?: number | null;
  allTranscriptIds: Set<string>;
  setView: (v: View) => void;
  compact?: boolean;
}) {
  if (!transcriptId) return null;
  const exists = allTranscriptIds.has(transcriptId);
  const hasSeek = timestamp != null && Number.isFinite(timestamp) && timestamp >= 0;
  const clockText = hasSeek ? fmtClock(timestamp) : null;

  if (!exists) {
    return (
      <span
        className={`inline-flex max-w-[220px] items-center gap-1 truncate rounded-md bg-hover/70 px-1.5 py-0.5 text-faint ${
          compact ? "text-[11px]" : "text-[11.5px]"
        }`}
        title={title ? `原会议「${title}」已删除` : "原会议已删除"}
      >
        原会议已删除
      </span>
    );
  }

  return (
    <button
      type="button"
      onClick={() =>
        setView({
          kind: "transcript",
          id: transcriptId,
          seekTo: hasSeek ? timestamp : undefined,
        })
      }
      className={`inline-flex max-w-[240px] items-center gap-1 truncate rounded-md bg-accent-soft/75 px-1.5 py-0.5 text-accent hover:bg-accent-soft hover:underline ${
        compact ? "text-[11px]" : "text-[11.5px]"
      }`}
      title={
        clockText
          ? `跳转到《${title || "原会议"}》 ${clockText} 回放原声`
          : `跳转到来源会议《${title || "原会议"}》`
      }
    >
      {clockText && <Play size={10} className="shrink-0 fill-current" />}
      <span className="truncate">来源：{title || "原会议"}</span>
      {clockText && <span className="shrink-0 font-mono text-[10.5px] tabular-nums">{clockText}</span>}
    </button>
  );
}

/** 未配置 LLM 时的温和引导横幅 */
function LlmGuideBanner({ onOpenSettings }: { onOpenSettings: () => void }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-accent/25 bg-accent-soft/50 px-3.5 py-2.5 text-[12px]">
      <div className="flex items-center gap-2 text-text">
        <Sparkles size={14} className="shrink-0 text-accent" />
        <span>尚未配置 AI 模型，配置后即可使用跨会议问答、项目总览与一键报告工坊。</span>
      </div>
      <button
        type="button"
        onClick={onOpenSettings}
        className="shrink-0 rounded-lg bg-accent px-2.5 py-1 text-[11.5px] font-medium text-white hover:opacity-90"
      >
        前往「设置 → AI 总结」
      </button>
    </div>
  );
}

export interface ProjectViewProps {
  project: Project;
  initialTab?: ProjectTab;
  transcripts: Transcript[];
  inboxTranscripts: Transcript[];
  allTranscriptIds: Set<string>;
  settings: Settings | null;
  llmConfigured: boolean;
  progress: Record<string, number>;
  setView: (v: View) => void;
  onStartRecordInProject: (projectId: string) => void;
  onProjectDeleted: () => void;
  /** 当前项目是否正在进行跨会议问答（由 App 层按 projectId 持久化管理） */
  askingProject: boolean;
  /** 向当前项目发起跨会议问答，返回是否成功（内部处理单飞锁与报错提示） */
  onAskProject: (projectId: string, question: string) => Promise<boolean>;
  /** 当前项目正在生成的报告类型（由 App 层按 projectId 持久化管理） */
  generatingReportKind: string | null;
  /** 生成项目报告，成功返回新报告对象，失败或被单飞拦截返回 null */
  onGenerateProjectReport: (
    projectId: string,
    kind: string,
    customInstruction?: string,
  ) => Promise<ProjectReport | null>;
}

export default function ProjectView({
  project,
  initialTab,
  transcripts,
  inboxTranscripts,
  allTranscriptIds,
  settings,
  llmConfigured,
  progress,
  setView,
  onStartRecordInProject,
  onProjectDeleted,
  askingProject,
  onAskProject,
  generatingReportKind,
  onGenerateProjectReport,
}: ProjectViewProps) {
  const [tab, setTab] = useState<ProjectTab>(initialTab ?? "overview");
  useEffect(() => {
    if (initialTab) setTab(initialTab);
  }, [initialTab, project.id]);

  // 问答输入草稿与当前预览报告保留在视图层，跨项目单飞加载态统一由 App props 驱动
  const [question, setQuestion] = useState("");
  const [activeReportId, setActiveReportId] = useState<string | null>(null);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // 稳定构建可用于 Markdown 引用匹配的会议列表，避免录音进度变化引发重复解析
  const citeSig = transcripts.map((t) => `${t.id}\u0000${t.title}`).join("\u0001");
  const citeTargets = useMemo<CiteTarget[]>(() => {
    if (!citeSig) return [];
    return citeSig.split("\u0001").map((entry) => {
      const sep = entry.indexOf("\u0000");
      return { id: entry.slice(0, sep), title: entry.slice(sep + 1) };
    });
  }, [citeSig]);

  // 统一安全跳转到原会议（校验会议是否仍存在）
  const handleCiteClick = useCallback(
    (transcriptId: string, seekTo?: number) => {
      if (!allTranscriptIds.has(transcriptId)) {
        toast("该引用对应的原会议已被删除", "error");
        return;
      }
      setView({ kind: "transcript", id: transcriptId, seekTo });
    },
    [allTranscriptIds, setView],
  );

  const totalSecs = useMemo(() => transcripts.reduce((acc, t) => acc + (t.duration || 0), 0), [transcripts]);
  const openTasks = useMemo(() => project.tasks.filter((t) => t.status !== "done"), [project.tasks]);
  const doneTasks = useMemo(() => project.tasks.filter((t) => t.status === "done"), [project.tasks]);
  const syncedCount = useMemo(
    () => transcripts.filter((t) => t.workflow_status === "synced").length,
    [transcripts],
  );

  /** 向本项目导入文件：无论单文件还是批量导入均留在项目工作台，与拖放体验保持一致 */
  const importIntoProject = async () => {
    try {
      const sel = await open({ multiple: true, filters: [{ name: "音频 / 视频", extensions: AUDIO_EXTENSIONS }] });
      if (!sel) return;
      const paths = Array.isArray(sel) ? sel : [sel];
      const created = await api.importFiles(paths, project.id);
      toast(`已将 ${created.length} 个文件导入「${project.name}」，正在后台转写`);
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const exportProjectMd = async () => {
    try {
      const md = await api.exportProjectMarkdown(project.id);
      const path = await save({
        defaultPath: `${safeStem(project.name)}_项目总览与台账.md`,
        filters: [{ name: "Markdown", extensions: ["md"] }],
      });
      if (!path) return;
      await api.saveTextFile(path, md);
      toast("已导出整项目 Markdown");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  /** 发送跨会议提问：由 App 层托管跨项目单飞态，失败时回填原问题至输入框 */
  const sendQuestion = useCallback(
    async (q?: string) => {
      const text = (q ?? question).trim();
      if (!text || askingProject) return;
      const fromInput = q === undefined;
      if (fromInput) {
        setQuestion("");
      }
      let ok = false;
      try {
        ok = await onAskProject(project.id, text);
      } catch {
        ok = false;
      }
      if (!ok && mountedRef.current) {
        setQuestion((cur) => (cur.trim() ? cur : text));
      }
    },
    [project.id, question, askingProject, onAskProject],
  );

  /** 生成项目报告：由 App 层托管跨项目单飞态，成功返回新报告后自动打开预览 */
  const generateReport = useCallback(
    async (kind: string, instruction?: string): Promise<boolean> => {
      if (generatingReportKind) return false;
      let report: ProjectReport | null = null;
      try {
        report = await onGenerateProjectReport(project.id, kind, instruction);
      } catch {
        report = null;
      }
      if (report) {
        if (mountedRef.current) {
          setActiveReportId(report.id);
        }
        return true;
      }
      return false;
    },
    [project.id, generatingReportKind, onGenerateProjectReport],
  );

  const isAssistantTab = tab === "assistant";

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* 顶部项目头部：独立顶部拖拽条恢复 macOS 窗口拖动，避免遮挡下方按钮 */}
      <header className="relative z-20 shrink-0 border-b border-line px-6 pb-0 pt-10 lg:px-8 lg:pt-11">
        <div data-tauri-drag-region className="absolute inset-x-0 top-0 h-9" />
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2.5">
              <span className="h-3.5 w-3.5 shrink-0 rounded-full" style={{ background: project.color }} />
              <h1 className="truncate text-[21px] font-semibold lg:text-[22px]">{project.name}</h1>
              {project.archived && (
                <span className="shrink-0 rounded-full bg-hover px-2 py-0.5 text-[11px] text-muted">已归档</span>
              )}
            </div>
            {project.description ? (
              <p className="mt-1 line-clamp-2 max-w-2xl text-[13px] leading-relaxed text-muted">
                {project.description}
              </p>
            ) : (
              <button
                type="button"
                onClick={() => setTab("config")}
                className="mt-1 text-[12.5px] text-faint hover:text-accent"
              >
                + 添加项目背景、术语词表与常驻成员，让 AI 更懂你的项目
              </button>
            )}
            <div className="mt-2 flex flex-wrap items-center gap-2 text-[12px] text-muted">
              <span className="rounded-full bg-hover/80 px-2.5 py-0.5 tabular-nums">
                {transcripts.length} 场会议
                {totalSecs > 0 ? ` · ${fmtDuration(totalSecs)}` : ""}
              </span>
              <span className="rounded-full bg-hover/80 px-2.5 py-0.5 tabular-nums">
                待办 {openTasks.length} 进行中 / {doneTasks.length} 已完成
              </span>
              <span className="rounded-full bg-hover/80 px-2.5 py-0.5 tabular-nums">
                {project.decisions.length} 条决策
              </span>
              {project.glossary.length > 0 && (
                <span className="rounded-full bg-hover/80 px-2.5 py-0.5 tabular-nums">
                  {project.glossary.length} 个术语
                </span>
              )}
            </div>
          </div>

          <div className="flex shrink-0 flex-wrap items-center gap-2 pt-0.5">
            <button
              type="button"
              onClick={() => onStartRecordInProject(project.id)}
              className="flex items-center gap-1.5 rounded-xl bg-accent px-3.5 py-2 text-[13px] font-medium text-white shadow-sm hover:opacity-90"
            >
              <Mic size={14} /> 在此项目录音
            </button>
            <button
              type="button"
              onClick={importIntoProject}
              className="flex items-center gap-1.5 rounded-xl border border-line bg-panel px-3 py-2 text-[13px] text-text hover:bg-hover"
            >
              <Upload size={14} className="text-muted" /> 导入文件
            </button>
            <button
              type="button"
              onClick={exportProjectMd}
              title="导出整个项目的总览、待办、决策与时间线为 Markdown"
              className="flex items-center gap-1.5 rounded-xl border border-line bg-panel px-3 py-2 text-[13px] text-muted hover:bg-hover hover:text-text"
            >
              <Download size={14} /> 导出
            </button>
          </div>
        </div>

        {/* 4 个工作流 Tab：窄窗横向滚动不换行挤压 */}
        <nav className="mt-3.5 flex gap-5 overflow-x-auto whitespace-nowrap text-[13px]">
          {(
            [
              ["overview", "总览与时间线", Layers],
              ["ledger", `待办与决策 · ${openTasks.length + project.decisions.length}`, CheckSquare],
              ["assistant", "AI 对话与报告", MessageSquareText],
              ["config", "工作流设置", Settings2],
            ] as [ProjectTab, string, typeof Layers][]
          ).map(([k, label, Icon]) => (
            <button
              key={k}
              type="button"
              onClick={() => setTab(k)}
              className={`-mb-px flex shrink-0 items-center gap-1.5 border-b-2 pb-2.5 transition-colors ${
                tab === k ? "border-accent font-medium text-text" : "border-transparent text-muted hover:text-text"
              }`}
            >
              <Icon size={14} />
              <span>{label}</span>
              {k === "assistant" && (askingProject || generatingReportKind) && (
                <Loader2 size={11.5} className="animate-spin text-accent" />
              )}
            </button>
          ))}
        </nav>
      </header>

      {/* 内容区：AssistantTab 采用弹性视口铺满消除双重滚动条；其余 Tab 正常纵向滚动 */}
      {isAssistantTab ? (
        <div className="flex min-h-0 flex-1 flex-col overflow-hidden px-6 py-4 lg:px-8 lg:py-5">
          <AssistantTab
            project={project}
            transcripts={transcripts}
            allTranscriptIds={allTranscriptIds}
            llmConfigured={llmConfigured}
            citeTargets={citeTargets}
            onCiteClick={handleCiteClick}
            setView={setView}
            question={question}
            setQuestion={setQuestion}
            asking={askingProject}
            onSendQuestion={sendQuestion}
            generatingKind={generatingReportKind}
            onGenerateReport={generateReport}
            activeReportId={activeReportId}
            setActiveReportId={setActiveReportId}
          />
        </div>
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto px-6 py-5 lg:px-8 lg:py-6">
          <div className="mx-auto max-w-5xl">
            {tab === "overview" && (
              <OverviewTab
                project={project}
                transcripts={transcripts}
                inboxTranscripts={inboxTranscripts}
                syncedCount={syncedCount}
                llmConfigured={llmConfigured}
                progress={progress}
                citeTargets={citeTargets}
                onCiteClick={handleCiteClick}
                setView={setView}
                onGoTab={setTab}
                onStartRecord={() => onStartRecordInProject(project.id)}
                onImport={importIntoProject}
              />
            )}
            {tab === "ledger" && (
              <LedgerTab
                project={project}
                allTranscriptIds={allTranscriptIds}
                setView={setView}
              />
            )}
            {tab === "config" && (
              <ConfigTab
                project={project}
                settings={settings}
                meetingCount={transcripts.length}
                onDeleted={onProjectDeleted}
              />
            )}
          </div>
        </div>
      )}
    </div>
  );
}

// ============================================================
// Tab 1: 总览与时间线（工作流管线 + 滚动总览 + 关联会议）
// ============================================================

function OverviewTab({
  project,
  transcripts,
  inboxTranscripts,
  syncedCount,
  llmConfigured,
  progress,
  citeTargets,
  onCiteClick,
  setView,
  onGoTab,
  onStartRecord,
  onImport,
}: {
  project: Project;
  transcripts: Transcript[];
  inboxTranscripts: Transcript[];
  syncedCount: number;
  llmConfigured: boolean;
  progress: Record<string, number>;
  citeTargets: CiteTarget[];
  onCiteClick: (transcriptId: string, seekTo?: number) => void;
  setView: (v: View) => void;
  onGoTab: (t: ProjectTab) => void;
  onStartRecord: () => void;
  onImport: () => void;
}) {
  const [refreshing, setRefreshing] = useState(false);
  const [savingOv, setSavingOv] = useState(false);
  const [editingOv, setEditingOv] = useState(false);
  const [ovDraft, setOvDraft] = useState("");
  const [pickInbox, setPickInbox] = useState(false);
  const [syncingAll, setSyncingAll] = useState(false);
  const [syncingTids, setSyncingTids] = useState<Record<string, boolean>>({});
  const syncingTidsRef = useRef<Set<string>>(new Set());
  const [undoingTid, setUndoingTid] = useState<string | null>(null);
  const [expandedErrIds, setExpandedErrIds] = useState<Record<string, boolean>>({});

  // 未归类会议清空时自动关闭下拉菜单，防止后续状态残留自动弹出
  useEffect(() => {
    if (inboxTranscripts.length === 0 && pickInbox) {
      setPickInbox(false);
    }
  }, [inboxTranscripts.length, pickInbox]);

  // 关联未归类下拉菜单支持 Escape 关闭
  useEffect(() => {
    if (!pickInbox) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setPickInbox(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [pickInbox]);

  // 筛选可一键同步的未沉淀会议（仅限已完成转写、有文本片段、未 synced 且未 extracting，与后端保持一致）
  const unsyncedTranscripts = useMemo(
    () =>
      transcripts.filter(
        (t) =>
          t.status === "done" &&
          t.segments.length > 0 &&
          t.workflow_status !== "synced" &&
          t.workflow_status !== "extracting",
      ),
    [transcripts],
  );

  // 为每场会议索引其最近一次可撤销的台账沉淀批次
  const latestBatchByTid = useMemo(() => {
    const map = new Map<string, ProjectSyncBatch>();
    for (const batch of project.sync_batches ?? []) {
      const existing = map.get(batch.transcript_id);
      if (!existing || batch.created_at >= existing.created_at) {
        map.set(batch.transcript_id, batch);
      }
    }
    return map;
  }, [project.sync_batches]);

  const doRefreshOverview = async () => {
    if (refreshing || editingOv) return;
    setRefreshing(true);
    try {
      await api.refreshProjectOverview(project.id);
      toast("项目滚动总览已更新");
    } catch (e) {
      toast(String(e), "error");
    } finally {
      setRefreshing(false);
    }
  };

  const saveOverview = async () => {
    if (savingOv) return;
    setSavingOv(true);
    try {
      await api.updateProjectOverview(project.id, ovDraft);
      setEditingOv(false);
      toast("已保存总览修改");
    } catch (e) {
      toast(String(e), "error");
    } finally {
      setSavingOv(false);
    }
  };

  const attachFromInbox = async (tid: string) => {
    try {
      await api.assignTranscriptProject(tid, project.id);
      toast("已将会议关联到本项目");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  /** 单场会议手动触发台账沉淀：严格依据后端受理状态反馈，绝不虚假提示成功 */
  const syncSingleTranscript = async (tid: string) => {
    if (syncingTidsRef.current.has(tid)) return;
    syncingTidsRef.current.add(tid);
    setSyncingTids((prev) => ({ ...prev, [tid]: true }));
    try {
      const res = await api.syncTranscriptToProject(tid);
      if (res.status === "queued") {
        toast("正在提取并同步到项目台账…");
      } else if (res.status === "already_running") {
        toast(res.message?.trim() || "该会议已有后台任务正在处理中，请稍候");
      } else {
        toast(res.message?.trim() || "暂无法沉淀该会议到项目台账", "error");
      }
    } catch (e) {
      toast(String(e), "error");
    } finally {
      syncingTidsRef.current.delete(tid);
      setSyncingTids((prev) => {
        if (!prev[tid]) return prev;
        const next = { ...prev };
        delete next[tid];
        return next;
      });
    }
  };

  /** 批量沉淀全部未同步会议：消费 BatchSyncResult 精确区分入队数与后台处理中跳过数 */
  const syncAllUnsynced = async () => {
    if (syncingAll || unsyncedTranscripts.length === 0) return;
    setSyncingAll(true);
    try {
      const res = await api.syncAllProjectTranscripts(project.id);
      if (res.queued > 0) {
        const skipped: string[] = [];
        if (res.skipped_running > 0) skipped.push(`${res.skipped_running} 场已在后台处理中`);
        if (res.skipped_ineligible > 0) skipped.push(`${res.skipped_ineligible} 场暂不满足沉淀条件`);
        toast(
          skipped.length > 0
            ? `已排队 ${res.queued} 场会议沉淀（跳过：${skipped.join("，")}）`
            : `已排队 ${res.queued} 场会议沉淀`,
        );
      } else if (res.skipped_running > 0) {
        toast("相关会议均已在后台处理中");
      } else {
        toast("当前没有可沉淀的未同步会议");
      }
    } catch (e) {
      toast(String(e), "error");
    } finally {
      setSyncingAll(false);
    }
  };

  const undoSync = async (tid: string) => {
    if (undoingTid) return;
    setUndoingTid(tid);
    try {
      await api.undoProjectSync(project.id, tid);
      toast("已撤销该会议的台账沉淀");
    } catch (e) {
      toast(String(e), "error");
    } finally {
      setUndoingTid(null);
    }
  };

  const stages = [
    {
      step: "1",
      title: "采集导入",
      desc: `${transcripts.length} 场录音/文件`,
      active: transcripts.length > 0,
      onClick: onStartRecord,
    },
    {
      step: "2",
      title: "术语转写",
      desc:
        project.glossary.length || project.members.length
          ? `${project.glossary.length} 词 · ${project.members.length} 成员`
          : "未设词表（点此配置）",
      active: project.glossary.length > 0 || project.members.length > 0,
      onClick: () => onGoTab("config"),
    },
    {
      step: "3",
      title: "上下文纪要",
      desc: project.workflow.summary_prompt.trim() ? "项目专属模板" : "继承全局 + 背景注入",
      active: transcripts.some((t) => !!t.summary),
      onClick: () => onGoTab("config"),
    },
    {
      step: "4",
      title: "台账沉淀",
      desc: `${project.workflow.auto_extract ? "自动" : "手动"} · 已同步 ${syncedCount} 场`,
      active: syncedCount > 0 || project.tasks.length > 0 || project.decisions.length > 0,
      onClick: () => onGoTab("ledger"),
    },
    {
      step: "5",
      title: "滚动总览 & 问答",
      desc: project.overview_updated_at ? `更新于 ${fmtShortDate(project.overview_updated_at)}` : "待生成全景",
      active: !!project.overview,
      onClick: () => onGoTab("assistant"),
    },
  ];

  return (
    <div className="space-y-6">
      {/* 5 步工作流可视化状态条：grid-cols-2 xl:grid-cols-5 适配 880px 最小窗口 */}
      <section className="rounded-2xl border border-line bg-panel p-4 shadow-[0_1px_2px_rgba(0,0,0,0.02)]">
        <div className="mb-2.5 flex items-center justify-between">
          <span className="flex items-center gap-1.5 text-[12px] font-medium text-muted">
            <GitBranch size={13.5} className="text-accent" />
            项目工作流管线
          </span>
          <button
            type="button"
            onClick={() => onGoTab("config")}
            className="text-[11.5px] text-faint hover:text-accent"
          >
            自定义流水线 →
          </button>
        </div>
        <div className="grid grid-cols-2 gap-2 xl:grid-cols-5">
          {stages.map((s, idx) => (
            <button
              key={s.step}
              type="button"
              onClick={s.onClick}
              className="group relative flex flex-col rounded-xl border border-line bg-bg/60 p-2.5 text-left transition-colors hover:border-accent/50 hover:bg-hover/40"
            >
              <div className="flex items-center gap-1.5">
                <span
                  className={`flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded-full text-[10.5px] font-semibold ${
                    s.active ? "bg-accent text-white" : "bg-line text-muted"
                  }`}
                >
                  {s.step}
                </span>
                <span className="truncate text-[12.5px] font-medium text-text">{s.title}</span>
                {idx < stages.length - 1 && (
                  <ArrowRight size={11} className="ml-auto hidden shrink-0 text-faint xl:block" />
                )}
              </div>
              <span className="mt-1 truncate text-[11px] text-faint">{s.desc}</span>
            </button>
          ))}
        </div>
      </section>

      {/* 项目滚动总览 */}
      <section className="rounded-2xl border border-line bg-panel p-5 shadow-[0_1px_2px_rgba(0,0,0,0.02)]">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="flex items-center gap-1.5 text-[15px] font-semibold">
              <Sparkles size={15} className="text-accent" />
              项目滚动总览
            </h2>
            <p className="mt-0.5 text-[12px] text-faint">
              综合历次会议纪要、待办进度与关键决策生成的当前全景图
              {project.overview_updated_at ? ` · 上次更新 ${fmtDate(project.overview_updated_at)}` : ""}
            </p>
          </div>
          <div className="flex items-center gap-1.5">
            {project.overview && !editingOv && (
              <>
                <button
                  type="button"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(project.overview ?? "");
                      toast("已复制项目总览");
                    } catch (e) {
                      toast(String(e), "error");
                    }
                  }}
                  className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-[12px] text-muted hover:bg-hover hover:text-text"
                >
                  <Copy size={12.5} /> 复制
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setOvDraft(project.overview ?? "");
                    setEditingOv(true);
                  }}
                  className="flex items-center gap-1 rounded-lg px-2.5 py-1.5 text-[12px] text-muted hover:bg-hover hover:text-text"
                >
                  <Pencil size={12.5} /> 编辑
                </button>
              </>
            )}
            <button
              type="button"
              disabled={
                refreshing ||
                editingOv ||
                (transcripts.length === 0 && project.tasks.length === 0 && project.decisions.length === 0)
              }
              title={editingOv ? "请先保存或取消当前总览编辑" : undefined}
              onClick={doRefreshOverview}
              className="flex items-center gap-1.5 rounded-lg border border-line px-3 py-1.5 text-[12.5px] font-medium hover:bg-hover disabled:opacity-45"
            >
              {refreshing ? <Loader2 size={13} className="animate-spin text-accent" /> : <RefreshCw size={13} />}
              {project.overview ? "刷新总览" : "生成项目总览"}
            </button>
          </div>
        </div>

        <div className="mt-4">
          {editingOv ? (
            <div>
              <textarea
                value={ovDraft}
                onChange={(e) => setOvDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Escape" && !isImeComposing(e)) {
                    e.preventDefault();
                    setEditingOv(false);
                  }
                }}
                rows={14}
                autoFocus
                className="field font-mono text-[13px] leading-relaxed"
              />
              <div className="mt-2.5 flex justify-end gap-2">
                <button
                  type="button"
                  disabled={savingOv}
                  onClick={() => setEditingOv(false)}
                  className="rounded-lg px-3 py-1.5 text-[12.5px] text-muted hover:bg-hover"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={savingOv}
                  onClick={saveOverview}
                  className="flex items-center gap-1 rounded-lg bg-accent px-3.5 py-1.5 text-[12.5px] text-white disabled:opacity-50"
                >
                  {savingOv && <Loader2 size={12} className="animate-spin" />}
                  保存总览
                </button>
              </div>
            </div>
          ) : project.overview ? (
            <MarkdownBlock
              content={project.overview}
              targets={citeTargets}
              onCiteClick={onCiteClick}
              className="prose-summary selectable border-t border-line pt-4 text-[14px]"
            />
          ) : (
            <div className="rounded-xl border border-dashed border-line bg-bg/50 px-5 py-8 text-center">
              <p className="text-[13px] text-muted">
                {transcripts.length > 0
                  ? "已有会议记录，点击右上角「生成项目总览」即可汇总跨会议当前全景。"
                  : "先在此项目录一场会议、导入音视频，或关联已有的未归类记录，即可启动完整工作流。"}
              </p>
              {!llmConfigured && transcripts.length > 0 && (
                <button
                  type="button"
                  onClick={() => setView({ kind: "settings" })}
                  className="mt-2.5 inline-flex items-center gap-1 text-[12px] text-accent hover:underline"
                >
                  尚未配置 AI 模型？前往「设置 → AI 总结」配置 →
                </button>
              )}
              {transcripts.length === 0 && (
                <div className="mt-4 flex justify-center gap-2">
                  <button
                    type="button"
                    onClick={onStartRecord}
                    className="flex items-center gap-1.5 rounded-lg bg-accent px-3.5 py-1.5 text-[12.5px] text-white"
                  >
                    <Mic size={13} /> 立即录音
                  </button>
                  <button
                    type="button"
                    onClick={onImport}
                    className="flex items-center gap-1.5 rounded-lg border border-line bg-panel px-3.5 py-1.5 text-[12.5px] hover:bg-hover"
                  >
                    <Upload size={13} /> 导入音视频
                  </button>
                </div>
              )}
            </div>
          )}
        </div>
      </section>

      {/* 关联会议时间线 */}
      <section>
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-[15px] font-semibold">会议时间线（{transcripts.length}）</h2>
          <div className="relative flex flex-wrap items-center gap-2">
            {unsyncedTranscripts.length > 0 && (
              <button
                type="button"
                disabled={syncingAll}
                onClick={syncAllUnsynced}
                className="flex items-center gap-1.5 rounded-lg border border-accent/35 bg-accent-soft/60 px-2.5 py-1 text-[12px] font-medium text-accent hover:bg-accent-soft disabled:opacity-50"
              >
                {syncingAll ? <Loader2 size={12.5} className="animate-spin" /> : <Sparkles size={12.5} />}
                一键沉淀全部未同步会议 ({unsyncedTranscripts.length})
              </button>
            )}
            {inboxTranscripts.length > 0 && (
              <>
                <button
                  type="button"
                  onClick={() => setPickInbox((v) => !v)}
                  aria-expanded={pickInbox}
                  className="flex items-center gap-1 rounded-lg border border-line bg-panel px-2.5 py-1 text-[12px] text-muted hover:bg-hover hover:text-text"
                >
                  <Plus size={12.5} /> 关联未归类记录 ({inboxTranscripts.length})
                </button>
                {pickInbox && (
                  <>
                    <div className="fixed inset-0 z-20" onClick={() => setPickInbox(false)} />
                    <div className="absolute right-0 top-8 z-30 max-h-64 w-72 overflow-y-auto rounded-xl border border-line bg-panel p-1.5 shadow-xl">
                      <div className="px-2 py-1 text-[11px] font-medium text-faint">
                        点击将未归类记录加入本项目（Esc 关闭）
                      </div>
                      {inboxTranscripts.map((it) => (
                        <button
                          key={it.id}
                          type="button"
                          onClick={() => attachFromInbox(it.id)}
                          className="flex w-full items-center justify-between gap-2 rounded-lg px-2 py-1.5 text-left text-[12.5px] hover:bg-hover"
                        >
                          <span className="truncate">{it.title}</span>
                          <span className="shrink-0 text-[11px] text-faint">{fmtShortDate(it.created_at)}</span>
                        </button>
                      ))}
                    </div>
                  </>
                )}
              </>
            )}
          </div>
        </div>

        {transcripts.length === 0 ? (
          <div className="rounded-2xl border border-dashed border-line px-6 py-10 text-center text-[13px] text-faint">
            拖入任意音视频文件到此窗口，将自动归属到「{project.name}」并启动转写与沉淀。
          </div>
        ) : (
          <div className="relative space-y-3 pl-5 before:absolute before:bottom-3 before:left-[7px] before:top-3 before:w-px before:bg-line">
            {transcripts.map((t) => {
              const busy = isBusy(t.status);
              const extracting = t.workflow_status === "extracting";
              const submittingSync = !!syncingTids[t.id];
              const syncBusy = extracting || submittingSync;
              const batch = latestBatchByTid.get(t.id);
              const errExpanded = !!expandedErrIds[t.id];
              const batchSummary = batch
                ? `本次沉淀：+${batch.added_task_ids.length} 待办 · 完成 ${batch.completed_task_ids.length} 项 · +${batch.added_decision_ids.length} 决策`
                : "";

              return (
                <div
                  key={t.id}
                  onClick={() => setView({ kind: "transcript", id: t.id })}
                  className="group relative cursor-pointer rounded-2xl border border-line bg-panel p-4 transition-colors hover:border-accent/40 hover:bg-hover/30"
                >
                  <span
                    className="absolute -left-[18px] top-5 h-2.5 w-2.5 rounded-full border-2 border-bg"
                    style={{
                      background:
                        t.workflow_status === "synced"
                          ? project.color
                          : t.workflow_status === "error"
                            ? "var(--danger)"
                            : "var(--faint)",
                    }}
                  />
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        {t.source === "recording" ? (
                          <Mic size={13.5} className="shrink-0 text-faint" />
                        ) : (
                          <FileAudio size={13.5} className="shrink-0 text-faint" />
                        )}
                        <span className="truncate text-[14.5px] font-semibold group-hover:text-accent">
                          {t.title}
                        </span>
                      </div>
                      <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[12px] text-faint">
                        <span>{fmtDate(t.created_at)}</span>
                        {t.duration > 0 && <span>· {fmtDuration(t.duration)}</span>}
                        {t.speakers.length > 0 && (
                          <span>· {t.speakers.map((s) => s.name).join("、")}</span>
                        )}
                      </div>
                    </div>

                    <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                      {busy && (
                        <span className="flex items-center gap-1 rounded-full bg-accent-soft px-2.5 py-0.5 text-[11.5px] text-accent">
                          <Loader2 size={11} className="animate-spin" />
                          {STATUS_LABEL[t.status]}
                          {t.status === "transcribing" && progress[t.id] != null ? ` ${progress[t.id]}%` : ""}
                        </span>
                      )}
                      {!busy && !extracting && batch && (
                        <button
                          type="button"
                          disabled={undoingTid === t.id}
                          title={`撤销该会议的最近一次沉淀（${batchSummary}）`}
                          onClick={(e) => {
                            e.stopPropagation();
                            undoSync(t.id);
                          }}
                          className="flex items-center gap-1 rounded-full border border-line bg-bg px-2 py-0.5 text-[11px] text-muted transition-colors hover:border-danger/40 hover:text-danger disabled:opacity-45"
                        >
                          {undoingTid === t.id ? (
                            <Loader2 size={10.5} className="animate-spin" />
                          ) : (
                            <Undo2 size={10.5} />
                          )}
                          撤销沉淀
                        </button>
                      )}
                      {!busy && t.segments.length > 0 && (
                        <button
                          type="button"
                          disabled={syncBusy}
                          title={
                            t.workflow_error
                              ? `沉淀失败：${t.workflow_error}`
                              : t.workflow_status === "synced"
                                ? "重新提取并增量同步到项目台账"
                                : "从本场会议提取待办与决策到项目台账"
                          }
                          onClick={(e) => {
                            e.stopPropagation();
                            syncSingleTranscript(t.id);
                          }}
                          className={`flex items-center gap-1 rounded-full px-2.5 py-0.5 text-[11.5px] transition-colors ${
                            syncBusy
                              ? "bg-accent-soft text-accent"
                              : t.workflow_status === "synced"
                                ? "bg-ok/10 text-ok hover:bg-ok/15"
                                : t.workflow_status === "error"
                                  ? "bg-danger/10 text-danger hover:bg-danger/15"
                                  : "bg-hover text-muted hover:text-accent"
                          }`}
                        >
                          {syncBusy ? (
                            <>
                              <Loader2 size={11} className="animate-spin" /> 沉淀中
                            </>
                          ) : t.workflow_status === "synced" ? (
                            <>
                              <CheckCircle2 size={11} /> 已沉淀
                            </>
                          ) : t.workflow_status === "error" ? (
                            <>
                              <AlertCircle size={11} /> 重试沉淀
                            </>
                          ) : (
                            <>
                              <GitBranch size={11} /> 沉淀台账
                            </>
                          )}
                        </button>
                      )}
                    </div>
                  </div>

                  {/* 透明化展示沉淀报错原因，支持折叠/展开详情 */}
                  {t.workflow_error && (
                    <div
                      onClick={(e) => e.stopPropagation()}
                      className="mt-2 rounded-lg border border-danger/25 bg-danger/5 px-2.5 py-1.5 text-[12px] text-danger"
                    >
                      <div className="flex items-start justify-between gap-2">
                        <button
                          type="button"
                          onClick={() =>
                            setExpandedErrIds((prev) => ({ ...prev, [t.id]: !prev[t.id] }))
                          }
                          className="flex min-w-0 flex-1 items-start gap-1 text-left"
                        >
                          {errExpanded ? (
                            <ChevronDown size={13} className="mt-0.5 shrink-0" />
                          ) : (
                            <ChevronRight size={13} className="mt-0.5 shrink-0" />
                          )}
                          <span className={errExpanded ? "break-all whitespace-pre-wrap" : "truncate"}>
                            沉淀失败：{t.workflow_error}
                          </span>
                        </button>
                        {!llmConfigured && (
                          <button
                            type="button"
                            onClick={() => setView({ kind: "settings" })}
                            className="shrink-0 font-medium underline hover:opacity-80"
                          >
                            去配置 AI
                          </button>
                        )}
                      </div>
                    </div>
                  )}

                  {t.progress_note && (
                    <p className="mt-2 rounded-lg bg-bg/80 px-3 py-1.5 text-[12.5px] leading-relaxed text-text">
                      <span className="mr-1.5 font-medium text-accent">进展</span>
                      {t.progress_note}
                    </p>
                  )}
                  {!t.progress_note && t.summary && (
                    <p className="mt-2 line-clamp-2 text-[12.5px] leading-relaxed text-muted">
                      {t.summary.replace(/^#+.*$/gm, "").trim()}
                    </p>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
}

// ============================================================
// Tab 2: 待办与决策台账
// ============================================================

const ASSIGNEE_ALL = "__all__";
const ASSIGNEE_UNASSIGNED = "__unassigned__";

function LedgerTab({
  project,
  allTranscriptIds,
  setView,
}: {
  project: Project;
  allTranscriptIds: Set<string>;
  setView: (v: View) => void;
}) {
  const [filter, setFilter] = useState<"todo" | "all" | "done">("todo");
  const [assigneeFilter, setAssigneeFilter] = useState<string>(ASSIGNEE_ALL);
  const [searchQuery, setSearchQuery] = useState("");

  const [taskTitle, setTaskTitle] = useState("");
  const [taskAssignee, setTaskAssignee] = useState("");
  const [taskDue, setTaskDue] = useState("");
  const [editTaskId, setEditTaskId] = useState<string | null>(null);
  const [editTaskDraft, setEditTaskDraft] = useState({ title: "", assignee: "", due: "" });

  const [decContent, setDecContent] = useState("");
  const [decRationale, setDecRationale] = useState("");
  const [editDecId, setEditDecId] = useState<string | null>(null);
  const [editDecDraft, setEditDecDraft] = useState({ content: "", rationale: "" });

  const delTaskConfirm = useAutoResetConfirm<string>(3000);
  const delDecConfirm = useAutoResetConfirm<string>(3000);

  // 构建负责人快捷筛选项（项目常驻成员优先，补充任务中已有但未在成员表中的负责人）
  const assigneeOptions = useMemo(() => {
    const names: string[] = [];
    const seen = new Set<string>();
    for (const m of project.members) {
      const n = m.name.trim();
      if (n && !seen.has(n)) {
        seen.add(n);
        names.push(n);
      }
    }
    for (const t of project.tasks) {
      const n = t.assignee?.trim();
      if (n && !seen.has(n)) {
        seen.add(n);
        names.push(n);
      }
    }
    return names;
  }, [project.members, project.tasks]);

  // 若选中的负责人已不存在（如成员被删除或任务改派），安全回退为「全部」
  useEffect(() => {
    if (
      assigneeFilter !== ASSIGNEE_ALL &&
      assigneeFilter !== ASSIGNEE_UNASSIGNED &&
      !assigneeOptions.includes(assigneeFilter)
    ) {
      setAssigneeFilter(ASSIGNEE_ALL);
    }
  }, [assigneeFilter, assigneeOptions]);

  const normalizedQuery = searchQuery.trim().toLowerCase();

  const visibleTasks = useMemo(() => {
    return project.tasks.filter((t) => {
      if (filter === "todo" && t.status === "done") return false;
      if (filter === "done" && t.status !== "done") return false;
      if (assigneeFilter === ASSIGNEE_UNASSIGNED) {
        if (t.assignee && t.assignee.trim()) return false;
      } else if (assigneeFilter !== ASSIGNEE_ALL) {
        if ((t.assignee?.trim() ?? "") !== assigneeFilter) return false;
      }
      if (normalizedQuery) {
        const hay = `${t.title} ${t.assignee ?? ""} ${t.due ?? ""} ${t.source_title ?? ""} ${t.completed_by_title ?? ""}`.toLowerCase();
        if (!hay.includes(normalizedQuery)) return false;
      }
      return true;
    });
  }, [project.tasks, filter, assigneeFilter, normalizedQuery]);

  const visibleDecisions = useMemo(() => {
    if (!normalizedQuery) return project.decisions;
    return project.decisions.filter((d) => {
      const hay = `${d.content} ${d.rationale ?? ""} ${d.source_title ?? ""}`.toLowerCase();
      return hay.includes(normalizedQuery);
    });
  }, [project.decisions, normalizedQuery]);

  const blockImeEnter = (e: React.KeyboardEvent) => {
    if (e.key === "Enter" && isImeComposing(e)) {
      e.preventDefault();
    }
  };

  const addTask = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!taskTitle.trim()) return;
    try {
      await api.addProjectTask(project.id, taskTitle.trim(), taskAssignee.trim() || null, taskDue.trim() || null);
      setTaskTitle("");
      setTaskAssignee("");
      setTaskDue("");
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const toggleTask = async (t: ProjectTask, feedback?: string) => {
    try {
      await api.updateProjectTask(project.id, t.id, { status: t.status === "done" ? "todo" : "done" });
      if (feedback) toast(feedback);
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const saveEditTask = async (taskId: string) => {
    if (!editTaskDraft.title.trim()) return;
    try {
      await api.updateProjectTask(project.id, taskId, {
        title: editTaskDraft.title.trim(),
        assignee: editTaskDraft.assignee.trim(),
        due: editTaskDraft.due.trim(),
      });
      setEditTaskId(null);
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const deleteTask = async (taskId: string) => {
    try {
      await api.deleteProjectTask(project.id, taskId);
      delTaskConfirm.clear();
      toast("已删除待办");
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const addDecision = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!decContent.trim()) return;
    try {
      await api.addProjectDecision(project.id, decContent.trim(), decRationale.trim() || null);
      setDecContent("");
      setDecRationale("");
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const saveEditDecision = async (decisionId: string) => {
    if (!editDecDraft.content.trim()) return;
    try {
      await api.updateProjectDecision(project.id, decisionId, {
        content: editDecDraft.content.trim(),
        rationale: editDecDraft.rationale.trim(),
      });
      setEditDecId(null);
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const deleteDecision = async (decisionId: string) => {
    try {
      await api.deleteProjectDecision(project.id, decisionId);
      delDecConfirm.clear();
      toast("已删除决策");
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const handleTaskEditKeyDown = (e: React.KeyboardEvent, taskId: string) => {
    if (isImeComposing(e)) return;
    if (e.key === "Enter") {
      e.preventDefault();
      saveEditTask(taskId);
    } else if (e.key === "Escape") {
      e.preventDefault();
      setEditTaskId(null);
    }
  };

  const handleDecisionEditKeyDown = (e: React.KeyboardEvent, decId: string) => {
    if (isImeComposing(e)) return;
    if (e.key === "Enter") {
      e.preventDefault();
      saveEditDecision(decId);
    } else if (e.key === "Escape") {
      e.preventDefault();
      setEditDecId(null);
    }
  };

  const todoCount = project.tasks.filter((t) => t.status !== "done").length;
  const doneCount = project.tasks.filter((t) => t.status === "done").length;
  const hasActiveFilter = assigneeFilter !== ASSIGNEE_ALL || normalizedQuery.length > 0;

  return (
    <div className="space-y-4">
      {/* 顶部跨台账搜索与负责人筛选条 */}
      <div className="flex flex-wrap items-center gap-2.5 rounded-2xl border border-line bg-panel px-4 py-3">
        <div className="relative min-w-[200px] flex-1">
          <Search size={14} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-faint" />
          <input
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape" && !isImeComposing(e)) {
                setSearchQuery("");
              }
            }}
            placeholder="搜索待办标题、负责人、截止时间或决策…"
            className="field !py-1.5 !pl-8 !pr-7 text-[12.5px]"
          />
          {searchQuery && (
            <button
              type="button"
              onClick={() => setSearchQuery("")}
              aria-label="清空搜索"
              className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-0.5 text-faint hover:text-text"
            >
              <X size={13} />
            </button>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1.5 text-[12px]">
          <span className="text-[11.5px] text-faint">负责人：</span>
          <button
            type="button"
            onClick={() => setAssigneeFilter(ASSIGNEE_ALL)}
            className={`rounded-full px-2.5 py-0.5 transition-colors ${
              assigneeFilter === ASSIGNEE_ALL
                ? "bg-accent text-white"
                : "bg-hover/80 text-muted hover:text-text"
            }`}
          >
            全部
          </button>
          {assigneeOptions.map((name) => (
            <button
              key={name}
              type="button"
              onClick={() => setAssigneeFilter((cur) => (cur === name ? ASSIGNEE_ALL : name))}
              className={`max-w-[120px] truncate rounded-full px-2.5 py-0.5 transition-colors ${
                assigneeFilter === name
                  ? "bg-accent text-white"
                  : "bg-hover/80 text-muted hover:text-text"
              }`}
            >
              {name}
            </button>
          ))}
          <button
            type="button"
            onClick={() =>
              setAssigneeFilter((cur) => (cur === ASSIGNEE_UNASSIGNED ? ASSIGNEE_ALL : ASSIGNEE_UNASSIGNED))
            }
            className={`rounded-full px-2.5 py-0.5 transition-colors ${
              assigneeFilter === ASSIGNEE_UNASSIGNED
                ? "bg-accent text-white"
                : "bg-hover/80 text-muted hover:text-text"
            }`}
          >
            未分配
          </button>
          {hasActiveFilter && (
            <button
              type="button"
              onClick={() => {
                setAssigneeFilter(ASSIGNEE_ALL);
                setSearchQuery("");
              }}
              className="rounded-full px-2 py-0.5 text-[11.5px] text-accent hover:bg-accent-soft/60"
            >
              重置筛选
            </button>
          )}
        </div>
      </div>

      <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
        {/* 左侧：项目待办追踪 */}
        <section className="rounded-2xl border border-line bg-panel p-5 lg:col-span-7">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="text-[15px] font-semibold">项目待办追踪</h2>
            <div className="flex rounded-lg bg-hover/80 p-0.5 text-[12px]">
              {(
                [
                  ["todo", `进行中 (${todoCount})`],
                  ["all", `全部 (${project.tasks.length})`],
                  ["done", `已完成 (${doneCount})`],
                ] as ["todo" | "all" | "done", string][]
              ).map(([k, label]) => (
                <button
                  key={k}
                  type="button"
                  onClick={() => setFilter(k)}
                  className={`rounded-md px-2.5 py-1 transition-colors ${
                    filter === k ? "bg-panel font-medium text-text shadow-xs" : "text-muted hover:text-text"
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          {/* 快速新建待办 */}
          <form onSubmit={addTask} className="mt-4 space-y-2 rounded-xl bg-bg/70 p-3">
            <input
              value={taskTitle}
              onChange={(e) => setTaskTitle(e.target.value)}
              onKeyDown={blockImeEnter}
              placeholder="新增项目待办事项，按回车快速保存…"
              className="field text-[13px]"
            />
            <div className="flex flex-wrap items-center gap-2">
              <input
                list={`members-${project.id}`}
                value={taskAssignee}
                onChange={(e) => setTaskAssignee(e.target.value)}
                onKeyDown={blockImeEnter}
                placeholder="负责人（可选）"
                className="field !w-36 !py-1 text-[12px]"
              />
              <datalist id={`members-${project.id}`}>
                {project.members.map((m) => (
                  <option key={m.id} value={m.name} />
                ))}
              </datalist>
              <input
                value={taskDue}
                onChange={(e) => setTaskDue(e.target.value)}
                onKeyDown={blockImeEnter}
                placeholder="截止时间（如 本周五）"
                className="field !w-40 !py-1 text-[12px]"
              />
              <button
                type="submit"
                disabled={!taskTitle.trim()}
                className="ml-auto flex items-center gap-1 rounded-lg bg-accent px-3 py-1 text-[12px] text-white disabled:opacity-40"
              >
                <Plus size={13} /> 添加
              </button>
            </div>
          </form>

          {/* 待办列表 */}
          <div className="mt-4 space-y-2">
            {visibleTasks.length === 0 ? (
              <p className="py-10 text-center text-[12.5px] text-faint">
                {hasActiveFilter
                  ? "没有匹配当前筛选条件的待办事项"
                  : filter === "todo"
                    ? "当前没有进行中的待办，会议沉淀或手动添加后将显示在这里。"
                    : "暂无对应待办记录"}
              </p>
            ) : (
              visibleTasks.map((task) => {
                const done = task.status === "done";
                const isEditing = editTaskId === task.id;
                const confirmingDel = delTaskConfirm.armed === task.id;
                const completedSourceExists =
                  !!task.completed_by_transcript_id && allTranscriptIds.has(task.completed_by_transcript_id);

                return (
                  <div
                    key={task.id}
                    className="group rounded-xl border border-line bg-bg/40 px-3.5 py-2.5 transition-colors hover:border-line hover:bg-hover/35"
                  >
                    {isEditing ? (
                      <div className="space-y-2">
                        <input
                          autoFocus
                          value={editTaskDraft.title}
                          onChange={(e) => setEditTaskDraft((d) => ({ ...d, title: e.target.value }))}
                          onKeyDown={(e) => handleTaskEditKeyDown(e, task.id)}
                          className="field text-[13px]"
                        />
                        <div className="flex flex-wrap items-center gap-2">
                          <input
                            list={`members-${project.id}`}
                            value={editTaskDraft.assignee}
                            onChange={(e) => setEditTaskDraft((d) => ({ ...d, assignee: e.target.value }))}
                            onKeyDown={(e) => handleTaskEditKeyDown(e, task.id)}
                            placeholder="负责人"
                            className="field !w-32 !py-1 text-[12px]"
                          />
                          <input
                            value={editTaskDraft.due}
                            onChange={(e) => setEditTaskDraft((d) => ({ ...d, due: e.target.value }))}
                            onKeyDown={(e) => handleTaskEditKeyDown(e, task.id)}
                            placeholder="截止时间"
                            className="field !w-36 !py-1 text-[12px]"
                          />
                          <div className="ml-auto flex gap-1.5">
                            <button
                              type="button"
                              onClick={() => setEditTaskId(null)}
                              className="rounded-md px-2 py-1 text-[12px] text-muted hover:bg-hover"
                            >
                              取消
                            </button>
                            <button
                              type="button"
                              disabled={!editTaskDraft.title.trim()}
                              onClick={() => saveEditTask(task.id)}
                              className="rounded-md bg-accent px-2.5 py-1 text-[12px] text-white disabled:opacity-45"
                            >
                              保存
                            </button>
                          </div>
                        </div>
                      </div>
                    ) : (
                      <div className="flex items-start gap-2.5">
                        <button
                          type="button"
                          onClick={() => toggleTask(task)}
                          className="mt-0.5 shrink-0 text-muted hover:text-accent"
                          aria-label={done ? "标记为未完成" : "标记为已完成"}
                        >
                          {done ? <CheckCircle2 size={16} className="text-ok" /> : <Circle size={16} />}
                        </button>
                        <div className="min-w-0 flex-1">
                          <p
                            className={`selectable text-[13.5px] leading-snug ${
                              done ? "text-faint line-through" : "text-text"
                            }`}
                          >
                            {task.title}
                          </p>
                          <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11.5px] text-faint">
                            {task.assignee && (
                              <button
                                type="button"
                                onClick={() =>
                                  setAssigneeFilter((cur) => (cur === task.assignee ? ASSIGNEE_ALL : task.assignee!))
                                }
                                title="点击按此负责人筛选"
                                className="rounded-md bg-panel px-1.5 py-0.5 text-muted hover:text-accent"
                              >
                                {task.assignee}
                              </button>
                            )}
                            {task.due && (
                              <span className="flex items-center gap-1 rounded-md bg-panel px-1.5 py-0.5 text-muted">
                                <CalendarClock size={11} /> {task.due}
                              </span>
                            )}
                            <SourceBadge
                              transcriptId={task.source_transcript_id}
                              title={task.source_title}
                              timestamp={task.source_timestamp}
                              allTranscriptIds={allTranscriptIds}
                              setView={setView}
                            />
                          </div>
                          {/* 自动完成标注与一键恢复未完成 */}
                          {done && task.completed_by_title && (
                            <div className="mt-1.5 flex flex-wrap items-center gap-2 text-[11.5px] text-ok">
                              <span>
                                由
                                {completedSourceExists ? (
                                  <button
                                    type="button"
                                    onClick={() =>
                                      setView({ kind: "transcript", id: task.completed_by_transcript_id! })
                                    }
                                    className="mx-0.5 underline hover:opacity-80"
                                  >
                                    《{task.completed_by_title}》
                                  </button>
                                ) : (
                                  `《${task.completed_by_title}》`
                                )}
                                自动完成
                              </span>
                              <button
                                type="button"
                                onClick={() => toggleTask(task, "已恢复为进行中待办")}
                                className="inline-flex items-center gap-0.5 rounded-md border border-line bg-panel px-1.5 py-0.5 text-[11px] text-muted hover:border-accent/40 hover:text-accent"
                              >
                                <RotateCcw size={10} /> 恢复未完成
                              </button>
                            </div>
                          )}
                        </div>
                        <div
                          className={`flex shrink-0 items-center gap-0.5 transition-opacity ${
                            confirmingDel ? "opacity-100" : "opacity-0 focus-within:opacity-100 group-hover:opacity-100"
                          }`}
                        >
                          {confirmingDel ? (
                            <button
                              type="button"
                              onClick={() => deleteTask(task.id)}
                              className="rounded-md bg-danger px-2 py-0.5 text-[11px] text-white"
                              aria-label="确认删除该待办"
                            >
                              确认删?
                            </button>
                          ) : (
                            <>
                              <button
                                type="button"
                                onClick={() => {
                                  setEditTaskId(task.id);
                                  setEditTaskDraft({
                                    title: task.title,
                                    assignee: task.assignee ?? "",
                                    due: task.due ?? "",
                                  });
                                }}
                                className="rounded p-1 text-faint hover:bg-panel hover:text-text"
                                title="编辑待办"
                                aria-label="编辑待办"
                              >
                                <Pencil size={12.5} />
                              </button>
                              <button
                                type="button"
                                onClick={() => delTaskConfirm.arm(task.id)}
                                className="rounded p-1 text-faint hover:bg-panel hover:text-danger"
                                title="删除待办"
                                aria-label="删除待办"
                              >
                                <Trash2 size={12.5} />
                              </button>
                            </>
                          )}
                        </div>
                      </div>
                    )}
                  </div>
                );
              })
            )}
          </div>
        </section>

        {/* 右侧：关键决策日志 */}
        <section className="rounded-2xl border border-line bg-panel p-5 lg:col-span-5">
          <h2 className="text-[15px] font-semibold">关键决策日志（{project.decisions.length}）</h2>
          <p className="mt-0.5 text-[12px] text-faint">记录项目历次拍板结论与依据，防止反复推翻讨论。</p>

          <form onSubmit={addDecision} className="mt-4 space-y-2 rounded-xl bg-bg/70 p-3">
            <input
              value={decContent}
              onChange={(e) => setDecContent(e.target.value)}
              onKeyDown={blockImeEnter}
              placeholder="记录一条关键决策结论…"
              className="field text-[13px]"
            />
            <div className="flex items-center gap-2">
              <input
                value={decRationale}
                onChange={(e) => setDecRationale(e.target.value)}
                onKeyDown={blockImeEnter}
                placeholder="背景或原因（可选）"
                className="field !py-1 text-[12px]"
              />
              <button
                type="submit"
                disabled={!decContent.trim()}
                className="shrink-0 rounded-lg bg-accent px-3 py-1 text-[12px] text-white disabled:opacity-40"
              >
                记录
              </button>
            </div>
          </form>

          <div className="mt-4 space-y-2.5">
            {visibleDecisions.length === 0 ? (
              <p className="py-10 text-center text-[12.5px] text-faint">
                {normalizedQuery ? "没有匹配当前搜索的决策记录" : "暂无决策记录"}
              </p>
            ) : (
              visibleDecisions.map((d: ProjectDecision) => {
                const isEditing = editDecId === d.id;
                const confirmingDel = delDecConfirm.armed === d.id;

                return (
                  <div key={d.id} className="group rounded-xl border border-line bg-bg/40 p-3.5">
                    {isEditing ? (
                      <div className="space-y-2">
                        <input
                          autoFocus
                          value={editDecDraft.content}
                          onChange={(e) => setEditDecDraft((x) => ({ ...x, content: e.target.value }))}
                          onKeyDown={(e) => handleDecisionEditKeyDown(e, d.id)}
                          className="field text-[13px]"
                        />
                        <input
                          value={editDecDraft.rationale}
                          onChange={(e) => setEditDecDraft((x) => ({ ...x, rationale: e.target.value }))}
                          onKeyDown={(e) => handleDecisionEditKeyDown(e, d.id)}
                          placeholder="背景/依据"
                          className="field !py-1 text-[12px]"
                        />
                        <div className="flex justify-end gap-1.5">
                          <button
                            type="button"
                            onClick={() => setEditDecId(null)}
                            className="rounded-md px-2 py-1 text-[12px] text-muted hover:bg-hover"
                          >
                            取消
                          </button>
                          <button
                            type="button"
                            disabled={!editDecDraft.content.trim()}
                            onClick={() => saveEditDecision(d.id)}
                            className="rounded-md bg-accent px-2.5 py-1 text-[12px] text-white disabled:opacity-45"
                          >
                            保存
                          </button>
                        </div>
                      </div>
                    ) : (
                      <>
                        <div className="flex items-start justify-between gap-2">
                          <p className="selectable text-[13.5px] font-medium leading-snug text-text">{d.content}</p>
                          <div
                            className={`flex shrink-0 gap-0.5 transition-opacity ${
                              confirmingDel
                                ? "opacity-100"
                                : "opacity-0 focus-within:opacity-100 group-hover:opacity-100"
                            }`}
                          >
                            {confirmingDel ? (
                              <button
                                type="button"
                                onClick={() => deleteDecision(d.id)}
                                className="rounded-md bg-danger px-2 py-0.5 text-[11px] text-white"
                                aria-label="确认删除该决策"
                              >
                                确认删?
                              </button>
                            ) : (
                              <>
                                <button
                                  type="button"
                                  onClick={() => {
                                    setEditDecId(d.id);
                                    setEditDecDraft({ content: d.content, rationale: d.rationale ?? "" });
                                  }}
                                  className="rounded p-1 text-faint hover:bg-panel hover:text-text"
                                  title="编辑决策"
                                  aria-label="编辑决策"
                                >
                                  <Pencil size={12} />
                                </button>
                                <button
                                  type="button"
                                  onClick={() => delDecConfirm.arm(d.id)}
                                  className="rounded p-1 text-faint hover:bg-panel hover:text-danger"
                                  title="删除决策"
                                  aria-label="删除决策"
                                >
                                  <Trash2 size={12} />
                                </button>
                              </>
                            )}
                          </div>
                        </div>
                        {d.rationale && (
                          <p className="selectable mt-1.5 border-l-2 border-line pl-2.5 text-[12px] leading-relaxed text-muted">
                            {d.rationale}
                          </p>
                        )}
                        <div className="mt-2 flex flex-wrap items-center gap-2 text-[11px] text-faint">
                          <span>{fmtShortDate(d.created_at)}</span>
                          <SourceBadge
                            transcriptId={d.source_transcript_id}
                            title={d.source_title}
                            timestamp={d.source_timestamp}
                            allTranscriptIds={allTranscriptIds}
                            setView={setView}
                            compact
                          />
                        </div>
                      </>
                    )}
                  </div>
                );
              })
            )}
          </div>
        </section>
      </div>
    </div>
  );
}

// ============================================================
// Tab 3: 跨会议 AI 对话与一键报告工坊
// ============================================================

const QUICK_QUESTIONS = [
  "梳理目前项目的核心进展、主要阻塞点与下一步重点",
  "按负责人汇总当前尚未完成的待办事项与截止时间",
  "回顾历次会议达成的所有关键决策及原因",
  "最近一场会议和之前相比，有哪些计划或方案发生了变化？",
];

/** 单条问答原话证据卡片 */
function CitationChip({
  citation,
  allTranscriptIds,
  setView,
}: {
  citation: ProjectCitation;
  allTranscriptIds: Set<string>;
  setView: (v: View) => void;
}) {
  const exists = allTranscriptIds.has(citation.transcript_id);
  const timeText = citation.timestamp?.trim() || fmtClock(citation.start_secs);

  if (!exists) {
    return (
      <div
        className="flex flex-col gap-0.5 rounded-lg border border-line/70 bg-hover/40 px-2.5 py-1.5 text-[11.5px] text-faint"
        title={`原会议「${citation.title}」已删除`}
      >
        <div className="flex items-center gap-1.5">
          <span className="truncate font-medium">{citation.title}</span>
          <span className="shrink-0 font-mono text-[10.5px] tabular-nums">{timeText}</span>
          <span className="ml-auto shrink-0 text-[10.5px]">原会议已删除</span>
        </div>
        {citation.excerpt && <p className="line-clamp-1 text-[11px] opacity-80">{citation.excerpt}</p>}
      </div>
    );
  }

  return (
    <button
      type="button"
      onClick={() =>
        setView({
          kind: "transcript",
          id: citation.transcript_id,
          seekTo: Number.isFinite(citation.start_secs) ? citation.start_secs : undefined,
        })
      }
      className="group flex w-full flex-col gap-0.5 rounded-lg border border-line bg-panel px-2.5 py-1.5 text-left text-[11.5px] transition-colors hover:border-accent/50 hover:bg-accent-soft/40"
      title={`点击跳转到《${citation.title}》 ${timeText} 回放原声`}
    >
      <div className="flex w-full items-center gap-1.5">
        <Play size={10.5} className="shrink-0 fill-current text-accent" />
        <span className="truncate font-medium text-text group-hover:text-accent">{citation.title}</span>
        <span className="ml-auto shrink-0 rounded bg-accent-soft/80 px-1.5 py-0.5 font-mono text-[10.5px] tabular-nums text-accent">
          {timeText}
        </span>
      </div>
      {citation.excerpt && (
        <p className="line-clamp-2 text-[11px] leading-snug text-muted">{citation.excerpt}</p>
      )}
    </button>
  );
}

function AssistantTab({
  project,
  transcripts,
  allTranscriptIds,
  llmConfigured,
  citeTargets,
  onCiteClick,
  setView,
  question,
  setQuestion,
  asking,
  onSendQuestion,
  generatingKind,
  onGenerateReport,
  activeReportId,
  setActiveReportId,
}: {
  project: Project;
  transcripts: Transcript[];
  allTranscriptIds: Set<string>;
  llmConfigured: boolean;
  citeTargets: CiteTarget[];
  onCiteClick: (transcriptId: string, seekTo?: number) => void;
  setView: (v: View) => void;
  question: string;
  setQuestion: (q: string) => void;
  asking: boolean;
  onSendQuestion: (q?: string) => Promise<void>;
  generatingKind: string | null;
  onGenerateReport: (kind: string, instruction?: string) => Promise<boolean>;
  activeReportId: string | null;
  setActiveReportId: (id: string | null) => void;
}) {
  const [customOpen, setCustomOpen] = useState(false);
  const [customIns, setCustomIns] = useState("");
  // 窄窗 (< lg) 下在「跨会议问答」与「报告工坊」间切换，保证 560px 高度下输入框始终可见且无双滚动条
  const [narrowPane, setNarrowPane] = useState<"chat" | "reports">("chat");
  const chatEndRef = useRef<HTMLDivElement>(null);

  const clearChatConfirm = useAutoResetConfirm<boolean>(3000);
  const delReportConfirm = useAutoResetConfirm<string>(3000);

  // 从 project.reports 派生当前报告，避免持有陈旧快照
  const activeReport = useMemo(
    () => (activeReportId ? project.reports.find((r) => r.id === activeReportId) ?? null : null),
    [project.reports, activeReportId],
  );

  // 若选中报告已被外部删除，清理 activeReportId
  useEffect(() => {
    if (activeReportId && !activeReport) {
      setActiveReportId(null);
    }
  }, [activeReportId, activeReport, setActiveReportId]);

  useEffect(() => {
    chatEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [project.chat_history.length, asking]);

  const handleGenReport = async (kind: string, instruction?: string) => {
    const ok = await onGenerateReport(kind, instruction);
    if (ok) {
      setCustomIns("");
      setCustomOpen(false);
    }
  };

  const handleClearChat = async () => {
    try {
      await api.clearProjectChat(project.id);
      clearChatConfirm.clear();
      toast("已清空对话记录");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const handleDeleteReport = async (reportId: string) => {
    try {
      await api.deleteProjectReport(project.id, reportId);
      delReportConfirm.clear();
      if (activeReportId === reportId) setActiveReportId(null);
      toast("已删除报告");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const exportReport = async (r: ProjectReport) => {
    try {
      const path = await save({
        defaultPath: `${safeStem(r.title)}.md`,
        filters: [{ name: "Markdown", extensions: ["md"] }],
      });
      if (!path) return;
      await api.saveTextFile(path, `# ${r.title}\n\n${r.content}`);
      toast("已导出报告");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const noData = transcripts.length === 0 && project.tasks.length === 0 && project.decisions.length === 0;

  return (
    <div className="mx-auto flex min-h-0 w-full max-w-5xl flex-1 flex-col gap-3 overflow-hidden">
      {/* 未配置 LLM 时展示温和引导横幅 */}
      {!llmConfigured && <LlmGuideBanner onOpenSettings={() => setView({ kind: "settings" })} />}

      {/* 窄屏 (< lg) 视图切换条，确保 880×560 最小窗下输入框与列表全部一屏可见 */}
      <div className="flex shrink-0 items-center gap-1 rounded-xl bg-hover/80 p-1 text-[12px] lg:hidden">
        <button
          type="button"
          onClick={() => setNarrowPane("chat")}
          className={`flex flex-1 items-center justify-center gap-1.5 rounded-lg py-1.5 transition-colors ${
            narrowPane === "chat" ? "bg-panel font-medium text-text shadow-xs" : "text-muted hover:text-text"
          }`}
        >
          <Bot size={13.5} className="text-accent" />
          跨会议问答
          {asking && <Loader2 size={11} className="animate-spin text-accent" />}
        </button>
        <button
          type="button"
          onClick={() => setNarrowPane("reports")}
          className={`flex flex-1 items-center justify-center gap-1.5 rounded-lg py-1.5 transition-colors ${
            narrowPane === "reports" ? "bg-panel font-medium text-text shadow-xs" : "text-muted hover:text-text"
          }`}
        >
          <FileText size={13.5} className="text-accent" />
          报告工坊 ({project.reports.length})
          {generatingKind && <Loader2 size={11} className="animate-spin text-accent" />}
        </button>
      </div>

      {/* 主双栏容器：弹性撑满剩余视口，内部独立滚动，彻底消除双重滚动条 */}
      <div className="grid min-h-0 flex-1 grid-cols-1 gap-5 overflow-hidden lg:grid-cols-12">
        {/* 左侧：跨会议多轮 AI 对话 */}
        <section
          className={`${
            narrowPane === "chat" ? "flex" : "hidden lg:flex"
          } min-h-0 flex-col overflow-hidden rounded-2xl border border-line bg-panel lg:col-span-7`}
        >
          <div className="flex shrink-0 items-center justify-between border-b border-line px-4 py-2.5">
            <div className="flex min-w-0 items-center gap-2">
              <Bot size={16} className="shrink-0 text-accent" />
              <div className="min-w-0">
                <div className="text-[13.5px] font-semibold">跨会议项目问答</div>
                <div className="truncate text-[11px] text-faint">
                  已关联 {transcripts.length} 场会议纪要、台账及逐字稿原话召回
                </div>
              </div>
            </div>
            {project.chat_history.length > 0 && (
              <div className="flex shrink-0 items-center gap-1">
                {clearChatConfirm.armed ? (
                  <>
                    <button
                      type="button"
                      onClick={clearChatConfirm.clear}
                      className="rounded-lg px-2 py-1 text-[11.5px] text-muted hover:bg-hover"
                    >
                      取消
                    </button>
                    <button
                      type="button"
                      onClick={handleClearChat}
                      className="rounded-lg bg-danger px-2 py-1 text-[11.5px] text-white"
                    >
                      确认清空
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    onClick={() => clearChatConfirm.arm(true)}
                    className="rounded-lg px-2 py-1 text-[11.5px] text-faint hover:bg-hover hover:text-danger"
                  >
                    清空对话
                  </button>
                )}
              </div>
            )}
          </div>

          <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-4 py-3.5">
            {project.chat_history.length === 0 ? (
              <div className="flex min-h-full flex-col items-center justify-center py-4 text-center">
                <Sparkles size={24} className="text-accent/70" />
                <p className="mt-2 text-[13.5px] font-medium">向本项目的所有历史会议提问</p>
                <p className="mt-1 max-w-md text-[12px] text-faint">
                  自动结合全部会议纪要、待办决策与最相关的原话片段作答，点击出处时间戳可直达原声回放。
                </p>
                <div className="mt-4 grid w-full max-w-lg grid-cols-1 gap-2 text-left">
                  {QUICK_QUESTIONS.map((item) => (
                    <button
                      key={item}
                      type="button"
                      disabled={noData || asking}
                      onClick={() => onSendQuestion(item)}
                      className="rounded-xl border border-line bg-bg/60 px-3 py-2 text-[12.5px] text-muted transition-colors hover:border-accent/50 hover:bg-hover hover:text-text disabled:opacity-45"
                    >
                      {item}
                    </button>
                  ))}
                </div>
              </div>
            ) : (
              project.chat_history.map((msg) =>
                msg.role === "user" ? (
                  <div key={msg.id} className="flex justify-end">
                    <div className="selectable max-w-[85%] rounded-2xl rounded-tr-sm bg-accent px-3.5 py-2.5 text-[13.5px] leading-relaxed text-white">
                      {msg.content}
                    </div>
                  </div>
                ) : (
                  <div key={msg.id} className="group flex flex-col items-start">
                    <div className="w-full rounded-2xl rounded-tl-sm border border-line bg-bg/70 px-4 py-3">
                      <MarkdownBlock
                        content={msg.content}
                        targets={citeTargets}
                        onCiteClick={onCiteClick}
                        className="prose-summary selectable text-[13.5px]"
                      />
                      {/* 原话证据条：支持一键跳转原会议精确时间点回放 */}
                      {msg.citations && msg.citations.length > 0 && (
                        <div className="mt-3 border-t border-line/70 pt-2.5">
                          <div className="mb-1.5 text-[11px] font-medium text-faint">
                            原话证据（{msg.citations.length}，点击回放原声）
                          </div>
                          <div className="grid grid-cols-1 gap-1.5 sm:grid-cols-2">
                            {msg.citations.map((c, idx) => (
                              <CitationChip
                                key={`${msg.id}-cite-${c.transcript_id}-${c.start_secs}-${idx}`}
                                citation={c}
                                allTranscriptIds={allTranscriptIds}
                                setView={setView}
                              />
                            ))}
                          </div>
                        </div>
                      )}
                      <div className="mt-2 flex items-center justify-between border-t border-line/70 pt-1.5 text-[11px] text-faint">
                        <span>{fmtDate(msg.created_at)}</span>
                        <button
                          type="button"
                          onClick={async () => {
                            try {
                              await navigator.clipboard.writeText(msg.content);
                              toast("已复制回答");
                            } catch (e) {
                              toast(String(e), "error");
                            }
                          }}
                          className="flex items-center gap-1 hover:text-text"
                        >
                          <Copy size={11} /> 复制
                        </button>
                      </div>
                    </div>
                  </div>
                ),
              )
            )}

            {asking && (
              <div className="flex items-center gap-2 text-[12.5px] text-accent">
                <Loader2 size={14} className="animate-spin" />
                <span>正在检索历次会议原话与台账并思考…</span>
              </div>
            )}
            <div ref={chatEndRef} />
          </div>

          <div className="shrink-0 border-t border-line p-2.5">
            <div className="flex items-end gap-2">
              <textarea
                rows={2}
                value={question}
                disabled={noData || asking}
                onChange={(e) => setQuestion(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.shiftKey && !isImeComposing(e)) {
                    e.preventDefault();
                    onSendQuestion();
                  }
                }}
                placeholder={
                  noData ? "先录一场会议或添加台账后即可提问…" : "输入问题（Enter 发送，Shift+Enter 换行）…"
                }
                className="field flex-1 resize-none text-[13px] leading-relaxed"
              />
              <button
                type="button"
                disabled={!question.trim() || asking || noData}
                onClick={() => onSendQuestion()}
                className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-accent text-white shadow-sm disabled:opacity-40"
                title="发送问题"
                aria-label="发送问题"
              >
                {asking ? <Loader2 size={15} className="animate-spin" /> : <Send size={15} />}
              </button>
            </div>
          </div>
        </section>

        {/* 右侧：一键报告工坊与文档存档 */}
        <section
          className={`${
            narrowPane === "reports" ? "flex" : "hidden lg:flex"
          } min-h-0 flex-col overflow-hidden rounded-2xl border border-line bg-panel p-4 lg:col-span-5`}
        >
          <div className="shrink-0">
            <h2 className="flex items-center gap-1.5 text-[14.5px] font-semibold">
              <FileText size={15} className="text-accent" />
              一键报告工坊
            </h2>
            <p className="mt-0.5 text-[12px] text-faint">把本项目积累的会议和台账一键转化为可直接交付的文档。</p>

            <div className="mt-3 grid grid-cols-2 gap-2">
              {(
                [
                  ["weekly", "生成项目周报"],
                  ["retrospective", "生成阶段复盘"],
                  ["action_items", "待办催办清单"],
                ] as [string, string][]
              ).map(([k, label]) => (
                <button
                  key={k}
                  type="button"
                  disabled={noData || !!generatingKind}
                  onClick={() => handleGenReport(k)}
                  className="flex items-center justify-center gap-1.5 rounded-xl border border-line bg-bg/60 px-2.5 py-2 text-[12.5px] font-medium hover:border-accent/50 hover:bg-hover disabled:opacity-45"
                >
                  {generatingKind === k ? (
                    <Loader2 size={13} className="animate-spin text-accent" />
                  ) : (
                    <Sparkles size={13} className="text-accent" />
                  )}
                  <span>{label}</span>
                </button>
              ))}
              <button
                type="button"
                disabled={noData || !!generatingKind}
                onClick={() => setCustomOpen((v) => !v)}
                className={`flex items-center justify-center gap-1.5 rounded-xl border px-2.5 py-2 text-[12.5px] font-medium transition-colors disabled:opacity-45 ${
                  customOpen
                    ? "border-accent bg-accent-soft text-accent"
                    : "border-line bg-bg/60 hover:border-accent/50 hover:bg-hover"
                }`}
              >
                <Pencil size={12.5} /> 自定义交付物
              </button>
            </div>

            {customOpen && (
              <div className="mt-2.5 rounded-xl border border-line bg-bg/70 p-2.5">
                <textarea
                  rows={2}
                  value={customIns}
                  onChange={(e) => setCustomIns(e.target.value)}
                  onKeyDown={(e) => {
                    if (isImeComposing(e)) return;
                    if (e.key === "Escape") {
                      e.preventDefault();
                      setCustomOpen(false);
                    } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && customIns.trim() && !generatingKind) {
                      e.preventDefault();
                      handleGenReport("custom", customIns);
                    }
                  }}
                  placeholder="例如：根据这些会议整理一份给客户的立项方案摘要 / 论文实验设计草稿…"
                  className="field resize-none text-[12.5px]"
                />
                <div className="mt-2 flex justify-end gap-1.5">
                  <button
                    type="button"
                    onClick={() => setCustomOpen(false)}
                    className="rounded-md px-2 py-1 text-[11.5px] text-muted hover:bg-hover"
                  >
                    取消
                  </button>
                  <button
                    type="button"
                    disabled={!customIns.trim() || !!generatingKind}
                    onClick={() => handleGenReport("custom", customIns)}
                    className="flex items-center gap-1 rounded-md bg-accent px-2.5 py-1 text-[11.5px] text-white disabled:opacity-45"
                  >
                    {generatingKind === "custom" && <Loader2 size={11} className="animate-spin" />} 生成
                  </button>
                </div>
              </div>
            )}
          </div>

          {/* 已生成报告列表 / 阅读器 */}
          <div className="mt-3.5 flex min-h-0 flex-1 flex-col overflow-hidden">
            {activeReport ? (
              <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-line bg-bg/50">
                <div className="flex shrink-0 items-center justify-between gap-2 border-b border-line px-3 py-2">
                  <span className="truncate text-[12.5px] font-semibold">{activeReport.title}</span>
                  <div className="flex shrink-0 items-center gap-1">
                    <button
                      type="button"
                      onClick={async () => {
                        try {
                          await navigator.clipboard.writeText(activeReport.content);
                          toast("已复制报告正文");
                        } catch (e) {
                          toast(String(e), "error");
                        }
                      }}
                      className="rounded p-1 text-muted hover:bg-hover hover:text-text"
                      title="复制报告正文"
                      aria-label="复制报告正文"
                    >
                      <Copy size={12.5} />
                    </button>
                    <button
                      type="button"
                      onClick={() => exportReport(activeReport)}
                      className="rounded p-1 text-muted hover:bg-hover hover:text-text"
                      title="导出 Markdown"
                      aria-label="导出 Markdown"
                    >
                      <Download size={12.5} />
                    </button>
                    <button
                      type="button"
                      onClick={() => setActiveReportId(null)}
                      className="rounded p-1 text-muted hover:bg-hover hover:text-text"
                      title="返回报告列表"
                      aria-label="返回报告列表"
                    >
                      <X size={13} />
                    </button>
                  </div>
                </div>
                <div className="min-h-0 flex-1 overflow-y-auto px-3.5 py-3">
                  <MarkdownBlock
                    content={activeReport.content}
                    targets={citeTargets}
                    onCiteClick={onCiteClick}
                    className="prose-summary selectable text-[13px]"
                  />
                </div>
              </div>
            ) : (
              <div className="min-h-0 flex-1 space-y-2 overflow-y-auto">
                <div className="text-[11.5px] font-medium text-faint">已存档报告（{project.reports.length}）</div>
                {project.reports.length === 0 ? (
                  <p className="py-10 text-center text-[12px] text-faint">点击上方按钮生成你的第一份项目报告</p>
                ) : (
                  project.reports.map((r) => {
                    const confirmingDel = delReportConfirm.armed === r.id;
                    return (
                      <div
                        key={r.id}
                        onClick={() => setActiveReportId(r.id)}
                        className="group flex cursor-pointer items-center justify-between gap-2 rounded-xl border border-line bg-bg/40 px-3 py-2.5 hover:border-accent/40 hover:bg-hover/40"
                      >
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[13px] font-medium group-hover:text-accent">{r.title}</div>
                          <div className="mt-0.5 text-[11px] text-faint">{fmtDate(r.created_at)}</div>
                        </div>
                        {confirmingDel ? (
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              handleDeleteReport(r.id);
                            }}
                            className="shrink-0 rounded-md bg-danger px-2 py-0.5 text-[11px] text-white"
                            aria-label={`确认删除报告 ${r.title}`}
                          >
                            确认删?
                          </button>
                        ) : (
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              delReportConfirm.arm(r.id);
                            }}
                            className="rounded p-1 text-faint opacity-0 hover:bg-panel hover:text-danger focus:opacity-100 group-hover:opacity-100"
                            title="删除报告"
                            aria-label={`删除报告 ${r.title}`}
                          >
                            <Trash2 size={12.5} />
                          </button>
                        )}
                      </div>
                    );
                  })
                )}
              </div>
            )}
          </div>
        </section>
      </div>
    </div>
  );
}

// ============================================================
// Tab 4: 工作流设置（背景、术语词表、常驻成员、自动化开关）
// ============================================================

type FocusedConfigField = "name" | "description" | "prompt" | "subdir" | null;

function ConfigTab({
  project,
  settings,
  meetingCount,
  onDeleted,
}: {
  project: Project;
  settings: Settings | null;
  meetingCount: number;
  onDeleted: () => void;
}) {
  const [name, setName] = useState(project.name);
  const [description, setDescription] = useState(project.description);
  const [termInput, setTermInput] = useState("");

  // 新建成员草稿
  const [memberName, setMemberName] = useState("");
  const [memberRole, setMemberRole] = useState("");
  const [memberAliases, setMemberAliases] = useState("");
  const [memberIsSelf, setMemberIsSelf] = useState(false);

  // 编辑已有成员草稿
  const [editMemberId, setEditMemberId] = useState<string | null>(null);
  const [editMemberDraft, setEditMemberDraft] = useState({
    name: "",
    role: "",
    aliases: "",
    is_self: false,
  });

  // 术语、成员、模板提交中的防重入保护，确保保存失败时不丢草稿、不并发互相覆盖
  const [savingTerms, setSavingTerms] = useState(false);
  const savingTermsRef = useRef(false);
  const [savingMemberAction, setSavingMemberAction] = useState<"add" | "edit" | "other" | null>(null);
  const savingMemberRef = useRef(false);
  const [savingPromptAction, setSavingPromptAction] = useState(false);
  const savingPromptRef = useRef(false);

  const [promptDraft, setPromptDraft] = useState(project.workflow.summary_prompt);
  const [subdirDraft, setSubdirDraft] = useState(project.workflow.export_subdir);

  const delProjectConfirm = useAutoResetConfirm<boolean>(3000);

  // 按字段追踪聚焦与远端快照：彻底防止后台推送/刷新覆盖正在编辑中的草稿
  const focusedFieldRef = useRef<FocusedConfigField>(null);
  // 记录因按 Escape 取消编辑而需要跳过的失焦提交字段，防止同步 blur 读取旧闭包脏值反保存
  const skipBlurCommitRef = useRef<FocusedConfigField>(null);
  const prevProjectIdRef = useRef(project.id);
  const prevRemoteRef = useRef({
    name: project.name,
    description: project.description,
    prompt: project.workflow.summary_prompt,
    subdir: project.workflow.export_subdir,
  });

  useEffect(() => {
    const switched = prevProjectIdRef.current !== project.id;
    prevProjectIdRef.current = project.id;
    const prev = prevRemoteRef.current;

    if (switched) {
      setEditMemberId(null);
    }
    if (switched || (focusedFieldRef.current !== "name" && project.name !== prev.name)) {
      setName(project.name);
    }
    if (switched || (focusedFieldRef.current !== "description" && project.description !== prev.description)) {
      setDescription(project.description);
    }
    if (
      switched ||
      (focusedFieldRef.current !== "prompt" && project.workflow.summary_prompt !== prev.prompt)
    ) {
      setPromptDraft(project.workflow.summary_prompt);
    }
    if (
      switched ||
      (focusedFieldRef.current !== "subdir" && project.workflow.export_subdir !== prev.subdir)
    ) {
      setSubdirDraft(project.workflow.export_subdir);
    }

    prevRemoteRef.current = {
      name: project.name,
      description: project.description,
      prompt: project.workflow.summary_prompt,
      subdir: project.workflow.export_subdir,
    };
  }, [
    project.id,
    project.name,
    project.description,
    project.workflow.summary_prompt,
    project.workflow.export_subdir,
  ]);

  /** 持久化项目元数据局部补丁，明确返回是否保存成功以便调用方决定是否清空草稿或退出编辑态 */
  const patch = async (p: ProjectMetaPatch, silent = false): Promise<boolean> => {
    try {
      await api.updateProjectMeta(project.id, p);
      if (!silent) toast("项目配置已保存");
      return true;
    } catch (e) {
      toast(String(e), "error");
      return false;
    }
  };

  // 只传变更的单个局部 workflow 字段，彻底消除快速连点开关互相覆盖
  const patchWorkflow = (wf: NonNullable<ProjectMetaPatch["workflow"]>): Promise<boolean> =>
    patch({ workflow: wf });

  const commitName = () => {
    focusedFieldRef.current = null;
    if (skipBlurCommitRef.current === "name") {
      skipBlurCommitRef.current = null;
      setName(project.name);
      return;
    }
    const trimmed = name.trim();
    if (!trimmed) {
      setName(project.name);
      return;
    }
    if (trimmed !== project.name) {
      patch({ name: trimmed });
    }
  };

  const commitDescription = () => {
    focusedFieldRef.current = null;
    if (skipBlurCommitRef.current === "description") {
      skipBlurCommitRef.current = null;
      setDescription(project.description);
      return;
    }
    const trimmed = description.trim();
    if (trimmed !== project.description) {
      patch({ description: trimmed });
    }
  };

  const commitPrompt = () => {
    focusedFieldRef.current = null;
    if (skipBlurCommitRef.current === "prompt") {
      skipBlurCommitRef.current = null;
      setPromptDraft(project.workflow.summary_prompt);
      return;
    }
    if (promptDraft !== project.workflow.summary_prompt) {
      patchWorkflow({ summary_prompt: promptDraft });
    }
  };

  const commitSubdir = () => {
    focusedFieldRef.current = null;
    if (skipBlurCommitRef.current === "subdir") {
      skipBlurCommitRef.current = null;
      setSubdirDraft(project.workflow.export_subdir);
      return;
    }
    const trimmed = subdirDraft.trim();
    if (trimmed !== project.workflow.export_subdir) {
      patchWorkflow({ export_subdir: trimmed });
    }
  };

  /** 添加术语：等待持久化成功后才清空输入框，保存失败保留草稿方便重试 */
  const addTerms = async () => {
    if (savingTermsRef.current) return;
    const parts = termInput
      .split(/[,，、;\n；]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (!parts.length) return;
    const exist = new Set(project.glossary.map((g) => g.toLowerCase()));
    const next = [...project.glossary];
    let addedCount = 0;
    for (const part of parts) {
      if (!exist.has(part.toLowerCase())) {
        exist.add(part.toLowerCase());
        next.push(part);
        addedCount += 1;
      }
    }
    if (addedCount === 0) {
      toast("输入的术语已存在");
      setTermInput("");
      return;
    }
    const targetProjectId = project.id;
    savingTermsRef.current = true;
    setSavingTerms(true);
    try {
      const ok = await patch({ glossary: next }, true);
      if (ok && prevProjectIdRef.current === targetProjectId) {
        setTermInput("");
      }
    } finally {
      savingTermsRef.current = false;
      setSavingTerms(false);
    }
  };

  /** 移除术语：与添加术语互斥，避免并发覆写词表 */
  const removeTerm = async (term: string) => {
    if (savingTermsRef.current) return;
    savingTermsRef.current = true;
    setSavingTerms(true);
    try {
      await patch({ glossary: project.glossary.filter((g) => g !== term) }, true);
    } finally {
      savingTermsRef.current = false;
      setSavingTerms(false);
    }
  };

  const blockImeEnter = (e: React.KeyboardEvent) => {
    if (e.key === "Enter" && isImeComposing(e)) {
      e.preventDefault();
    }
  };

  /** 新增成员：等待持久化成功后才清空输入草稿，保存期间防重入 */
  const addMember = async (e: React.FormEvent) => {
    e.preventDefault();
    if (savingMemberRef.current) return;
    const n = memberName.trim();
    if (!n) return;
    const aliases = parseAliases(memberAliases);
    // 若新成员勾选「这是我」，自动取消其他成员的 is_self 标记保证唯一性
    const base = memberIsSelf
      ? project.members.map((m) => ({ ...m, is_self: false }))
      : project.members;
    const next: ProjectMember[] = [
      ...base,
      {
        id: crypto.randomUUID?.() ?? String(Date.now()),
        name: n,
        role: memberRole.trim(),
        is_self: memberIsSelf,
        aliases,
      },
    ];
    const targetProjectId = project.id;
    savingMemberRef.current = true;
    setSavingMemberAction("add");
    try {
      const ok = await patch({ members: next }, true);
      if (ok && prevProjectIdRef.current === targetProjectId) {
        setMemberName("");
        setMemberRole("");
        setMemberAliases("");
        setMemberIsSelf(false);
      }
    } finally {
      savingMemberRef.current = false;
      setSavingMemberAction(null);
    }
  };

  const startEditMember = (m: ProjectMember) => {
    if (savingMemberRef.current) return;
    setEditMemberId(m.id);
    setEditMemberDraft({
      name: m.name,
      role: m.role,
      aliases: (m.aliases ?? []).join(", "),
      is_self: !!m.is_self,
    });
  };

  /** 行内编辑成员保存：仅在 patch 返回 true 后退出编辑态，失败时保留草稿与编辑态 */
  const saveMember = async (id: string) => {
    if (savingMemberRef.current) return;
    const trimmedName = editMemberDraft.name.trim();
    if (!trimmedName) return;
    const aliases = parseAliases(editMemberDraft.aliases);
    const next = project.members.map((m) => {
      if (m.id === id) {
        return {
          ...m,
          name: trimmedName,
          role: editMemberDraft.role.trim(),
          aliases,
          is_self: editMemberDraft.is_self,
        };
      }
      return editMemberDraft.is_self ? { ...m, is_self: false } : m;
    });
    const targetProjectId = project.id;
    savingMemberRef.current = true;
    setSavingMemberAction("edit");
    try {
      const ok = await patch({ members: next }, true);
      if (ok && prevProjectIdRef.current === targetProjectId) {
        setEditMemberId((cur) => (cur === id ? null : cur));
      }
    } finally {
      savingMemberRef.current = false;
      setSavingMemberAction(null);
    }
  };

  /** 切换成员本人身份绑定：与成员编辑/新增互斥，防止覆盖成员列表 */
  const toggleMemberSelf = async (id: string) => {
    if (savingMemberRef.current) return;
    const target = project.members.find((m) => m.id === id);
    if (!target) return;
    const nextSelf = !target.is_self;
    const next = project.members.map((m) => ({
      ...m,
      is_self: m.id === id ? nextSelf : nextSelf ? false : !!m.is_self,
    }));
    savingMemberRef.current = true;
    setSavingMemberAction("other");
    try {
      await patch({ members: next }, true);
    } finally {
      savingMemberRef.current = false;
      setSavingMemberAction(null);
    }
  };

  /** 移除成员：保存成功后才清理对应编辑态 */
  const removeMember = async (id: string) => {
    if (savingMemberRef.current) return;
    const targetProjectId = project.id;
    savingMemberRef.current = true;
    setSavingMemberAction("other");
    try {
      const ok = await patch({ members: project.members.filter((m) => m.id !== id) }, true);
      if (ok && prevProjectIdRef.current === targetProjectId) {
        setEditMemberId((cur) => (cur === id ? null : cur));
      }
    } finally {
      savingMemberRef.current = false;
      setSavingMemberAction(null);
    }
  };

  const doDelete = async () => {
    try {
      await api.deleteProject(project.id);
      delProjectConfirm.clear();
      toast(`已删除项目「${project.name}」，关联会议已移回未归类`);
      onDeleted();
    } catch (e) {
      toast(String(e), "error");
    }
  };

  // 根据当前设置如实展示词表生效引擎状态
  const asrGlossaryStatus = useMemo(() => {
    if (!settings) return null;
    if (settings.asr_engine === "api") {
      return "当前引擎：云端转写 API（支持原声提示词注入 + AI 纪要纠偏）";
    }
    if (settings.local_model.toLowerCase().includes("sense-voice")) {
      return "当前引擎：本地 SenseVoice（自动后处理大小写/术语纠偏 + AI 纪要校对）";
    }
    return "当前引擎：本地 Whisper（支持原声提示词注入 + AI 纪要纠偏）";
  }, [settings]);

  return (
    <div className="mx-auto max-w-3xl space-y-6">
      {/* 基础信息 */}
      <section className="rounded-2xl border border-line bg-panel p-5">
        <h2 className="text-[15px] font-semibold">基础信息与背景</h2>
        <p className="mt-0.5 text-[12px] text-faint">项目背景会在每次 AI 总结、台账提取与跨会议问答时自动注入上下文。</p>
        <div className="mt-4 space-y-4">
          <div className="flex flex-wrap items-center gap-4">
            <div className="min-w-[220px] flex-1">
              <label className="text-[12.5px] font-medium">项目名称</label>
              <input
                value={name}
                onFocus={() => {
                  focusedFieldRef.current = "name";
                  if (skipBlurCommitRef.current === "name") skipBlurCommitRef.current = null;
                }}
                onChange={(e) => setName(e.target.value)}
                onBlur={commitName}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Enter") {
                    e.preventDefault();
                    e.currentTarget.blur();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    skipBlurCommitRef.current = "name";
                    setName(project.name);
                    e.currentTarget.blur();
                  }
                }}
                className="field mt-1 text-[13px]"
              />
            </div>
            <div>
              <label className="block text-[12.5px] font-medium">标识色</label>
              <div className="mt-2 flex items-center gap-1.5">
                {PROJECT_COLORS.map((c) => (
                  <button
                    key={c}
                    type="button"
                    aria-label={`选择项目标识色 ${c}`}
                    aria-pressed={project.color === c}
                    onClick={() => patch({ color: c }, true)}
                    className={`h-5 w-5 rounded-full transition-transform ${
                      project.color === c
                        ? "scale-110 ring-2 ring-text/50 ring-offset-2 ring-offset-panel"
                        : "hover:scale-105"
                    }`}
                    style={{ background: c }}
                  />
                ))}
              </div>
            </div>
          </div>

          <div>
            <label className="text-[12.5px] font-medium">项目背景与目标</label>
            <textarea
              rows={3}
              value={description}
              onFocus={() => {
                focusedFieldRef.current = "description";
              }}
              onChange={(e) => setDescription(e.target.value)}
              onBlur={commitDescription}
              placeholder="描述该项目要达成什么目标、当前所处阶段、关键技术栈或业务背景…"
              className="field mt-1 resize-y text-[13px] leading-relaxed"
            />
          </div>
        </div>
      </section>

      {/* 专有术语词表 */}
      <section className="rounded-2xl border border-line bg-panel p-5">
        <h2 className="text-[15px] font-semibold">专有术语词表（{project.glossary.length}）</h2>
        <p className="mt-0.5 text-[12px] leading-relaxed text-faint">
          Whisper 与云端转写支持原声提示词注入；本地 SenseVoice 自动走后处理大小写/术语纠偏，并在 AI 纪要与台账阶段持续校对同音错别字。支持逗号或换行批量粘贴。
        </p>
        {asrGlossaryStatus && (
          <div className="mt-2 inline-flex items-center gap-1.5 rounded-lg bg-bg px-2.5 py-1 text-[11.5px] text-muted">
            <Sparkles size={12} className="shrink-0 text-accent" />
            <span>{asrGlossaryStatus}</span>
          </div>
        )}
        <div className="mt-3 flex gap-2">
          <input
            value={termInput}
            readOnly={savingTerms}
            onChange={(e) => setTermInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !isImeComposing(e)) {
                e.preventDefault();
                void addTerms();
              }
            }}
            placeholder="输入术语后回车（如 Tauri, SenseVoice, 单细胞测序）"
            className="field flex-1 text-[13px]"
          />
          <button
            type="button"
            onClick={() => void addTerms()}
            disabled={!termInput.trim() || savingTerms}
            className="flex items-center gap-1 rounded-lg bg-accent px-3.5 py-1.5 text-[12.5px] text-white disabled:opacity-40"
          >
            {savingTerms && <Loader2 size={12} className="animate-spin" />}
            添加
          </button>
        </div>
        <div className="mt-3 flex flex-wrap gap-1.5">
          {project.glossary.length === 0 ? (
            <span className="text-[12px] text-faint">暂未添加项目术语</span>
          ) : (
            project.glossary.map((term) => (
              <span
                key={term}
                className="inline-flex items-center gap-1 rounded-full border border-line bg-bg px-2.5 py-0.5 text-[12.5px]"
              >
                <span>{term}</span>
                <button
                  type="button"
                  disabled={savingTerms}
                  onClick={() => void removeTerm(term)}
                  className="text-faint hover:text-danger disabled:opacity-40"
                  title={`移除术语 ${term}`}
                  aria-label={`移除术语 ${term}`}
                >
                  <X size={12} />
                </button>
              </span>
            ))
          )}
        </div>
      </section>

      {/* 常驻成员名单：支持「这是我 (is_self)」与逗号分隔别名 (aliases) */}
      <section className="rounded-2xl border border-line bg-panel p-5">
        <h2 className="flex items-center gap-1.5 text-[15px] font-semibold">
          <Users size={15} className="text-accent" />
          常驻成员名单（{project.members.length}）
        </h2>
        <p className="mt-0.5 text-[12px] leading-relaxed text-faint">
          成员姓名与别名会自动参与词表与待办负责人归一化；勾选「这是我」后，双路录音麦克风轨的「我」将自动映射为你的真实姓名。
        </p>

        <form onSubmit={addMember} className="mt-3 space-y-2 rounded-xl bg-bg/70 p-3">
          <div className="flex flex-wrap gap-2">
            <input
              value={memberName}
              readOnly={savingMemberAction === "add"}
              onChange={(e) => setMemberName(e.target.value)}
              onKeyDown={blockImeEnter}
              placeholder="成员姓名（如 张老师、王明）"
              className="field min-w-[150px] flex-1 text-[13px]"
            />
            <input
              value={memberRole}
              readOnly={savingMemberAction === "add"}
              onChange={(e) => setMemberRole(e.target.value)}
              onKeyDown={blockImeEnter}
              placeholder="角色/职能（可选，如 导师、后端）"
              className="field !w-44 text-[13px]"
            />
          </div>
          <div className="flex flex-wrap items-center gap-2.5">
            <input
              value={memberAliases}
              readOnly={savingMemberAction === "add"}
              onChange={(e) => setMemberAliases(e.target.value)}
              onKeyDown={blockImeEnter}
              placeholder="别名/称呼（可选，逗号分隔，如 老张, Alex, 导师）"
              className="field min-w-[200px] flex-1 !py-1 text-[12px]"
            />
            <label className="flex cursor-pointer items-center gap-1.5 text-[12px] text-muted">
              <input
                type="checkbox"
                disabled={savingMemberAction === "add"}
                checked={memberIsSelf}
                onChange={(e) => setMemberIsSelf(e.target.checked)}
                className="accent-accent"
              />
              <span>这是我</span>
            </label>
            <button
              type="submit"
              disabled={!memberName.trim() || savingMemberAction !== null}
              className="flex items-center gap-1 rounded-lg bg-accent px-3.5 py-1.5 text-[12.5px] text-white disabled:opacity-40"
            >
              {savingMemberAction === "add" ? (
                <Loader2 size={13} className="animate-spin" />
              ) : (
                <UserPlus size={13} />
              )}{" "}
              添加
            </button>
          </div>
        </form>

        <div className="mt-3 space-y-2">
          {project.members.length === 0 ? (
            <span className="text-[12px] text-faint">暂未添加常驻成员</span>
          ) : (
            project.members.map((m) => {
              const isEditing = editMemberId === m.id;
              if (isEditing) {
                const savingEdit = savingMemberAction === "edit";
                return (
                  <div key={m.id} className="space-y-2 rounded-xl border border-accent/40 bg-bg/80 p-3">
                    <div className="flex flex-wrap gap-2">
                      <input
                        autoFocus
                        readOnly={savingEdit}
                        value={editMemberDraft.name}
                        onChange={(e) => setEditMemberDraft((d) => ({ ...d, name: e.target.value }))}
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === "Enter") {
                            e.preventDefault();
                            void saveMember(m.id);
                          } else if (e.key === "Escape" && !savingMemberRef.current) {
                            e.preventDefault();
                            setEditMemberId(null);
                          }
                        }}
                        placeholder="成员姓名"
                        className="field min-w-[140px] flex-1 !py-1 text-[12.5px]"
                      />
                      <input
                        readOnly={savingEdit}
                        value={editMemberDraft.role}
                        onChange={(e) => setEditMemberDraft((d) => ({ ...d, role: e.target.value }))}
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === "Enter") {
                            e.preventDefault();
                            void saveMember(m.id);
                          } else if (e.key === "Escape" && !savingMemberRef.current) {
                            e.preventDefault();
                            setEditMemberId(null);
                          }
                        }}
                        placeholder="角色/职能"
                        className="field !w-36 !py-1 text-[12.5px]"
                      />
                    </div>
                    <div className="flex flex-wrap items-center gap-2.5">
                      <input
                        readOnly={savingEdit}
                        value={editMemberDraft.aliases}
                        onChange={(e) => setEditMemberDraft((d) => ({ ...d, aliases: e.target.value }))}
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === "Enter") {
                            e.preventDefault();
                            void saveMember(m.id);
                          } else if (e.key === "Escape" && !savingMemberRef.current) {
                            e.preventDefault();
                            setEditMemberId(null);
                          }
                        }}
                        placeholder="逗号分隔别名（如 老张, Alex）"
                        className="field min-w-[180px] flex-1 !py-1 text-[12px]"
                      />
                      <label className="flex cursor-pointer items-center gap-1.5 text-[12px] text-muted">
                        <input
                          type="checkbox"
                          disabled={savingEdit}
                          checked={editMemberDraft.is_self}
                          onChange={(e) => setEditMemberDraft((d) => ({ ...d, is_self: e.target.checked }))}
                          className="accent-accent"
                        />
                        <span>这是我</span>
                      </label>
                      <div className="ml-auto flex gap-1.5">
                        <button
                          type="button"
                          disabled={savingEdit}
                          onClick={() => setEditMemberId(null)}
                          className="rounded-md px-2 py-1 text-[12px] text-muted hover:bg-hover disabled:opacity-45"
                        >
                          取消
                        </button>
                        <button
                          type="button"
                          disabled={!editMemberDraft.name.trim() || savingMemberAction !== null}
                          onClick={() => void saveMember(m.id)}
                          className="flex items-center gap-1 rounded-md bg-accent px-2.5 py-1 text-[12px] text-white disabled:opacity-45"
                        >
                          {savingEdit && <Loader2 size={11.5} className="animate-spin" />}
                          保存
                        </button>
                      </div>
                    </div>
                  </div>
                );
              }

              return (
                <div
                  key={m.id}
                  className="group flex flex-wrap items-center justify-between gap-2 rounded-xl border border-line bg-bg/50 px-3 py-2 text-[12.5px]"
                >
                  <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                    <span className="font-medium text-text">{m.name}</span>
                    {m.is_self && (
                      <span className="inline-flex items-center gap-0.5 rounded-full bg-accent-soft px-2 py-0.5 text-[11px] font-medium text-accent">
                        <UserCheck size={11} /> 这是我
                      </span>
                    )}
                    {m.role && (
                      <span className="rounded-md bg-panel px-1.5 py-0.5 text-[11.5px] text-muted">{m.role}</span>
                    )}
                    {m.aliases && m.aliases.length > 0 && (
                      <span className="text-[11.5px] text-faint">别名：{m.aliases.join("、")}</span>
                    )}
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    <button
                      type="button"
                      disabled={savingMemberAction !== null}
                      onClick={() => void toggleMemberSelf(m.id)}
                      className={`rounded-md px-2 py-0.5 text-[11px] transition-colors disabled:opacity-40 ${
                        m.is_self
                          ? "bg-accent-soft/70 text-accent hover:bg-accent-soft"
                          : "text-faint hover:bg-panel hover:text-text"
                      }`}
                      title={m.is_self ? "取消本人身份绑定" : "标记为本人（录音时自动映射「我」）"}
                    >
                      {m.is_self ? "已设为我" : "设为我"}
                    </button>
                    <button
                      type="button"
                      disabled={savingMemberAction !== null}
                      onClick={() => startEditMember(m)}
                      className="rounded p-1 text-faint hover:bg-panel hover:text-text disabled:opacity-40"
                      title={`编辑成员 ${m.name}`}
                      aria-label={`编辑成员 ${m.name}`}
                    >
                      <Pencil size={12} />
                    </button>
                    <button
                      type="button"
                      disabled={savingMemberAction !== null}
                      onClick={() => void removeMember(m.id)}
                      className="rounded p-1 text-faint hover:bg-panel hover:text-danger disabled:opacity-40"
                      title={`移除成员 ${m.name}`}
                      aria-label={`移除成员 ${m.name}`}
                    >
                      <X size={12.5} />
                    </button>
                  </div>
                </div>
              );
            })
          )}
        </div>
      </section>

      {/* 流水线自动化规则 */}
      <section className="rounded-2xl border border-line bg-panel p-5">
        <h2 className="text-[15px] font-semibold">流水线自动化规则</h2>
        <div className="mt-3 divide-y divide-line">
          <div className="flex items-center justify-between gap-4 py-3">
            <div>
              <div className="text-[13px] font-medium">纪要完成后自动沉淀台账</div>
              <div className="text-[11.5px] text-faint">自动抽取本场一句话进展、新待办、关键决策并识别已完成的旧待办</div>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={project.workflow.auto_extract}
              aria-label="纪要完成后自动沉淀台账"
              onClick={() => patchWorkflow({ auto_extract: !project.workflow.auto_extract })}
              className={`relative h-[22px] w-[38px] shrink-0 rounded-full transition-colors ${
                project.workflow.auto_extract ? "bg-accent" : "bg-line"
              }`}
            >
              <span
                className={`absolute top-[2px] h-[18px] w-[18px] rounded-full bg-white shadow transition-all ${
                  project.workflow.auto_extract ? "left-[18px]" : "left-[2px]"
                }`}
              />
            </button>
          </div>

          <div className="flex items-center justify-between gap-4 py-3">
            <div>
              <div className="text-[13px] font-medium">台账沉淀后自动刷新项目滚动总览</div>
              <div className="text-[11.5px] text-faint">默认关闭以节省模型耗时，开启后每次新会议自动更新全景文档</div>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={project.workflow.auto_update_overview}
              aria-label="台账沉淀后自动刷新项目滚动总览"
              onClick={() => patchWorkflow({ auto_update_overview: !project.workflow.auto_update_overview })}
              className={`relative h-[22px] w-[38px] shrink-0 rounded-full transition-colors ${
                project.workflow.auto_update_overview ? "bg-accent" : "bg-line"
              }`}
            >
              <span
                className={`absolute top-[2px] h-[18px] w-[18px] rounded-full bg-white shadow transition-all ${
                  project.workflow.auto_update_overview ? "left-[18px]" : "left-[2px]"
                }`}
              />
            </button>
          </div>

          <div className="py-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <div className="text-[13px] font-medium">项目专属会议纪要模板</div>
                <div className="text-[11.5px] text-faint">留空时自动继承全局「设置 → AI 总结」模板</div>
              </div>
              <div className="flex items-center gap-2 text-[12px]">
                <button
                  type="button"
                  disabled={savingPromptAction}
                  onClick={async () => {
                    if (savingPromptRef.current) return;
                    const targetProjectId = project.id;
                    savingPromptRef.current = true;
                    setSavingPromptAction(true);
                    try {
                      const def = await api.resetSummaryPrompt();
                      const ok = await patchWorkflow({ summary_prompt: def });
                      if (ok && prevProjectIdRef.current === targetProjectId) {
                        setPromptDraft(def);
                      }
                    } catch (e) {
                      toast(String(e), "error");
                    } finally {
                      savingPromptRef.current = false;
                      setSavingPromptAction(false);
                    }
                  }}
                  className="text-muted hover:text-accent disabled:opacity-45"
                >
                  载入默认模板
                </button>
                {promptDraft && (
                  <button
                    type="button"
                    disabled={savingPromptAction}
                    onClick={async () => {
                      if (savingPromptRef.current) return;
                      const targetProjectId = project.id;
                      savingPromptRef.current = true;
                      setSavingPromptAction(true);
                      try {
                        const ok = await patchWorkflow({ summary_prompt: "" });
                        if (ok && prevProjectIdRef.current === targetProjectId) {
                          setPromptDraft("");
                        }
                      } finally {
                        savingPromptRef.current = false;
                        setSavingPromptAction(false);
                      }
                    }}
                    className="flex items-center gap-1 text-faint hover:text-danger disabled:opacity-45"
                  >
                    <RotateCcw size={11} /> 恢复继承全局
                  </button>
                )}
              </div>
            </div>
            <textarea
              rows={6}
              value={promptDraft}
              onFocus={() => {
                focusedFieldRef.current = "prompt";
              }}
              onChange={(e) => setPromptDraft(e.target.value)}
              onBlur={commitPrompt}
              placeholder="留空则继承全局总结模板；可为本项目定制专属格式（例如客户需求评审模板、科研组会模板）…"
              className="field mt-2 resize-y text-[12.5px] leading-relaxed"
            />
          </div>

          <div className="flex flex-wrap items-center justify-between gap-4 py-3.5">
            <div>
              <div className="text-[13px] font-medium">自动同步 Markdown 子目录名</div>
              <div className="text-[11.5px] text-faint">
                若在全局开启了自动同步文件夹，本项目记录与总览将自动归档到该子目录下（留空默认用项目名）
              </div>
            </div>
            <input
              value={subdirDraft}
              onFocus={() => {
                focusedFieldRef.current = "subdir";
                if (skipBlurCommitRef.current === "subdir") skipBlurCommitRef.current = null;
              }}
              onChange={(e) => setSubdirDraft(e.target.value)}
              onBlur={commitSubdir}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === "Enter") {
                  e.preventDefault();
                  e.currentTarget.blur();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  skipBlurCommitRef.current = "subdir";
                  setSubdirDraft(project.workflow.export_subdir);
                  e.currentTarget.blur();
                }
              }}
              placeholder={project.name}
              className="field !w-52 text-[13px]"
            />
          </div>
        </div>
      </section>

      {/* 归档与删除：确认删除改 3 秒自动复位，避免触控板抖动误取消 */}
      <section className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-line bg-panel p-5">
        <div>
          <div className="text-[13.5px] font-medium">归档或删除项目</div>
          <div className="mt-0.5 text-[12px] text-faint">
            删除项目不会删除你的录音与会议记录，{meetingCount} 场关联会议将安全保留在「未归类」中。
          </div>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => patch({ archived: !project.archived })}
            className="flex items-center gap-1.5 rounded-lg border border-line px-3 py-1.5 text-[12.5px] text-muted hover:bg-hover hover:text-text"
          >
            <Archive size={13.5} />
            {project.archived ? "取消归档" : "归档项目"}
          </button>
          {delProjectConfirm.armed ? (
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                onClick={delProjectConfirm.clear}
                className="rounded-lg px-2.5 py-1.5 text-[12px] text-muted hover:bg-hover"
              >
                取消
              </button>
              <button
                type="button"
                onClick={doDelete}
                className="flex items-center gap-1.5 rounded-lg bg-danger px-3 py-1.5 text-[12.5px] text-white"
              >
                <Check size={13.5} /> 确认删除项目
              </button>
            </div>
          ) : (
            <button
              type="button"
              onClick={() => delProjectConfirm.arm(true)}
              className="flex items-center gap-1.5 rounded-lg border border-danger/30 px-3 py-1.5 text-[12.5px] text-danger hover:bg-danger/10"
            >
              <Trash2 size={13.5} /> 删除项目
            </button>
          )}
        </div>
      </section>
    </div>
  );
}
