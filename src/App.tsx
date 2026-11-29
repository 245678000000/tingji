import { useCallback, useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, AUDIO_EXTENSIONS, Settings, Transcript } from "./lib/api";
import Sidebar from "./components/Sidebar";
import NewView, { useRecorder } from "./components/NewView";
import TranscriptView from "./components/TranscriptView";
import ModelsView from "./components/ModelsView";
import SettingsView from "./components/SettingsView";
import { Toaster, toast } from "./components/Toast";

export type View =
  | { kind: "new" }
  | { kind: "transcript"; id: string }
  | { kind: "models" }
  | { kind: "settings" };

export default function App() {
  const [view, setView] = useState<View>({ kind: "new" });
  const recorder = useRecorder(setView);
  const [transcripts, setTranscripts] = useState<Transcript[]>([]);
  const [progress, setProgress] = useState<Record<string, number>>({});
  const [settings, setSettings] = useState<Settings | null>(null);
  const [dragging, setDragging] = useState(false);

  const refresh = useCallback(() => api.listTranscripts().then(setTranscripts), []);

  useEffect(() => {
    refresh();
    api.getSettings().then(setSettings);
    const onFocus = () => refresh();
    window.addEventListener("focus", onFocus);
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
      listen<{ id: string; progress: number }>("transcribe-progress", ({ payload }) =>
        setProgress((p) => ({ ...p, [payload.id]: payload.progress })),
      ),
      getCurrentWebview().onDragDropEvent(async (e) => {
        if (e.payload.type === "enter" || e.payload.type === "over") setDragging(true);
        else if (e.payload.type === "leave") setDragging(false);
        else if (e.payload.type === "drop") {
          setDragging(false);
          const paths = e.payload.paths.filter((p) =>
            AUDIO_EXTENSIONS.includes(p.split(".").pop()?.toLowerCase() ?? ""),
          );
          if (!paths.length) return toast("不支持的文件类型", "error");
          const created = await api.importFiles(paths);
          if (created.length === 1) setView({ kind: "transcript", id: created[0].id });
          toast(`已加入 ${created.length} 个文件`);
        }
      }),
    ];
    return () => {
      window.removeEventListener("focus", onFocus);
      unsubs.forEach((p) => p.then((f) => f()));
    };
  }, [refresh]);

  const updateSettings = useCallback((patch: Partial<Settings>) => {
    setSettings((s) => {
      if (!s) return s;
      const next = { ...s, ...patch };
      api.saveSettings(next).catch((e) => toast(String(e), "error"));
      return next;
    });
  }, []);

  const current = useMemo(
    () => (view.kind === "transcript" ? transcripts.find((t) => t.id === view.id) : undefined),
    [view, transcripts],
  );

  const onDelete = async (id: string) => {
    await api.deleteTranscript(id);
    setTranscripts((l) => l.filter((t) => t.id !== id));
    setView({ kind: "new" });
  };

  return (
    <div className="flex h-full">
      <Sidebar
        view={view}
        setView={setView}
        transcripts={transcripts}
        progress={progress}
        recState={recorder.rec}
        recSeconds={recorder.seconds}
      />
      <main className="relative flex min-w-0 flex-1 flex-col bg-bg">
        <div data-tauri-drag-region className="absolute inset-x-0 top-0 z-10 h-10" />
        {settings && view.kind === "new" && (
          <NewView settings={settings} updateSettings={updateSettings} setView={setView} recorder={recorder} />
        )}
        {view.kind === "transcript" && current && (
          <TranscriptView
            key={current.id}
            t={current}
            progress={progress[current.id]}
            onDelete={() => onDelete(current.id)}
          />
        )}
        {settings && view.kind === "models" && (
          <ModelsView settings={settings} updateSettings={updateSettings} />
        )}
        {settings && view.kind === "settings" && (
          <SettingsView settings={settings} updateSettings={updateSettings} setView={setView} />
        )}
        {dragging && (
          <div className="pointer-events-none absolute inset-3 z-20 flex items-center justify-center rounded-2xl border-2 border-dashed border-accent bg-accent-soft/80 text-lg font-medium text-accent backdrop-blur-sm">
            松开以转写这些文件
          </div>
        )}
      </main>
      <Toaster />
    </div>
  );
}
