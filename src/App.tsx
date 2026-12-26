import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { AlertTriangle, FileQuestion, FolderX, Loader2 } from "lucide-react";
import {
  api,
  AUDIO_EXTENSIONS,
  fmtClock,
  Project,
  ProjectReport,
  ProjectSyncSummaryEvent,
  Settings,
  Transcript,
} from "./lib/api";
import Sidebar from "./components/Sidebar";
import NewView, { useRecorder } from "./components/NewView";
import TranscriptView from "./components/TranscriptView";
import ProjectView, { ProjectTab } from "./components/ProjectView";
import CreateProjectModal from "./components/CreateProjectModal";
import ModelsView from "./components/ModelsView";
import SettingsView from "./components/SettingsView";
import { Toaster, toast } from "./components/Toast";

export type View =
  | { kind: "new" }
  | { kind: "project"; id: string; tab?: ProjectTab }
  | { kind: "transcript"; id: string; seekTo?: number }
  | { kind: "models" }
  | { kind: "settings" };

interface CreateModalSession {
  id: number;
  submitLabel?: string;
  afterCreate?: (p: Project) => void;
}

export default function App() {
  const [view, setView] = useState<View>({ kind: "new" });
  const recorder = useRecorder(setView);
  const [projects, setProjects] = useState<Project[]>([]);
  const [transcripts, setTranscripts] = useState<Transcript[]>([]);
  const [progress, setProgress] = useState<Record<string, number>>({});
  const [settings, setSettings] = useState<Settings | null>(null);
  const [secretStatus, setSecretStatus] = useState<{ asr: boolean; llm: boolean }>({ asr: false, llm: false });
  const [dragging, setDragging] = useState(false);

  // 新建项目弹窗会话状态（自增 ID 隔离回调与关闭，防止异步串用）
  const modalSeqRef = useRef(0);
  const [createModal, setCreateModal] = useState<CreateModalSession | null>(null);

  // 录音期间关闭/退出拦截确认弹窗状态
  const [exitConfirmOpen, setExitConfirmOpen] = useState(false);
  const [exitAction, setExitAction] = useState<"idle" | "saving" | "discarding">("idle");
  const exitActionRef = useRef<"idle" | "saving" | "discarding">("idle");

  // 按项目托管跨会议问答与报告生成状态，彻底消除切换项目后的加载态丢失与并发乱序
  const [askingByProject, setAskingByProject] = useState<Record<string, boolean>>({});
  const askingByProjectRef = useRef<Record<string, boolean>>({});
  const [generatingByProject, setGeneratingByProject] = useState<Record<string, string | null>>({});
  const generatingByProjectRef = useRef<Record<string, string | null>>({});

  const viewRef = useRef(view);
  viewRef.current = view;
  const projectsRef = useRef(projects);
  projectsRef.current = projects;
  const transcriptsRef = useRef(transcripts);
  transcriptsRef.current = transcripts;
  const recProjectRef = useRef(recorder.projectId);
  recProjectRef.current = recorder.projectId;
  const getRecStateRef = useRef(recorder.getRecState);
  getRecStateRef.current = recorder.getRecState;
  const syncRecBackendRef = useRef(recorder.syncBackend);
  syncRecBackendRef.current = recorder.syncBackend;
  const setRecProjectRef = useRef(recorder.setProjectId);
  setRecProjectRef.current = recorder.setProjectId;
  const prevRecRef = useRef(recorder.rec);
  const createOpenRef = useRef(Boolean(createModal));
  createOpenRef.current = Boolean(createModal);
  const exitConfirmOpenRef = useRef(exitConfirmOpen);
  exitConfirmOpenRef.current = exitConfirmOpen;

  const refresh = useCallback(() => {
    api.listTranscripts().then(setTranscripts).catch(() => {});
    api.listProjects().then(setProjects).catch(() => {});
  }, []);

  useEffect(() => {
    // 仅在启动时加载全量列表，运行期依靠后端推送事件增量更新，避免切窗口聚焦冲掉未保存草稿
    refresh();
    api.getSettings().then(setSettings).catch(() => {});
    api.secretStatus().then(setSecretStatus).catch(() => {});

    const unsubs = [
      listen<Transcript>("transcript-updated", ({ payload }) => {
        setTranscripts((list) => {
          const i = list.findIndex((t) => t.id === payload.id);
          if (i === -1) return [payload, ...list];
          const next = list.slice();
          next[i] = payload;
          return next;
        });
      }),
      listen<Project>("project-updated", ({ payload }) => {
        setProjects((list) => {
          const i = list.findIndex((p) => p.id === payload.id);
          const next = i === -1 ? [payload, ...list] : list.map((p) => (p.id === payload.id ? payload : p));
          return next.sort((a, b) => Number(a.archived) - Number(b.archived) || b.updated_at.localeCompare(a.updated_at));
        });
        // 仅在录音器空闲态下，项目被归档时自动清空归属；录制/启动/暂停/保存中严禁清空当前录制归属
        if (payload.archived && recProjectRef.current === payload.id && getRecStateRef.current() === "idle") {
          setRecProjectRef.current("");
        }
      }),
      listen<string>("project-deleted", ({ payload }) => {
        setProjects((list) => list.filter((p) => p.id !== payload));
        setView((cur) => (cur.kind === "project" && cur.id === payload ? { kind: "new" } : cur));
        // 删除项目后若仍被录音器选中，立即重置为未归类
        if (recProjectRef.current === payload) {
          setRecProjectRef.current("");
        }
        // 同步清理已删项目的问答/报告托管状态
        delete askingByProjectRef.current[payload];
        setAskingByProject((prev) => {
          if (!(payload in prev)) return prev;
          const next = { ...prev };
          delete next[payload];
          return next;
        });
        delete generatingByProjectRef.current[payload];
        setGeneratingByProject((prev) => {
          if (!(payload in prev)) return prev;
          const next = { ...prev };
          delete next[payload];
          return next;
        });
      }),
      listen<void>("recording-exit-requested", () => {
        if (getRecStateRef.current() === "idle") {
          void syncRecBackendRef.current();
        }
        setExitConfirmOpen(true);
      }),
      listen<{ id: string; progress: number }>("transcribe-progress", ({ payload }) =>
        setProgress((p) => ({ ...p, [payload.id]: payload.progress })),
      ),
      listen<ProjectSyncSummaryEvent>("project-sync-summary", ({ payload }) => {
        const parts: string[] = [];
        if (payload.added_tasks > 0) parts.push(`+${payload.added_tasks} 待办`);
        if (payload.completed_tasks > 0) parts.push(`勾完 ${payload.completed_tasks} 项`);
        if (payload.added_decisions > 0) parts.push(`+${payload.added_decisions} 决策`);
        const detail = parts.length > 0 ? parts.join(" · ") : "已同步本场进展";
        toast(`《${payload.transcript_title}》已沉淀：${detail}`);
      }),
      getCurrentWebview().onDragDropEvent(async (e) => {
        // 模态确认框打开期间屏蔽全局文件拖放，防止后台误导入
        if (createOpenRef.current || exitConfirmOpenRef.current) {
          setDragging(false);
          return;
        }
        if (e.payload.type === "enter" || e.payload.type === "over") setDragging(true);
        else if (e.payload.type === "leave") setDragging(false);
        else if (e.payload.type === "drop") {
          setDragging(false);
          const paths = e.payload.paths.filter((p) =>
            AUDIO_EXTENSIONS.includes(p.split(".").pop()?.toLowerCase() ?? ""),
          );
          if (!paths.length) return toast("不支持的文件类型", "error");
          const curView = viewRef.current;
          let candidateProjectId: string | null = null;
          if (curView.kind === "project") {
            candidateProjectId = curView.id;
          } else if (curView.kind === "transcript") {
            // 停留在已归属某项目的会议详情页时，拖放音视频默认延续归属到该项目
            const curT = transcriptsRef.current.find((t) => t.id === curView.id);
            candidateProjectId = curT?.project_id ?? null;
          } else if (curView.kind === "new" && recProjectRef.current) {
            candidateProjectId = recProjectRef.current;
          }
          const targetProject = candidateProjectId
            ? projectsRef.current.find((p) => p.id === candidateProjectId)
            : undefined;
          const targetProjectId = targetProject ? targetProject.id : null;
          try {
            const created = await api.importFiles(paths, targetProjectId);
            if (created.length === 1 && curView.kind !== "project") {
              setView({ kind: "transcript", id: created[0].id });
            }
            toast(
              targetProject
                ? `已将 ${created.length} 个文件导入项目「${targetProject.name}」`
                : `已加入 ${created.length} 个文件`,
            );
          } catch (err) {
            toast(String(err), "error");
          }
        }
      }),
    ];
    return () => {
      unsubs.forEach((p) => p.then((f) => f()));
    };
  }, [refresh]);

  // 录音结束后回归空闲态时，若原先锁定的归属项目已归档，再自动清空供下次新录音重新选择
  useEffect(() => {
    if (recorder.rec !== "idle" || !recorder.projectId) return;
    const matched = projects.find((p) => p.id === recorder.projectId);
    if (matched?.archived) {
      recorder.setProjectId("");
    }
  }, [recorder.rec, recorder.projectId, recorder.setProjectId, projects]);

  // 退出确认弹窗打开期间支持按 Escape 取消（执行保存/放弃期间禁止关闭）
  useEffect(() => {
    if (!exitConfirmOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && exitActionRef.current === "idle") {
        setExitConfirmOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [exitConfirmOpen]);

  // 仅当录音态由活跃态真正回到 idle（如外部保存刚完成）时，才自动关闭过期的退出确认框
  useEffect(() => {
    const prev = prevRecRef.current;
    prevRecRef.current = recorder.rec;
    if (exitConfirmOpen && prev !== "idle" && recorder.rec === "idle" && exitActionRef.current === "idle") {
      setExitConfirmOpen(false);
    }
  }, [exitConfirmOpen, recorder.rec]);

  // 切换页面时轻量刷新密钥状态，确保在设置页刚保存或清除 API Key 后立即生效
  useEffect(() => {
    api
      .secretStatus()
      .then((next) =>
        setSecretStatus((prev) => (prev.asr === next.asr && prev.llm === next.llm ? prev : next)),
      )
      .catch(() => {});
  }, [view.kind]);

  const updateSettings = useCallback((patch: Partial<Settings>) => {
    setSettings((s) => {
      if (!s) return s;
      const next = { ...s, ...patch };
      api.saveSettings(next).catch((e) => toast(String(e), "error"));
      return next;
    });
  }, []);

  const openCreateProject = useCallback((afterCreate?: (p: Project) => void, submitLabel?: string) => {
    modalSeqRef.current += 1;
    setCreateModal({
      id: modalSeqRef.current,
      submitLabel,
      afterCreate,
    });
  }, []);

  const closeCreateProject = useCallback((closedSessionId: number) => {
    setCreateModal((cur) => (cur && cur.id === closedSessionId ? null : cur));
  }, []);

  const handleProjectCreated = useCallback((p: Project) => {
    setProjects((list) => [p, ...list.filter((x) => x.id !== p.id)]);
  }, []);

  /** 按项目托管跨会议问答的单飞请求态，杜绝切换项目后丢失状态或并发乱序 */
  const handleAskProject = useCallback(async (projectId: string, question: string): Promise<boolean> => {
    const text = question.trim();
    if (!text) return false;
    if (askingByProjectRef.current[projectId]) {
      toast("该项目正在回答上一条提问，请稍候");
      return false;
    }
    askingByProjectRef.current[projectId] = true;
    setAskingByProject((prev) => ({ ...prev, [projectId]: true }));
    try {
      const updated = await api.askProject(projectId, text);
      setProjects((list) => {
        const i = list.findIndex((p) => p.id === updated.id);
        const next = i === -1 ? [updated, ...list] : list.map((p) => (p.id === updated.id ? updated : p));
        return next.sort((a, b) => Number(a.archived) - Number(b.archived) || b.updated_at.localeCompare(a.updated_at));
      });
      return true;
    } catch (err) {
      toast(String(err), "error");
      return false;
    } finally {
      delete askingByProjectRef.current[projectId];
      setAskingByProject((prev) => {
        if (!(projectId in prev)) return prev;
        const next = { ...prev };
        delete next[projectId];
        return next;
      });
    }
  }, []);

  /** 按项目托管报告生成的单飞请求态，切换项目再返回仍持续显示进度 */
  const handleGenerateProjectReport = useCallback(
    async (projectId: string, kind: string, customInstruction?: string): Promise<ProjectReport | null> => {
      if (generatingByProjectRef.current[projectId]) {
        toast("该项目正在生成报告，请稍候");
        return null;
      }
      generatingByProjectRef.current[projectId] = kind;
      setGeneratingByProject((prev) => ({ ...prev, [projectId]: kind }));
      try {
        const updated = await api.generateProjectReport(projectId, kind, customInstruction);
        setProjects((list) => {
          const i = list.findIndex((p) => p.id === updated.id);
          const next = i === -1 ? [updated, ...list] : list.map((p) => (p.id === updated.id ? updated : p));
          return next.sort((a, b) => Number(a.archived) - Number(b.archived) || b.updated_at.localeCompare(a.updated_at));
        });
        toast("报告已生成并存档");
        return updated.reports[0] ?? null;
      } catch (err) {
        toast(String(err), "error");
        return null;
      } finally {
        delete generatingByProjectRef.current[projectId];
        setGeneratingByProject((prev) => {
          if (!(projectId in prev)) return prev;
          const next = { ...prev };
          delete next[projectId];
          return next;
        });
      }
    },
    [],
  );

  /** 录音退出拦截弹窗：保存并退出（仅确认保存成功后才退出应用，绝不丢录音） */
  const handleSaveAndExit = useCallback(async () => {
    if (exitActionRef.current !== "idle") return;
    exitActionRef.current = "saving";
    setExitAction("saving");
    try {
      const res = await recorder.stop(false);
      if (res.ok && res.transcript) {
        await api.forceExitApp();
      } else {
        setExitConfirmOpen(false);
        toast("录音尚未保存成功，已取消退出，请保留在应用内处理", "error");
      }
    } catch (err) {
      setExitConfirmOpen(false);
      toast(`保存并退出失败：${String(err)}`, "error");
    } finally {
      exitActionRef.current = "idle";
      setExitAction("idle");
    }
  }, [recorder]);

  /** 录音退出拦截弹窗：放弃录音并退出 */
  const handleDiscardAndExit = useCallback(async () => {
    if (exitActionRef.current !== "idle") return;
    exitActionRef.current = "discarding";
    setExitAction("discarding");
    try {
      if (recorder.getRecState() !== "idle") {
        await recorder.stop(true);
      }
      await api.forceExitApp();
    } catch (err) {
      setExitConfirmOpen(false);
      toast(`退出失败：${String(err)}`, "error");
    } finally {
      exitActionRef.current = "idle";
      setExitAction("idle");
    }
  }, [recorder]);

  const projectIdSet = useMemo(() => new Set(projects.map((p) => p.id)), [projects]);
  const allTranscriptIds = useMemo(() => new Set(transcripts.map((t) => t.id)), [transcripts]);

  const llmConfigured = useMemo(() => {
    if (!settings) return false;
    const model = settings.llm_model.trim();
    const base = settings.llm_api_base.trim().toLowerCase();
    if (!model || !base) return false;
    if (secretStatus.llm) return true;
    return base.includes("localhost") || base.includes("127.0.0.1") || base.includes("[::1]");
  }, [settings, secretStatus.llm]);

  const currentTranscript = useMemo(
    () => (view.kind === "transcript" ? transcripts.find((t) => t.id === view.id) : undefined),
    [view, transcripts],
  );
  const currentProject = useMemo(
    () => (view.kind === "project" ? projects.find((p) => p.id === view.id) : undefined),
    [view, projects],
  );
  const currentProjectTranscripts = useMemo(
    () => (currentProject ? transcripts.filter((t) => t.project_id === currentProject.id) : []),
    [currentProject, transcripts],
  );
  // 孤儿记录（指向已删除项目）同样归入未归类集合，方便重新关联
  const inboxTranscripts = useMemo(
    () => transcripts.filter((t) => !t.project_id || !projectIdSet.has(t.project_id)),
    [transcripts, projectIdSet],
  );

  const onDeleteTranscript = async (id: string) => {
    const t = transcripts.find((x) => x.id === id);
    try {
      await api.deleteTranscript(id);
      setTranscripts((l) => l.filter((x) => x.id !== id));
      if (t?.project_id && projectIdSet.has(t.project_id)) setView({ kind: "project", id: t.project_id });
      else setView({ kind: "new" });
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const startRecordInProject = useCallback((projectId: string) => {
    // 同步检查最新录音态（含 starting/recording/paused/stopping），杜绝启动窗口竞态切换归属
    if (getRecStateRef.current() !== "idle") {
      toast("当前正在录音，停录后可随时修改归属项目");
      setView({ kind: "new" });
      return;
    }
    setRecProjectRef.current(projectId);
    setView({ kind: "new" });
  }, []);

  const dropProjectName = useMemo(() => {
    if (view.kind === "project") return currentProject?.name;
    if (view.kind === "transcript" && currentTranscript?.project_id) {
      return projects.find((p) => p.id === currentTranscript.project_id)?.name;
    }
    if (view.kind === "new" && recorder.projectId) {
      return projects.find((p) => p.id === recorder.projectId)?.name;
    }
    return undefined;
  }, [view, currentProject, currentTranscript, projects, recorder.projectId]);

  const exitBusy = exitAction !== "idle";
  const recTransitioningOutside =
    !exitBusy && (recorder.rec === "starting" || recorder.rec === "stopping");

  return (
    <div className="flex h-full">
      <Sidebar
        view={view}
        setView={setView}
        projects={projects}
        transcripts={transcripts}
        progress={progress}
        recState={recorder.rec}
        recSeconds={recorder.seconds}
        onOpenCreateProject={openCreateProject}
      />
      <main className="relative flex min-w-0 flex-1 flex-col bg-bg">
        <div data-tauri-drag-region className="absolute inset-x-0 top-0 z-10 h-10" />
        {settings && view.kind === "new" && (
          <NewView
            settings={settings}
            updateSettings={updateSettings}
            setView={setView}
            recorder={recorder}
            projects={projects}
            onOpenCreateProject={openCreateProject}
          />
        )}
        {view.kind === "project" && currentProject && (
          <ProjectView
            key={currentProject.id}
            project={currentProject}
            initialTab={view.tab}
            transcripts={currentProjectTranscripts}
            inboxTranscripts={inboxTranscripts}
            allTranscriptIds={allTranscriptIds}
            settings={settings}
            llmConfigured={llmConfigured}
            progress={progress}
            setView={setView}
            onStartRecordInProject={startRecordInProject}
            onProjectDeleted={() => setView({ kind: "new" })}
            askingProject={Boolean(askingByProject[currentProject.id])}
            onAskProject={handleAskProject}
            generatingReportKind={generatingByProject[currentProject.id] ?? null}
            onGenerateProjectReport={handleGenerateProjectReport}
          />
        )}
        {view.kind === "project" && !currentProject && (
          <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
            <FolderX size={36} className="text-faint" />
            <h2 className="mt-3 text-[16px] font-semibold">该项目不存在或已被删除</h2>
            <p className="mt-1 text-[13px] text-muted">可能已被移除，请返回首页或从左侧选择其他项目。</p>
            <button
              type="button"
              onClick={() => setView({ kind: "new" })}
              className="mt-5 rounded-lg bg-accent px-4 py-2 text-[13px] font-medium text-accent-fg shadow-sm hover:opacity-90"
            >
              返回首页
            </button>
          </div>
        )}
        {view.kind === "transcript" && currentTranscript && (
          <TranscriptView
            key={currentTranscript.id}
            t={currentTranscript}
            seekTo={view.seekTo}
            progress={progress[currentTranscript.id]}
            onDelete={() => onDeleteTranscript(currentTranscript.id)}
            projects={projects}
            setView={setView}
            onOpenCreateProject={openCreateProject}
          />
        )}
        {view.kind === "transcript" && !currentTranscript && (
          <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
            <FileQuestion size={36} className="text-faint" />
            <h2 className="mt-3 text-[16px] font-semibold">该会议记录不存在或已被删除</h2>
            <p className="mt-1 text-[13px] text-muted">原会议记录可能已被删除，请返回首页或从左侧选择其他记录。</p>
            <button
              type="button"
              onClick={() => setView({ kind: "new" })}
              className="mt-5 rounded-lg bg-accent px-4 py-2 text-[13px] font-medium text-accent-fg shadow-sm hover:opacity-90"
            >
              返回首页
            </button>
          </div>
        )}
        {settings && view.kind === "models" && (
          <ModelsView settings={settings} updateSettings={updateSettings} />
        )}
        {settings && view.kind === "settings" && (
          <SettingsView settings={settings} updateSettings={updateSettings} setView={setView} />
        )}
        {dragging && !createModal && !exitConfirmOpen && (
          <div className="pointer-events-none absolute inset-3 z-20 flex items-center justify-center rounded-2xl border-2 border-dashed border-accent bg-accent-soft/80 text-lg font-medium text-accent backdrop-blur-sm">
            {dropProjectName ? `松开以导入到项目「${dropProjectName}」并转写` : "松开以转写这些文件"}
          </div>
        )}
      </main>
      <CreateProjectModal
        open={Boolean(createModal)}
        sessionId={createModal?.id ?? 0}
        submitLabel={createModal?.submitLabel}
        afterCreate={createModal?.afterCreate}
        onClose={closeCreateProject}
        onCreated={handleProjectCreated}
      />
      {exitConfirmOpen && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-[2px]">
          <div
            className="fixed inset-0"
            onClick={() => {
              if (!exitBusy) setExitConfirmOpen(false);
            }}
          />
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="recording-exit-title"
            className="relative z-10 w-full max-w-md rounded-2xl border border-line bg-panel p-6 shadow-2xl"
          >
            <div className="flex items-start gap-3">
              <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-danger/12 text-danger">
                <AlertTriangle size={20} />
              </div>
              <div className="min-w-0 flex-1">
                <h2 id="recording-exit-title" className="text-[16px] font-semibold text-text">
                  当前有未保存的录音，确定要退出吗？
                </h2>
                <p className="mt-1.5 text-[13px] leading-relaxed text-muted">
                  {recTransitioningOutside
                    ? recorder.rec === "stopping"
                      ? "正在保存当前录音，请稍候保存完成后再退出，避免音频写入中断。"
                      : "正在启动音频设备，请稍候片刻再决定是否退出。"
                    : `当前处于${recorder.rec === "paused" ? "暂停录音" : "录音中"}（已录制 ${fmtClock(recorder.seconds)}），直接退出会丢失尚未保存的音频。`}
                </p>
              </div>
            </div>

            <div className="mt-6 flex flex-col gap-2 sm:flex-row sm:justify-end">
              <button
                type="button"
                disabled={exitBusy}
                onClick={() => setExitConfirmOpen(false)}
                className="rounded-lg border border-line px-3.5 py-2 text-[13px] text-muted hover:bg-hover hover:text-text disabled:cursor-not-allowed disabled:opacity-45"
              >
                取消
              </button>
              <button
                type="button"
                disabled={exitBusy || recTransitioningOutside}
                onClick={() => void handleDiscardAndExit()}
                className="flex items-center justify-center gap-1.5 rounded-lg border border-danger/30 bg-danger/10 px-3.5 py-2 text-[13px] font-medium text-danger hover:bg-danger/15 disabled:cursor-not-allowed disabled:opacity-45"
              >
                {exitAction === "discarding" && <Loader2 size={13.5} className="animate-spin" />}
                放弃录音并退出
              </button>
              <button
                type="button"
                disabled={exitBusy || recTransitioningOutside}
                onClick={() => void handleSaveAndExit()}
                className="flex items-center justify-center gap-1.5 rounded-lg bg-accent px-4 py-2 text-[13px] font-medium text-accent-fg shadow-sm hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-45"
              >
                {exitAction === "saving" && <Loader2 size={13.5} className="animate-spin" />}
                保存并退出
              </button>
            </div>
          </div>
        </div>
      )}
      <Toaster />
    </div>
  );
}
