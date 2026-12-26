import { CSSProperties, useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  Archive,
  AudioLines,
  Boxes,
  ChevronDown,
  ChevronRight,
  FileAudio,
  FolderInput,
  Loader2,
  Mic,
  Pencil,
  Plus,
  Search,
  Settings2,
  Sparkles,
} from "lucide-react";
import type { View } from "../App";
import type { RecState } from "./NewView";
import {
  api,
  fmtClock,
  fmtDate,
  fmtDuration,
  isBusy,
  isImeComposing,
  Project,
  STATUS_LABEL,
  Transcript,
} from "../lib/api";
import { toast } from "./Toast";

interface AssignMenuState {
  transcriptId: string;
  rect: { top: number; bottom: number; right: number };
}

export default function Sidebar({
  view,
  setView,
  projects,
  transcripts,
  progress,
  recState,
  recSeconds,
  onOpenCreateProject,
}: {
  view: View;
  setView: (v: View) => void;
  projects: Project[];
  transcripts: Transcript[];
  progress: Record<string, number>;
  recState: RecState;
  recSeconds: number;
  onOpenCreateProject: (afterCreate?: (p: Project) => void, submitLabel?: string) => void;
}) {
  const [q, setQ] = useState("");
  const deferredQ = useDeferredValue(q);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [savingRename, setSavingRename] = useState(false);
  const [aiNamingId, setAiNamingId] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [showArchived, setShowArchived] = useState(false);
  const [assignMenu, setAssignMenu] = useState<AssignMenuState | null>(null);
  const skipRenameBlurRef = useRef(false);
  const savingRenameRef = useRef(false);
  const renamingIdRef = useRef<string | null>(renamingId);
  renamingIdRef.current = renamingId;
  const renameInputRef = useRef<HTMLInputElement>(null);
  const renameSelectedOnceRef = useRef(false);

  const kw = deferredQ.trim().toLowerCase();

  const activeProjects = useMemo(() => projects.filter((p) => !p.archived), [projects]);
  const archivedProjects = useMemo(() => projects.filter((p) => p.archived), [projects]);
  const projectIdSet = useMemo(() => new Set(projects.map((p) => p.id)), [projects]);

  // 归类菜单支持按 Escape 或窗口尺寸变化时自动关闭
  useEffect(() => {
    if (!assignMenu) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setAssignMenu(null);
    };
    const onResize = () => setAssignMenu(null);
    window.addEventListener("keydown", onKey);
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("resize", onResize);
    };
  }, [assignMenu]);

  // 构建项目分组时校验 project_id 是否存在，防止指向已删项目的孤儿记录隐身
  const byProject = useMemo(() => {
    const map: Record<string, Transcript[]> = {};
    for (const t of transcripts) {
      const validPid = t.project_id && projectIdSet.has(t.project_id) ? t.project_id : null;
      const k = validPid || "__inbox__";
      (map[k] ||= []).push(t);
    }
    return map;
  }, [transcripts, projectIdSet]);

  const filteredTranscripts = useMemo(() => {
    if (!kw) return transcripts;
    return transcripts.filter(
      (t) =>
        t.title.toLowerCase().includes(kw) ||
        t.summary?.toLowerCase().includes(kw) ||
        t.progress_note?.toLowerCase().includes(kw) ||
        t.segments.some((s) => s.text.toLowerCase().includes(kw)),
    );
  }, [kw, transcripts]);

  const filteredProjects = useMemo(() => {
    if (!kw) return activeProjects;
    return projects.filter(
      (p) =>
        p.name.toLowerCase().includes(kw) ||
        p.description.toLowerCase().includes(kw) ||
        p.glossary.some((g) => g.toLowerCase().includes(kw)),
    );
  }, [kw, activeProjects, projects]);

  const inboxItems = byProject["__inbox__"] ?? [];
  const currentTranscriptProjectId =
    view.kind === "transcript" ? transcripts.find((t) => t.id === view.id)?.project_id : null;

  const isExpanded = (pid: string) => {
    if (expanded[pid] !== undefined) return expanded[pid];
    return (view.kind === "project" && view.id === pid) || currentTranscriptProjectId === pid;
  };

  const toggleExpand = (pid: string, e: React.MouseEvent) => {
    e.stopPropagation();
    setExpanded((prev) => ({ ...prev, [pid]: !isExpanded(pid) }));
  };

  const startRename = (t: Transcript, e?: React.MouseEvent) => {
    e?.stopPropagation();
    if (savingRenameRef.current) return;
    setAssignMenu(null);
    renameSelectedOnceRef.current = false;
    setRenamingId(t.id);
    setRenameDraft(t.title);
  };

  const commitRename = async (t: Transcript) => {
    if (savingRenameRef.current || renamingIdRef.current !== t.id) return;
    const next = renameDraft.trim();
    if (!next || next === t.title) {
      skipRenameBlurRef.current = true;
      setRenamingId(null);
      return;
    }
    savingRenameRef.current = true;
    setSavingRename(true);
    try {
      await api.renameTranscript(t.id, next);
      // 确认当前仍编辑同一记录，保存成功后才关闭行内输入框
      if (renamingIdRef.current === t.id) {
        skipRenameBlurRef.current = true;
        setRenamingId(null);
      }
    } catch (e) {
      toast(String(e), "error");
      // 保存失败保留编辑态、用户输入草稿与焦点，方便重试或复制
      if (renamingIdRef.current === t.id) {
        skipRenameBlurRef.current = false;
        requestAnimationFrame(() => {
          renameInputRef.current?.focus();
        });
      }
    } finally {
      savingRenameRef.current = false;
      setSavingRename(false);
    }
  };

  const triggerAiRename = async (t: Transcript, e: React.MouseEvent) => {
    e.stopPropagation();
    if (aiNamingId) return;
    setAiNamingId(t.id);
    try {
      const next = await api.aiRenameTranscript(t.id);
      toast(`已命名为「${next}」`);
    } catch (err) {
      toast(String(err), "error");
    } finally {
      setAiNamingId(null);
    }
  };

  const assignToProject = async (t: Transcript, pid: string | null) => {
    setAssignMenu(null);
    try {
      await api.assignTranscriptProject(t.id, pid);
      const p = projects.find((x) => x.id === pid);
      toast(p ? `已移入「${p.name}」` : "已移回未归类");
    } catch (err) {
      toast(String(err), "error");
    }
  };

  const openAssignMenu = (t: Transcript, e: React.MouseEvent<HTMLButtonElement>) => {
    e.stopPropagation();
    const rect = e.currentTarget.getBoundingClientRect();
    setAssignMenu((cur) =>
      cur?.transcriptId === t.id
        ? null
        : {
            transcriptId: t.id,
            rect: { top: rect.top, bottom: rect.bottom, right: rect.right },
          },
    );
  };

  const navBtn = (active: boolean) =>
    `flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-[13px] transition-colors ${
      active ? "bg-hover font-medium text-text" : "text-muted hover:bg-hover hover:text-text"
    }`;

  const renderTranscriptItem = (t: Transcript, compact = false) => {
    const active = view.kind === "transcript" && view.id === t.id;
    const busy = isBusy(t.status) || t.workflow_status === "extracting";
    const isRenaming = renamingId === t.id;
    const isAssignOpen = assignMenu?.transcriptId === t.id;
    const proj = t.project_id ? projects.find((p) => p.id === t.project_id) : undefined;
    // 存在活跃项目，或者当前记录已归属项目（即使所有项目都已归档也应允许移出）时显示归类按钮
    const canManageProject = activeProjects.length > 0 || Boolean(t.project_id);

    return (
      <div
        key={t.id}
        onClick={() => !isRenaming && setView({ kind: "transcript", id: t.id })}
        onDoubleClick={(e) => startRename(t, e)}
        className={`group relative mb-0.5 w-full cursor-pointer rounded-lg text-left transition-colors ${
          compact ? "px-2 py-1.5" : "px-2.5 py-2"
        } ${active ? "bg-hover" : "hover:bg-hover/60"}`}
      >
        <div className="flex items-center gap-1.5">
          {t.source === "recording" ? (
            <Mic size={11.5} className="shrink-0 text-faint" />
          ) : (
            <FileAudio size={11.5} className="shrink-0 text-faint" />
          )}
          {isRenaming ? (
            <div className="flex min-w-0 flex-1 items-center gap-1" onClick={(e) => e.stopPropagation()}>
              <input
                ref={renameInputRef}
                value={renameDraft}
                autoFocus
                readOnly={savingRename}
                onFocus={(e) => {
                  skipRenameBlurRef.current = false;
                  if (!renameSelectedOnceRef.current) {
                    renameSelectedOnceRef.current = true;
                    e.currentTarget.select();
                  }
                }}
                onChange={(e) => setRenameDraft(e.target.value)}
                onBlur={() => {
                  if (savingRenameRef.current) return;
                  if (skipRenameBlurRef.current) {
                    skipRenameBlurRef.current = false;
                    return;
                  }
                  void commitRename(t);
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !isImeComposing(e)) {
                    e.preventDefault();
                    if (!savingRenameRef.current) {
                      void commitRename(t);
                    }
                  } else if (e.key === "Escape") {
                    if (savingRenameRef.current) return;
                    skipRenameBlurRef.current = true;
                    setRenamingId(null);
                  }
                }}
                className={`min-w-0 flex-1 rounded border border-accent bg-panel px-1.5 py-0.5 text-[12.5px] font-medium outline-none ${savingRename ? "opacity-70" : ""}`}
              />
              {savingRename && <Loader2 size={11} className="shrink-0 animate-spin text-accent" />}
            </div>
          ) : (
            <>
              <span
                className={`min-w-0 flex-1 truncate font-medium ${compact ? "text-[12.5px]" : "text-[13px]"}`}
                title="双击可手动重命名"
              >
                {t.title}
              </span>
              {canManageProject && (
                <button
                  type="button"
                  onClick={(e) => openAssignMenu(t, e)}
                  title="归入或切换项目"
                  aria-label="归入或切换项目"
                  className={`shrink-0 rounded p-0.5 text-faint transition-opacity hover:bg-panel hover:text-accent ${
                    isAssignOpen ? "bg-panel text-accent opacity-100" : "opacity-0 group-hover:opacity-100"
                  }`}
                >
                  <FolderInput size={11.5} />
                </button>
              )}
              {t.segments.length > 0 && (
                <button
                  type="button"
                  onClick={(e) => triggerAiRename(t, e)}
                  disabled={aiNamingId === t.id}
                  title="用 AI 自动生成标题"
                  aria-label="用 AI 自动生成标题"
                  className={`shrink-0 rounded p-0.5 text-faint transition-opacity hover:bg-panel hover:text-accent ${
                    aiNamingId === t.id ? "text-accent opacity-100" : "opacity-0 group-hover:opacity-100"
                  }`}
                >
                  {aiNamingId === t.id ? <Loader2 size={11} className="animate-spin" /> : <Sparkles size={11} />}
                </button>
              )}
              <button
                type="button"
                onClick={(e) => startRename(t, e)}
                title="手动重命名"
                aria-label="手动重命名"
                className="shrink-0 rounded p-0.5 text-faint opacity-0 transition-opacity hover:bg-panel hover:text-text group-hover:opacity-100"
              >
                <Pencil size={11} />
              </button>
            </>
          )}
        </div>
        <div className="mt-0.5 flex items-center gap-1.5 pl-[17px] text-[11px] text-faint">
          {kw && proj && (
            <span className="flex items-center gap-1 truncate">
              <span className="h-1.5 w-1.5 rounded-full" style={{ background: proj.color }} />
              <span className="max-w-[70px] truncate">{proj.name}</span>
              <span>·</span>
            </span>
          )}
          <span>{fmtDate(t.created_at)}</span>
          {!compact && t.duration > 0 && <span>· {fmtDuration(t.duration)}</span>}
          {busy && (
            <span className="ml-auto text-accent">
              {t.workflow_status === "extracting" && !isBusy(t.status)
                ? "沉淀中"
                : `${STATUS_LABEL[t.status]}${t.status === "transcribing" && progress[t.id] != null ? ` ${progress[t.id]}%` : ""}`}
            </span>
          )}
          {t.status === "error" && <span className="ml-auto text-danger">出错</span>}
        </div>
      </div>
    );
  };

  const renderProjectItem = (p: Project) => {
    const active = view.kind === "project" && view.id === p.id;
    const items = byProject[p.id] ?? [];
    const openTodos = p.tasks.filter((t) => t.status !== "done").length;
    const open = isExpanded(p.id);

    return (
      <div key={p.id} className="mb-0.5">
        <div
          onClick={() => setView({ kind: "project", id: p.id })}
          className={`group flex cursor-pointer items-center gap-1.5 rounded-lg px-2 py-1.5 transition-colors ${
            active ? "bg-hover font-medium text-text" : "text-muted hover:bg-hover/70 hover:text-text"
          }`}
        >
          <button
            type="button"
            onClick={(e) => toggleExpand(p.id, e)}
            className="flex h-4 w-4 shrink-0 items-center justify-center rounded text-faint hover:text-text"
            aria-label={open ? "收起会议列表" : "展开会议列表"}
          >
            {items.length > 0 ? (open ? <ChevronDown size={12} /> : <ChevronRight size={12} />) : <span className="w-3" />}
          </button>
          <span className="h-2.5 w-2.5 shrink-0 rounded-full" style={{ background: p.color }} />
          <span className="min-w-0 flex-1 truncate text-[13px]">{p.name}</span>
          {openTodos > 0 && (
            <span
              title={`${openTodos} 项进行中待办`}
              className="rounded-full bg-accent-soft px-1.5 py-0.5 text-[10.5px] font-medium tabular-nums text-accent"
            >
              {openTodos}
            </span>
          )}
          <span className="text-[11px] tabular-nums text-faint">{items.length}</span>
        </div>

        {open && items.length > 0 && !kw && (
          <div className="ml-4 mt-0.5 border-l border-line pl-2">
            {items.slice(0, 8).map((t) => renderTranscriptItem(t, true))}
            {items.length > 8 && (
              <button
                type="button"
                onClick={() => setView({ kind: "project", id: p.id, tab: "overview" })}
                className="mb-1 w-full rounded-md px-2 py-1 text-left text-[11.5px] text-faint hover:bg-hover/50 hover:text-accent"
              >
                查看全部 {items.length} 场会议 →
              </button>
            )}
          </div>
        )}
      </div>
    );
  };

  // 计算 Portal 归类菜单的视口自适应坐标（避免底部记录被滚动容器裁切）
  const assignTarget = assignMenu ? transcripts.find((t) => t.id === assignMenu.transcriptId) : undefined;
  const assignMenuStyle: CSSProperties | undefined = assignMenu
    ? (() => {
        const menuW = 192;
        const estH = 260;
        const spaceBelow = window.innerHeight - assignMenu.rect.bottom;
        const openUp = spaceBelow < estH && assignMenu.rect.top > spaceBelow;
        const left = Math.max(8, Math.min(assignMenu.rect.right - menuW, window.innerWidth - menuW - 8));
        return openUp
          ? { left, bottom: Math.max(8, window.innerHeight - assignMenu.rect.top + 4) }
          : { left, top: Math.min(window.innerHeight - 64, assignMenu.rect.bottom + 4) };
      })()
    : undefined;

  return (
    <aside className="flex w-64 shrink-0 flex-col border-r border-line bg-sidebar">
      <div data-tauri-drag-region className="flex h-12 items-end justify-end px-3 pb-1">
        <button
          onClick={() => setView({ kind: "new" })}
          title="新建录音或导入"
          aria-label="新建录音或导入"
          className="rounded-md p-1.5 text-muted hover:bg-hover hover:text-text"
        >
          <Plus size={17} />
        </button>
      </div>

      <div className="flex items-center gap-2 px-4 pb-3 pt-1">
        <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-accent text-accent-fg">
          <AudioLines size={16} strokeWidth={2.4} />
        </div>
        <span className="text-[15px] font-semibold tracking-wide">听记</span>
      </div>

      <div className="px-3 pb-2">
        <button onClick={() => setView({ kind: "new" })} className={navBtn(view.kind === "new")}>
          <Mic size={15} className={recState === "recording" ? "text-red-500" : ""} />
          <span>录音与导入</span>
          {recState !== "idle" && (
            <span
              className={`ml-auto flex items-center gap-1.5 rounded-full px-2 py-0.5 font-mono text-[11px] tabular-nums ${
                recState === "recording"
                  ? "bg-red-500/12 text-red-600 dark:bg-red-500/20 dark:text-red-400"
                  : "bg-amber-500/15 text-amber-700 dark:bg-amber-500/20 dark:text-amber-300"
              }`}
            >
              <span
                className={`h-1.5 w-1.5 rounded-full ${
                  recState === "recording" ? "animate-pulse bg-red-500 dark:bg-red-400" : "bg-amber-500 dark:bg-amber-300"
                }`}
              />
              {recState === "starting"
                ? "启动中"
                : recState === "stopping"
                  ? "保存中"
                  : recState === "paused"
                    ? `暂停 ${fmtClock(recSeconds)}`
                    : fmtClock(recSeconds)}
            </span>
          )}
        </button>
      </div>

      <div className="px-3 pb-2">
        <div className="flex items-center gap-2 rounded-lg bg-hover/70 px-2.5 py-1.5">
          <Search size={13} className="text-faint" />
          <input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="搜索项目、标题和内容"
            className="w-full bg-transparent text-[13px] outline-none placeholder:text-faint"
          />
        </div>
      </div>

      <div
        onScroll={() => assignMenu && setAssignMenu(null)}
        className="flex-1 overflow-y-auto px-3 pb-2"
      >
        {/* 项目工作流区 */}
        <div className="mb-3">
          <div className="mb-1 flex items-center justify-between px-2 pt-1">
            <span className="text-[11px] font-medium tracking-wider text-faint">项目工作流</span>
            <button
              type="button"
              onClick={() =>
                onOpenCreateProject((p) => setView({ kind: "project", id: p.id }), "创建并进入工作台")
              }
              title="新建项目"
              className="flex items-center gap-0.5 rounded px-1.5 py-0.5 text-[11px] text-faint hover:bg-hover hover:text-accent"
            >
              <Plus size={12} /> 新建
            </button>
          </div>

          {filteredProjects.length === 0 && !kw ? (
            <button
              type="button"
              onClick={() =>
                onOpenCreateProject((p) => setView({ kind: "project", id: p.id }), "创建并进入工作台")
              }
              className="w-full rounded-xl border border-dashed border-line px-3 py-3 text-left text-[12px] text-muted transition-colors hover:border-accent hover:bg-accent-soft/40 hover:text-accent"
            >
              <div className="font-medium">+ 创建第一个项目</div>
              <div className="mt-0.5 text-[11px] text-faint">把同主题会议、词表与待办串成工作流</div>
            </button>
          ) : (
            filteredProjects.map(renderProjectItem)
          )}

          {!kw && archivedProjects.length > 0 && (
            <div className="mt-1">
              <button
                type="button"
                onClick={() => setShowArchived((v) => !v)}
                className="flex w-full items-center gap-1.5 rounded-lg px-2 py-1 text-[11.5px] text-faint hover:bg-hover/60 hover:text-muted"
              >
                <Archive size={11.5} />
                <span>已归档项目 ({archivedProjects.length})</span>
                <span className="ml-auto">{showArchived ? <ChevronDown size={11} /> : <ChevronRight size={11} />}</span>
              </button>
              {showArchived && <div className="mt-0.5 opacity-80">{archivedProjects.map(renderProjectItem)}</div>}
            </div>
          )}
        </div>

        {/* 未归类 / 搜索命中记录区 */}
        <div>
          <div className="mb-1 flex items-center justify-between px-2 pt-1">
            <span className="text-[11px] font-medium tracking-wider text-faint">
              {kw ? `匹配记录 (${filteredTranscripts.length})` : projects.length > 0 ? "未归类记录" : "全部记录"}
            </span>
            {!kw && inboxItems.length > 0 && (
              <span className="text-[11px] tabular-nums text-faint">{inboxItems.length}</span>
            )}
          </div>

          {kw ? (
            filteredTranscripts.length === 0 ? (
              <p className="px-2.5 py-5 text-center text-[12px] text-faint">没有匹配的记录</p>
            ) : (
              filteredTranscripts.map((t) => renderTranscriptItem(t))
            )
          ) : inboxItems.length === 0 ? (
            <p className="px-2.5 py-4 text-center text-[12px] text-faint">
              {projects.length > 0 ? "所有记录都已归入项目" : "还没有记录"}
            </p>
          ) : (
            inboxItems.map((t) => renderTranscriptItem(t))
          )}
        </div>
      </div>

      <div className="border-t border-line p-3">
        <button onClick={() => setView({ kind: "models" })} className={navBtn(view.kind === "models")}>
          <Boxes size={15} /> 模型
        </button>
        <button onClick={() => setView({ kind: "settings" })} className={navBtn(view.kind === "settings")}>
          <Settings2 size={15} /> 设置
        </button>
      </div>

      {assignTarget &&
        assignMenuStyle &&
        createPortal(
          <>
            <div
              className="fixed inset-0 z-40"
              onClick={(e) => {
                e.stopPropagation();
                setAssignMenu(null);
              }}
            />
            <div
              style={assignMenuStyle}
              onClick={(e) => e.stopPropagation()}
              className="fixed z-50 w-48 rounded-xl border border-line bg-panel p-1 shadow-xl"
            >
              <div className="px-2 py-1 text-[10.5px] font-medium text-faint">归入项目</div>
              <div className="max-h-60 overflow-y-auto">
                {activeProjects.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    onClick={() => assignToProject(assignTarget, p.id)}
                    className={`flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-[12px] hover:bg-hover ${
                      assignTarget.project_id === p.id ? "bg-hover font-medium text-text" : "text-muted"
                    }`}
                  >
                    <span className="h-2 w-2 shrink-0 rounded-full" style={{ background: p.color }} />
                    <span className="truncate">{p.name}</span>
                  </button>
                ))}
                {activeProjects.length === 0 && (
                  <div className="px-2 py-1.5 text-[11.5px] text-faint">暂无活跃项目</div>
                )}
              </div>
              {assignTarget.project_id && (
                <button
                  type="button"
                  onClick={() => assignToProject(assignTarget, null)}
                  className="mt-0.5 block w-full border-t border-line/60 px-2 py-1.5 text-left text-[12px] text-faint hover:rounded-lg hover:bg-hover hover:text-text"
                >
                  移回未归类
                </button>
              )}
            </div>
          </>,
          document.body,
        )}
    </aside>
  );
}
