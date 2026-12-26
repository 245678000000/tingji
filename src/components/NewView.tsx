import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  AlertCircle,
  AlertTriangle,
  ArrowDown,
  Copy,
  FolderKanban,
  Lock,
  Mic,
  MonitorSpeaker,
  Pause,
  Play,
  Plus,
  Sparkles,
  Square,
  Trash2,
  Upload,
} from "lucide-react";
import type { View } from "../App";
import {
  api,
  AUDIO_EXTENSIONS,
  fmtClock,
  LivePartial,
  LiveSnapshot,
  ModelStatus,
  Project,
  RecordSource,
  Segment,
  Settings,
  Transcript,
} from "../lib/api";
import { Segmented } from "./ModelsView";
import { toast } from "./Toast";

export type RecState = "idle" | "starting" | "recording" | "paused" | "stopping";
export interface StopRecordingResult {
  ok: boolean;
  transcript: Transcript | null;
}
type Level = { mic: number | null; system: number | null; seconds: number };

const BARS = 48;
const silent = () => Array(BARS).fill(0);

function loadSource(): RecordSource {
  try {
    const v = localStorage.getItem("record-source");
    if (v === "both" || v === "mic" || v === "system") return v;
  } catch {}
  return "both";
}

function loadLiveMode(): boolean {
  try {
    const v = localStorage.getItem("record-live");
    if (v === "0" || v === "false") return false;
  } catch {}
  return true;
}

const SOURCE_HINT: Record<RecordSource, string> = {
  both: "录下你的麦克风和电脑播放的声音（会议里其他人），适合线上会议",
  mic: "只录麦克风，适合线下会议、访谈和语音备忘",
  system: "只录电脑播放的声音，适合旁听网课、直播和视频",
};

/**
 * 全局录音控制器（挂载在 App 顶层，仅维护低频状态与按整秒去重的计时器，
 * 高频音频电平波形下沉至 NewView 内部组件独立监听，彻底避免整树每秒 10 次重渲染）。
 */
export function useRecorder(setView: (v: View) => void) {
  const [rec, setRec] = useState<RecState>("idle");
  const [seconds, setSeconds] = useState(0);
  const [source, setSource] = useState<RecordSource>(loadSource);
  const [liveMode, setLiveMode] = useState<boolean>(loadLiveMode);
  const [device, setDevice] = useState<string>("");
  const [projectId, setProjectId] = useState<string>("");
  const [customTitle, setCustomTitle] = useState<string>("");
  const [liveSegments, setLiveSegments] = useState<Segment[]>([]);
  const [livePartials, setLivePartials] = useState<LivePartial[]>([]);
  const [liveError, setLiveError] = useState<string | null>(null);

  const recRef = useRef(rec);
  recRef.current = rec;
  const titleRef = useRef(customTitle);
  titleRef.current = customTitle;
  const projectRef = useRef(projectId);
  projectRef.current = projectId;

  const syncBackend = useCallback(async (force = false) => {
    try {
      const st = await api.recordingStatus();
      if (st) {
        setSource(st.source);
        setDevice(st.device ?? "");
        setProjectId(st.project_id ?? "");
        setSeconds(Math.max(0, Math.floor(st.seconds)));
        setLiveMode(st.live);
        if (st.live_snapshot) {
          setLiveSegments(st.live_snapshot.segments);
          setLivePartials(st.live_snapshot.partials);
          setLiveError(st.live_snapshot.error);
        }
        const nextState: RecState = st.paused ? "paused" : "recording";
        // 强制同步时无条件覆盖 starting/stopping 中间态，防止异常后卡死
        if (force || (recRef.current !== "stopping" && recRef.current !== "starting")) {
          recRef.current = nextState;
          setRec(nextState);
        }
      } else {
        if (force || (recRef.current !== "stopping" && recRef.current !== "starting")) {
          recRef.current = "idle";
          setRec("idle");
          if (force) {
            setSeconds(0);
            setLiveSegments([]);
            setLivePartials([]);
            setLiveError(null);
          }
        }
      }
    } catch {
      // 强制同步若连状态查询都失败，兜底解除 starting/stopping 以恢复按钮可操作
      if (force) {
        recRef.current = "idle";
        setRec("idle");
      }
    }
  }, []);

  useEffect(() => {
    void syncBackend();
    const unLevel = listen<Level>("record-level", ({ payload }) => {
      // 仅按整秒变化更新计时器，避免高频电平推送引发顶层重渲染
      const wholeSec = Math.max(0, Math.floor(payload.seconds));
      setSeconds((prev) => (prev === wholeSec ? prev : wholeSec));
      if (recRef.current === "idle") {
        void syncBackend();
      }
    });
    const unLive = listen<LiveSnapshot>("live-transcript", ({ payload }) => {
      setLiveSegments(payload.segments);
      setLivePartials(payload.partials);
      setLiveError(payload.error);
    });
    return () => {
      unLevel.then((f) => f());
      unLive.then((f) => f());
    };
  }, [syncBackend]);

  const pickSource = useCallback((v: string) => {
    setSource(v as RecordSource);
    try {
      localStorage.setItem("record-source", v);
    } catch {}
  }, []);

  const pickLiveMode = useCallback((v: boolean) => {
    setLiveMode(v);
    try {
      localStorage.setItem("record-live", v ? "1" : "0");
    } catch {}
  }, []);

  const getRecState = useCallback(() => recRef.current, []);

  const start = useCallback(async () => {
    if (recRef.current !== "idle") return;
    // 立刻同步置为 starting，阻断启动窗口期内重复启动或切换归属项目
    recRef.current = "starting";
    setRec("starting");
    try {
      setLiveSegments([]);
      setLivePartials([]);
      setLiveError(null);
      await api.startRecording(source, device || null, liveMode, projectRef.current || null);
      setSeconds(0);
      recRef.current = "recording";
      setRec("recording");
    } catch (e) {
      // 启动失败后强制按后端状态恢复（无活跃录音则回到 idle）
      await syncBackend(true);
      toast(String(e), "error");
    }
  }, [source, device, liveMode, syncBackend]);

  const stop = useCallback(
    async (discard: boolean): Promise<StopRecordingResult> => {
      if (recRef.current === "idle" || recRef.current === "starting" || recRef.current === "stopping") {
        return { ok: false, transcript: null };
      }
      recRef.current = "stopping";
      setRec("stopping");
      try {
        const t = await api.stopRecording(
          discard,
          titleRef.current.trim() || undefined,
          projectRef.current || null,
        );
        recRef.current = "idle";
        setRec("idle");
        setSeconds(0);
        setCustomTitle("");
        setLiveSegments([]);
        setLivePartials([]);
        setLiveError(null);
        if (t) setView({ kind: "transcript", id: t.id });
        return { ok: true, transcript: t };
      } catch (e) {
        // 停录失败时必须强制解除 stopping 并同步后端真实状态，避免界面永久卡死
        await syncBackend(true);
        toast(String(e), "error");
        return { ok: false, transcript: null };
      }
    },
    [setView, syncBackend],
  );

  const togglePause = useCallback(async () => {
    if (recRef.current !== "recording" && recRef.current !== "paused") return;
    const next = recRef.current === "recording";
    try {
      await api.pauseRecording(next);
      const nextState: RecState = next ? "paused" : "recording";
      recRef.current = nextState;
      setRec(nextState);
    } catch (e) {
      await syncBackend(true);
      toast(String(e), "error");
    }
  }, [syncBackend]);

  return {
    rec,
    getRecState,
    syncBackend,
    seconds,
    source,
    liveMode,
    device,
    setDevice,
    projectId,
    setProjectId,
    customTitle,
    setCustomTitle,
    liveSegments,
    livePartials,
    liveError,
    pickSource,
    pickLiveMode,
    start,
    stop,
    togglePause,
  };
}

export type RecorderController = ReturnType<typeof useRecorder>;

/** 独立监听高频音频电平的波形组件，将每秒约 10 次重渲染完全隔离在波形区域内。 */
function RecorderWaveform({
  rec,
  showMic,
  showSys,
  seconds,
  onLowMicChange,
}: {
  rec: RecState;
  showMic: boolean;
  showSys: boolean;
  seconds: number;
  onLowMicChange: (low: boolean) => void;
}) {
  const [micLv, setMicLv] = useState<number[]>(silent);
  const [sysLv, setSysLv] = useState<number[]>(silent);
  const recRef = useRef(rec);
  recRef.current = rec;
  const active = rec !== "idle";

  useEffect(() => {
    if (rec === "idle") {
      setMicLv(silent());
      setSysLv(silent());
    }
  }, [rec]);

  useEffect(() => {
    const unLevel = listen<Level>("record-level", ({ payload }) => {
      const shape = (x: number | null) =>
        x == null || recRef.current === "paused" ? 0 : Math.min(1, Math.pow(x, 0.42) * 1.6);
      setMicLv((l) => [...l.slice(1), shape(payload.mic)]);
      setSysLv((l) => [...l.slice(1), shape(payload.system)]);
    });
    return () => {
      unLevel.then((f) => f());
    };
  }, []);

  const recentMicPeak = Math.max(...micLv.slice(-30));
  const lowMicWarning = rec === "recording" && showMic && seconds >= 4 && recentMicPeak < 0.28;

  useEffect(() => {
    onLowMicChange(lowMicWarning);
  }, [lowMicWarning, onLowMicChange]);

  return (
    <div className="relative my-5 flex h-20 flex-col justify-center">
      {showMic && <Wave values={micLv} active={active} up={showSys} color="bg-accent" />}
      {showMic && showSys && <div className="h-px bg-line" />}
      {showSys && <Wave values={sysLv} active={active} down={showMic} color="bg-sky-500" />}
    </div>
  );
}

export default function NewView({
  settings,
  updateSettings,
  setView,
  recorder,
  projects,
  onOpenCreateProject,
}: {
  settings: Settings;
  updateSettings: (p: Partial<Settings>) => void;
  setView: (v: View) => void;
  recorder: RecorderController;
  projects: Project[];
  onOpenCreateProject: (afterCreate?: (p: Project) => void, submitLabel?: string) => void;
}) {
  const {
    rec,
    seconds,
    source,
    liveMode,
    device,
    setDevice,
    projectId,
    setProjectId,
    customTitle,
    setCustomTitle,
    liveSegments,
    livePartials,
    liveError,
    pickSource,
    pickLiveMode,
    start,
    stop,
    togglePause,
  } = recorder;
  const [devices, setDevices] = useState<string[]>([]);
  const [models, setModels] = useState<ModelStatus[]>([]);
  const [lowMicWarning, setLowMicWarning] = useState(false);

  useEffect(() => {
    api.listInputDevices().then(setDevices).catch(() => {});
    api.listModels().then(setModels).catch(() => {});
  }, []);

  const activeProjects = projects.filter((p) => !p.archived);
  const selectedProject = projects.find((p) => p.id === projectId);

  const localModel = models.find((m) => m.id === settings.local_model);
  const svDownloaded = models.some((m) => m.id === "sense-voice-small" && m.downloaded);
  const engineReady = settings.asr_engine === "api" || localModel?.downloaded;
  const engineLabel =
    settings.asr_engine === "api"
      ? `云端 API · ${settings.asr_api_model}`
      : `本地 · ${localModel?.name ?? settings.local_model}`;
  const isSenseVoice = settings.asr_engine === "local" && settings.local_model === "sense-voice-small";

  const pick = async () => {
    try {
      const sel = await open({ multiple: true, filters: [{ name: "音频 / 视频", extensions: AUDIO_EXTENSIONS }] });
      if (!sel) return;
      const paths = Array.isArray(sel) ? sel : [sel];
      const created = await api.importFiles(paths, projectId || null);
      if (created.length === 1) setView({ kind: "transcript", id: created[0].id });
      else
        toast(
          selectedProject
            ? `已加入「${selectedProject.name}」的 ${created.length} 个文件`
            : `已加入 ${created.length} 个文件`,
        );
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const active = rec !== "idle";
  const showMic = source !== "system";
  const showSys = source !== "mic";

  return (
    <div className="flex flex-1 flex-col items-center overflow-y-auto px-8 pb-10 pt-16">
      <div className="w-full max-w-xl">
        <h1 className="text-[22px] font-semibold">新的记录</h1>
        <p className="mt-1 text-[13px] text-muted">录下会议或语音，或拖入音频、视频文件。归属到项目后将自动继承词表并沉淀待办与决策。</p>

        {!engineReady && (
          <button
            onClick={() => setView({ kind: "models" })}
            className="mt-5 flex w-full items-center gap-2.5 rounded-xl border border-accent/30 bg-accent-soft px-4 py-3 text-left text-[13px] text-accent"
          >
            <AlertTriangle size={16} className="shrink-0" />
            <span>
              本地转写模型还没下载。<b>去下载模型 →</b>　或在设置里改用云端 API。
            </span>
          </button>
        )}

        {/* 归属项目选择器 */}
        <div className="mt-5 rounded-2xl border border-line bg-panel px-4 py-3 shadow-[0_1px_2px_rgba(0,0,0,0.02)]">
          <div className="flex flex-wrap items-center gap-2">
            <span className="flex items-center gap-1.5 text-[12.5px] font-medium text-muted">
              <FolderKanban size={14} className="text-accent" />
              归属项目
            </span>
            <div className="flex min-w-0 flex-1 items-center gap-2">
              {selectedProject && (
                <span className="h-2.5 w-2.5 shrink-0 rounded-full" style={{ background: selectedProject.color }} />
              )}
              <select
                value={projectId}
                disabled={active}
                onChange={(e) => setProjectId(e.target.value)}
                title={active ? "录音中已锁定归属，停录后可随时调整" : "选择归属项目"}
                className="min-w-0 flex-1 rounded-lg border border-line bg-bg/70 px-2.5 py-1 text-[13px] outline-none transition-colors hover:border-accent/50 focus:border-accent disabled:cursor-not-allowed disabled:opacity-60"
              >
                <option value="">未归类（仅单次录音）</option>
                {/* 录音期间若当前归属项目被归档，仍保留其显示选项避免下拉框回退为空白 */}
                {selectedProject?.archived && (
                  <option value={selectedProject.id}>{selectedProject.name}（已归档）</option>
                )}
                {activeProjects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
              <button
                type="button"
                disabled={active}
                onClick={() =>
                  onOpenCreateProject((p) => {
                    if (recorder.getRecState() === "idle") setProjectId(p.id);
                  }, "创建并关联")
                }
                title={active ? "录音中已锁定归属，停录后可随时调整" : "新建项目并关联"}
                className="flex shrink-0 items-center gap-1 rounded-lg border border-line px-2.5 py-1 text-[12px] text-muted hover:bg-hover hover:text-text disabled:cursor-not-allowed disabled:opacity-50"
              >
                <Plus size={12.5} /> 新建项目
              </button>
            </div>
          </div>
          {active && (
            <div className="mt-2 flex items-center gap-1.5 text-[11.5px] text-faint">
              <Lock size={11.5} className="shrink-0" />
              <span>录音中已锁定归属，停录后可随时调整</span>
            </div>
          )}
          {selectedProject && (
            <div className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1 text-[11.5px] text-muted">
              <Sparkles size={12} className="shrink-0 text-accent" />
              <span>
                工作流已联动：
                {selectedProject.glossary.length > 0 ? `继承 ${selectedProject.glossary.length} 个术语` : "通用词表"}
                {selectedProject.members.length > 0 ? ` · ${selectedProject.members.length} 位常驻成员` : ""}
                {selectedProject.workflow.auto_extract ? " · 纪要后自动沉淀待办与决策" : " · 手动沉淀台账"}
              </span>
              <button
                type="button"
                onClick={() => setView({ kind: "project", id: selectedProject.id })}
                className="ml-auto text-accent hover:underline"
              >
                进入项目工作台 →
              </button>
            </div>
          )}
        </div>

        {/* 录音卡片 */}
        <div className="mt-4 rounded-2xl border border-line bg-panel p-6 shadow-[0_1px_2px_rgba(0,0,0,0.03)]">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 text-[13px] font-medium">
              <span className={`h-2 w-2 rounded-full ${rec === "recording" ? "bg-red-500" : active ? "bg-amber-500" : "bg-faint"}`} />
              {rec === "recording"
                ? "正在录音"
                : rec === "starting"
                  ? "正在启动…"
                  : rec === "paused"
                    ? "已暂停"
                    : rec === "stopping"
                      ? "正在保存…"
                      : "录音"}
            </div>
            <div className={active ? "pointer-events-none opacity-50" : ""}>
              <Segmented
                value={source}
                onChange={pickSource}
                options={[
                  ["both", "麦克风 + 系统声音"],
                  ["mic", "仅麦克风"],
                  ["system", "仅系统声音"],
                ]}
              />
            </div>
          </div>
          <p className="mt-2 text-[12px] text-faint">{SOURCE_HINT[source]}</p>

          <div className="mt-3 flex flex-wrap items-center justify-between gap-2">
            <div className={active ? "pointer-events-none opacity-50" : ""}>
              <Segmented
                value={liveMode ? "live" : "record"}
                onChange={(v) => pickLiveMode(v === "live")}
                options={[
                  ["live", "实时转写"],
                  ["record", "纯录音"],
                ]}
              />
            </div>
            <span className="flex items-center gap-2 text-[11.5px] text-faint">
              <span>
                {liveMode
                  ? isSenseVoice
                    ? "本地极速流式出字（延迟 ~0.3s）"
                    : settings.asr_engine === "api"
                      ? "云端 API 按句受网速影响（约 1~3s）"
                      : "每说完一句自动更新"
                  : "录音时不跑识别，结束再转写"}
              </span>
              {liveMode && !isSenseVoice && svDownloaded && !active && (
                <button
                  type="button"
                  onClick={() => updateSettings({ asr_engine: "local", local_model: "sense-voice-small" })}
                  className="rounded-md bg-accent-soft px-2 py-0.5 font-medium text-accent hover:opacity-85"
                >
                  切回本地极速
                </button>
              )}
            </span>
          </div>

          <input
            value={customTitle}
            onChange={(e) => setCustomTitle(e.target.value)}
            placeholder="输入本次录音标题（可选，不填默认按时间命名，录完也可随时改名）"
            className="mt-3.5 w-full rounded-lg border border-line bg-bg/60 px-3 py-1.5 text-[13px] outline-none transition-colors placeholder:text-faint focus:border-accent"
          />

          <RecorderWaveform
            rec={rec}
            showMic={showMic}
            showSys={showSys}
            seconds={seconds}
            onLowMicChange={setLowMicWarning}
          />

          <div className="mb-1 flex items-center justify-center gap-4 text-[11.5px] text-faint">
            {showMic && (
              <span className="flex items-center gap-1.5">
                <Mic size={12} className="text-accent" />
                <select
                  value={device}
                  disabled={active}
                  onChange={(e) => setDevice(e.target.value)}
                  className="max-w-[200px] truncate bg-transparent outline-none hover:text-text disabled:opacity-60"
                >
                  <option value="">系统默认麦克风</option>
                  {devices.map((d) => (
                    <option key={d} value={d}>
                      {d}
                    </option>
                  ))}
                </select>
              </span>
            )}
            {showSys && (
              <span className="flex items-center gap-1.5">
                <MonitorSpeaker size={12} className="text-sky-500" /> 系统声音
              </span>
            )}
          </div>

          <div className="text-center font-mono text-[34px] font-light tabular-nums tracking-wider">
            {fmtClock(seconds)}
          </div>

          {lowMicWarning && (
            <p className="mt-2 text-center text-[11.5px] text-amber-600 dark:text-amber-400">
              麦克风声音较轻（转写时会自动增强，也可检查麦克风设备或调高系统输入音量）
            </p>
          )}

          <div className="mt-6 flex items-center justify-center gap-4">
            {!active ? (
              <button onClick={start} aria-label="开始录音" className="group relative flex h-16 w-16 items-center justify-center">
                <span className="absolute inset-0 rounded-full bg-accent/20 transition-transform group-hover:scale-110" />
                <span className="relative flex h-12 w-12 items-center justify-center rounded-full bg-accent text-accent-fg shadow-md">
                  <Mic size={22} />
                </span>
              </button>
            ) : (
              <>
                <button
                  onClick={() => void stop(true)}
                  disabled={rec === "stopping" || rec === "starting"}
                  title="放弃这段录音"
                  aria-label="放弃这段录音"
                  className="flex h-11 w-11 items-center justify-center rounded-full text-muted hover:bg-hover hover:text-danger disabled:cursor-not-allowed disabled:opacity-45"
                >
                  <Trash2 size={18} />
                </button>
                <button
                  onClick={() => void stop(false)}
                  disabled={rec === "stopping" || rec === "starting"}
                  className="relative flex h-16 w-16 items-center justify-center disabled:cursor-not-allowed disabled:opacity-55"
                  title="结束并转写"
                  aria-label="结束并转写"
                >
                  {rec === "recording" && <span className="pulse-ring absolute inset-0 rounded-full bg-red-500/30" />}
                  <span className="relative flex h-12 w-12 items-center justify-center rounded-full bg-red-500 text-white shadow-md">
                    <Square size={18} fill="currentColor" />
                  </span>
                </button>
                <button
                  onClick={() => void togglePause()}
                  disabled={rec === "stopping" || rec === "starting"}
                  title={rec === "paused" ? "继续" : "暂停"}
                  aria-label={rec === "paused" ? "继续" : "暂停"}
                  className="flex h-11 w-11 items-center justify-center rounded-full text-muted hover:bg-hover hover:text-text disabled:cursor-not-allowed disabled:opacity-45"
                >
                  {rec === "paused" ? <Play size={18} /> : <Pause size={18} />}
                </button>
              </>
            )}
          </div>
          <p className="mt-4 text-center text-[12px] text-faint">
            {rec === "starting"
              ? "正在初始化音频设备…"
              : rec === "stopping"
                ? "正在保存录音并准备转写…"
                : active
                  ? liveMode
                    ? "点红色按钮结束，立刻出稿"
                    : "点红色按钮结束，会自动转写"
                  : "点击开始录音"}
          </p>
        </div>

        {/* 实时字幕面板 */}
        {active && liveMode && (
          <LiveTranscriptPanel
            rec={rec}
            segments={liveSegments}
            partials={livePartials}
            error={liveError}
          />
        )}

        {/* 导入 */}
        <button
          onClick={pick}
          className="mt-4 flex w-full flex-col items-center gap-2 rounded-2xl border border-dashed border-line px-6 py-8 text-muted transition-colors hover:border-accent hover:bg-accent-soft/40 hover:text-accent"
        >
          <Upload size={22} />
          <span className="text-[13px] font-medium">
            {selectedProject ? `拖入文件，或点击导入到「${selectedProject.name}」` : "拖入文件，或点击选择"}
          </span>
          <span className="text-[12px] text-faint">MP3 · WAV · M4A · FLAC · MP4 · MOV 等，可多选</span>
        </button>

        <div className="mt-6 flex items-center justify-center gap-2 text-[12px] text-faint">
          <span>转写引擎：{engineLabel}</span>
          <span>·</span>
          <button onClick={() => setView({ kind: "settings" })} className="hover:text-accent">
            更改
          </button>
        </div>
      </div>
    </div>
  );
}

function LiveSpeakerBadge({ speaker }: { speaker?: string | null }) {
  if (!speaker) return null;
  const isMe = speaker === "me";
  return (
    <span
      className={`shrink-0 rounded px-1.5 py-0.5 text-[11px] font-medium ${
        isMe ? "bg-accent-soft text-accent" : "bg-sky-500/12 text-sky-600 dark:bg-sky-500/20 dark:text-sky-400"
      }`}
    >
      {isMe ? "我" : "对方"}
    </span>
  );
}

function LiveTranscriptPanel({
  rec,
  segments,
  partials,
  error,
}: {
  rec: RecState;
  segments: Segment[];
  partials: LivePartial[];
  error: string | null;
}) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const [stickBottom, setStickBottom] = useState(true);

  const scrollToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    setStickBottom(true);
  }, []);

  useEffect(() => {
    if (stickBottom) {
      const el = scrollRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    }
  }, [segments, partials, stickBottom]);

  const onScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 36;
    setStickBottom(nearBottom);
  };

  const copyLive = async () => {
    const lines = segments.map((s) => {
      const who = s.speaker === "me" ? "我：" : s.speaker === "other" ? "对方：" : "";
      return `[${fmtClock(s.start)}] ${who}${s.text}`;
    });
    for (const p of partials) {
      const who = p.speaker === "me" ? "我：" : p.speaker === "other" ? "对方：" : "";
      lines.push(`[${fmtClock(p.start)}] ${who}${p.text}`);
    }
    if (!lines.length) return;
    try {
      await navigator.clipboard.writeText(lines.join("\n"));
      toast("已复制当前实时文本");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const empty = segments.length === 0 && partials.length === 0;

  return (
    <div className="relative mt-4 rounded-2xl border border-line bg-panel shadow-[0_1px_2px_rgba(0,0,0,0.03)]">
      <div className="flex items-center justify-between border-b border-line px-4 py-2.5">
        <div className="flex items-center gap-2 text-[12.5px] font-medium">
          <span
            className={`h-2 w-2 rounded-full ${
              rec === "recording" ? "animate-pulse bg-emerald-500" : "bg-amber-500"
            }`}
          />
          <span>实时转写</span>
          {segments.length > 0 && <span className="text-faint">· {segments.length} 句</span>}
        </div>
        <button
          type="button"
          onClick={copyLive}
          disabled={empty}
          className="flex items-center gap-1 rounded-md px-2 py-1 text-[12px] text-muted hover:bg-hover hover:text-text disabled:opacity-40"
        >
          <Copy size={12.5} /> 复制
        </button>
      </div>

      {error && (
        <div className="flex items-center gap-2 border-b border-line bg-danger/10 px-4 py-2 text-[12px] text-danger">
          <AlertCircle size={13.5} className="shrink-0" />
          <span className="truncate">{error}</span>
        </div>
      )}

      <div ref={scrollRef} onScroll={onScroll} className="h-60 overflow-y-auto px-4 py-3">
        {empty ? (
          <p className="flex h-full items-center justify-center text-[12.5px] text-faint">
            {rec === "starting"
              ? "正在启动音频设备与实时转写…"
              : rec === "paused"
                ? "录音已暂停"
                : "正在聆听，说完一句后文字会实时显示在这里…"}
          </p>
        ) : (
          <div className="space-y-2">
            {segments.map((s, i) => (
              <div key={i} className="flex items-baseline gap-2.5 text-[13.5px] leading-relaxed">
                <span className="w-11 shrink-0 font-mono text-[11.5px] tabular-nums text-faint">
                  {fmtClock(s.start)}
                </span>
                <LiveSpeakerBadge speaker={s.speaker} />
                <span className="selectable flex-1 text-text">{s.text}</span>
              </div>
            ))}
            {partials.map((p, i) => (
              <div key={`p-${i}`} className="flex items-baseline gap-2.5 text-[13.5px] italic leading-relaxed text-muted">
                <span className="w-11 shrink-0 font-mono text-[11.5px] tabular-nums text-faint">
                  {fmtClock(p.start)}
                </span>
                <LiveSpeakerBadge speaker={p.speaker} />
                <span className="flex-1">
                  {p.text}
                  <span className="ml-0.5 inline-block h-3.5 w-[2px] animate-pulse bg-accent align-middle" />
                </span>
              </div>
            ))}
          </div>
        )}
      </div>

      {!stickBottom && (
        <button
          type="button"
          onClick={scrollToBottom}
          className="absolute bottom-3 right-4 flex items-center gap-1 rounded-full border border-line bg-panel px-2.5 py-1 text-[11.5px] text-muted shadow-md hover:text-text"
        >
          <ArrowDown size={12} /> 回到底部
        </button>
      )}
    </div>
  );
}

function Wave({
  values,
  active,
  color,
  up,
  down,
}: {
  values: number[];
  active: boolean;
  color: string;
  up?: boolean;
  down?: boolean;
}) {
  const h = up || down ? 38 : 76;
  return (
    <div className={`flex justify-center gap-[3px] ${up ? "items-end" : down ? "items-start" : "items-center"}`} style={{ height: h }}>
      {values.map((v, i) => (
        <div
          key={i}
          className={`w-[4px] transition-[height] duration-100 ${up ? "rounded-t-full" : down ? "rounded-b-full" : "rounded-full"} ${
            active ? color : "bg-line"
          }`}
          style={{ height: `${Math.max(3, v * h)}px`, opacity: active ? 0.35 + v * 0.65 : 1 }}
        />
      ))}
    </div>
  );
}
