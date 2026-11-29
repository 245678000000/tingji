import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, Mic, MonitorSpeaker, Pause, Play, Square, Trash2, Upload } from "lucide-react";
import type { View } from "../App";
import { api, AUDIO_EXTENSIONS, fmtClock, ModelStatus, RecordSource, Settings } from "../lib/api";
import { Segmented } from "./ModelsView";
import { toast } from "./Toast";

export type RecState = "idle" | "recording" | "paused" | "stopping";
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

const SOURCE_HINT: Record<RecordSource, string> = {
  both: "录下你的麦克风和电脑播放的声音（会议里其他人），适合线上会议",
  mic: "只录麦克风，适合线下会议、访谈和语音备忘",
  system: "只录电脑播放的声音，适合旁听网课、直播和视频",
};

/// 全局录音控制器（挂载在 App 顶层，保证切换页面或重载窗口时绝不丢失正在进行的录音控制状态）。
export function useRecorder(setView: (v: View) => void) {
  const [rec, setRec] = useState<RecState>("idle");
  const [seconds, setSeconds] = useState(0);
  const [micLv, setMicLv] = useState<number[]>(silent);
  const [sysLv, setSysLv] = useState<number[]>(silent);
  const [source, setSource] = useState<RecordSource>(loadSource);
  const [device, setDevice] = useState<string>("");
  const [customTitle, setCustomTitle] = useState<string>("");
  const recRef = useRef(rec);
  recRef.current = rec;
  const titleRef = useRef(customTitle);
  titleRef.current = customTitle;

  const syncBackend = useCallback(async () => {
    try {
      const st = await api.recordingStatus();
      if (st) {
        setSource(st.source);
        setDevice(st.device ?? "");
        setSeconds(st.seconds);
        setRec((cur) => (cur === "stopping" ? cur : st.paused ? "paused" : "recording"));
      } else {
        setRec((cur) => (cur === "stopping" ? cur : "idle"));
      }
    } catch {}
  }, []);

  useEffect(() => {
    syncBackend();
    const un = listen<Level>("record-level", ({ payload }) => {
      setSeconds(payload.seconds);
      // 若前端状态意外处于 idle 但收到了后端实时录音电平，自动恢复为 recording 状态
      if (recRef.current === "idle") {
        syncBackend();
      }
      const shape = (x: number | null) =>
        x == null || recRef.current === "paused" ? 0 : Math.min(1, Math.pow(x, 0.42) * 1.6);
      setMicLv((l) => [...l.slice(1), shape(payload.mic)]);
      setSysLv((l) => [...l.slice(1), shape(payload.system)]);
    });
    return () => {
      un.then((f) => f());
    };
  }, [syncBackend]);

  const pickSource = useCallback((v: string) => {
    setSource(v as RecordSource);
    try {
      localStorage.setItem("record-source", v);
    } catch {}
  }, []);

  const start = useCallback(async () => {
    try {
      await api.startRecording(source, device || null);
      setSeconds(0);
      setMicLv(silent());
      setSysLv(silent());
      setRec("recording");
    } catch (e) {
      // 如果后端已经在录音，立即同步真实状态以展示停止/暂停按钮
      await syncBackend();
      toast(String(e), "error");
    }
  }, [source, device, syncBackend]);

  const stop = useCallback(
    async (discard: boolean) => {
      setRec("stopping");
      try {
        const t = await api.stopRecording(discard, titleRef.current.trim() || undefined);
        setRec("idle");
        setSeconds(0);
        setMicLv(silent());
        setSysLv(silent());
        setCustomTitle("");
        if (t) setView({ kind: "transcript", id: t.id });
      } catch (e) {
        await syncBackend();
        toast(String(e), "error");
      }
    },
    [setView, syncBackend],
  );

  const togglePause = useCallback(async () => {
    const next = recRef.current === "recording";
    await api.pauseRecording(next);
    setRec(next ? "paused" : "recording");
  }, []);

  return {
    rec,
    seconds,
    micLv,
    sysLv,
    source,
    device,
    setDevice,
    customTitle,
    setCustomTitle,
    pickSource,
    start,
    stop,
    togglePause,
  };
}

export type RecorderController = ReturnType<typeof useRecorder>;

export default function NewView({
  settings,
  setView,
  recorder,
}: {
  settings: Settings;
  setView: (v: View) => void;
  recorder: RecorderController;
}) {
  const {
    rec,
    seconds,
    micLv,
    sysLv,
    source,
    device,
    setDevice,
    customTitle,
    setCustomTitle,
    pickSource,
    start,
    stop,
    togglePause,
  } = recorder;
  const [devices, setDevices] = useState<string[]>([]);
  const [models, setModels] = useState<ModelStatus[]>([]);

  useEffect(() => {
    api.listInputDevices().then(setDevices);
    api.listModels().then(setModels);
  }, []);

  const localModel = models.find((m) => m.id === settings.local_model);
  const engineReady = settings.asr_engine === "api" || localModel?.downloaded;
  const engineLabel =
    settings.asr_engine === "api"
      ? `云端 API · ${settings.asr_api_model}`
      : `本地 · ${localModel?.name ?? settings.local_model}`;

  const pick = async () => {
    const sel = await open({ multiple: true, filters: [{ name: "音频 / 视频", extensions: AUDIO_EXTENSIONS }] });
    if (!sel) return;
    const paths = Array.isArray(sel) ? sel : [sel];
    const created = await api.importFiles(paths);
    if (created.length === 1) setView({ kind: "transcript", id: created[0].id });
    else toast(`已加入 ${created.length} 个文件`);
  };

  const active = rec !== "idle";
  const showMic = source !== "system";
  const showSys = source !== "mic";
  const recentMicPeak = Math.max(...micLv.slice(-30));
  const lowMicWarning = rec === "recording" && showMic && seconds >= 4 && recentMicPeak < 0.28;

  return (
    <div className="flex flex-1 flex-col items-center overflow-y-auto px-8 pb-10 pt-16">
      <div className="w-full max-w-xl">
        <h1 className="text-[22px] font-semibold">新的记录</h1>
        <p className="mt-1 text-[13px] text-muted">录下会议或语音，或拖入音频、视频文件。所有内容只保存在这台电脑上。</p>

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

        {/* 录音卡片 */}
        <div className="mt-6 rounded-2xl border border-line bg-panel p-6 shadow-[0_1px_2px_rgba(0,0,0,0.03)]">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 text-[13px] font-medium">
              <span className={`h-2 w-2 rounded-full ${rec === "recording" ? "bg-red-500" : active ? "bg-amber-500" : "bg-faint"}`} />
              {rec === "recording" ? "正在录音" : rec === "paused" ? "已暂停" : rec === "stopping" ? "正在保存…" : "录音"}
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

          <input
            value={customTitle}
            onChange={(e) => setCustomTitle(e.target.value)}
            placeholder="输入本次录音标题（可选，不填默认按时间命名，录完也可随时改名）"
            className="mt-3.5 w-full rounded-lg border border-line bg-bg/60 px-3 py-1.5 text-[13px] outline-none transition-colors placeholder:text-faint focus:border-accent"
          />

          <div className="relative my-6 flex h-20 flex-col justify-center">
            {showMic && (
              <Wave values={micLv} active={active} up={showSys} color="bg-accent" />
            )}
            {showMic && showSys && <div className="h-px bg-line" />}
            {showSys && (
              <Wave values={sysLv} active={active} down={showMic} color="bg-sky-500" />
            )}
          </div>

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
            <p className="mt-2 text-center text-[11.5px] text-amber-600">
              麦克风声音较轻（转写时会自动增强，也可检查麦克风设备或调高系统输入音量）
            </p>
          )}

          <div className="mt-6 flex items-center justify-center gap-4">
            {!active ? (
              <button onClick={start} aria-label="开始录音" className="group relative flex h-16 w-16 items-center justify-center">
                <span className="absolute inset-0 rounded-full bg-accent/20 transition-transform group-hover:scale-110" />
                <span className="relative flex h-12 w-12 items-center justify-center rounded-full bg-accent text-white shadow-md">
                  <Mic size={22} />
                </span>
              </button>
            ) : (
              <>
                <button
                  onClick={() => stop(true)}
                  disabled={rec === "stopping"}
                  title="放弃这段录音"
                  aria-label="放弃这段录音"
                  className="flex h-11 w-11 items-center justify-center rounded-full text-muted hover:bg-hover hover:text-danger"
                >
                  <Trash2 size={18} />
                </button>
                <button
                  onClick={() => stop(false)}
                  disabled={rec === "stopping"}
                  className="relative flex h-16 w-16 items-center justify-center"
                  title="结束并转写"
                  aria-label="结束并转写"
                >
                  {rec === "recording" && <span className="pulse-ring absolute inset-0 rounded-full bg-red-500/30" />}
                  <span className="relative flex h-12 w-12 items-center justify-center rounded-full bg-red-500 text-white shadow-md">
                    <Square size={18} fill="currentColor" />
                  </span>
                </button>
                <button
                  onClick={togglePause}
                  disabled={rec === "stopping"}
                  title={rec === "paused" ? "继续" : "暂停"}
                  aria-label={rec === "paused" ? "继续" : "暂停"}
                  className="flex h-11 w-11 items-center justify-center rounded-full text-muted hover:bg-hover hover:text-text"
                >
                  {rec === "paused" ? <Play size={18} /> : <Pause size={18} />}
                </button>
              </>
            )}
          </div>
          <p className="mt-4 text-center text-[12px] text-faint">
            {active ? "点红色按钮结束，会自动转写" : "点击开始录音"}
          </p>
        </div>

        {/* 导入 */}
        <button
          onClick={pick}
          className="mt-4 flex w-full flex-col items-center gap-2 rounded-2xl border border-dashed border-line px-6 py-8 text-muted transition-colors hover:border-accent hover:bg-accent-soft/40 hover:text-accent"
        >
          <Upload size={22} />
          <span className="text-[13px] font-medium">拖入文件，或点击选择</span>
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
  // up：只向上长（上下两路时的上半），down：只向下长；都不设则上下对称。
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
