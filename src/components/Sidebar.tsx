import { useMemo, useState } from "react";
import { AudioLines, Boxes, FileAudio, Loader2, Mic, Pencil, Plus, Search, Settings2, Sparkles } from "lucide-react";
import type { View } from "../App";
import type { RecState } from "./NewView";
import { api, fmtClock, fmtDate, fmtDuration, isBusy, STATUS_LABEL, Transcript } from "../lib/api";
import { toast } from "./Toast";

export default function Sidebar({
  view,
  setView,
  transcripts,
  progress,
  recState,
  recSeconds,
}: {
  view: View;
  setView: (v: View) => void;
  transcripts: Transcript[];
  progress: Record<string, number>;
  recState: RecState;
  recSeconds: number;
}) {
  const [q, setQ] = useState("");
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [aiNamingId, setAiNamingId] = useState<string | null>(null);

  const filtered = useMemo(() => {
    const k = q.trim().toLowerCase();
    if (!k) return transcripts;
    return transcripts.filter(
      (t) =>
        t.title.toLowerCase().includes(k) ||
        t.summary?.toLowerCase().includes(k) ||
        t.segments.some((s) => s.text.toLowerCase().includes(k)),
    );
  }, [q, transcripts]);

  const startRename = (t: Transcript, e?: React.MouseEvent) => {
    e?.stopPropagation();
    setRenamingId(t.id);
    setRenameDraft(t.title);
  };

  const commitRename = async (t: Transcript) => {
    const next = renameDraft.trim();
    setRenamingId(null);
    if (next && next !== t.title) {
      try {
        await api.renameTranscript(t.id, next);
      } catch (e) {
        toast(String(e), "error");
      }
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

  const navBtn = (active: boolean) =>
    `flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-[13px] transition-colors ${
      active ? "bg-hover font-medium text-text" : "text-muted hover:bg-hover hover:text-text"
    }`;

  return (
    <aside className="flex w-64 shrink-0 flex-col border-r border-line bg-sidebar">
      <div data-tauri-drag-region className="flex h-12 items-end justify-end px-3 pb-1">
        <button
          onClick={() => setView({ kind: "new" })}
          title="新建"
          className="rounded-md p-1.5 text-muted hover:bg-hover hover:text-text"
        >
          <Plus size={17} />
        </button>
      </div>

      <div className="flex items-center gap-2 px-4 pb-3 pt-1">
        <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-accent text-white">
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
                  ? "bg-red-500/12 text-red-600"
                  : "bg-amber-500/15 text-amber-700"
              }`}
            >
              <span
                className={`h-1.5 w-1.5 rounded-full ${
                  recState === "recording" ? "animate-pulse bg-red-500" : "bg-amber-500"
                }`}
              />
              {recState === "paused" ? `暂停 ${fmtClock(recSeconds)}` : fmtClock(recSeconds)}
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
            placeholder="搜索标题和内容"
            className="w-full bg-transparent text-[13px] outline-none placeholder:text-faint"
          />
        </div>
      </div>

      <div className="flex-1 overflow-y-auto px-3 pb-2">
        {filtered.length === 0 && (
          <p className="px-2.5 py-6 text-center text-[12px] text-faint">
            {q ? "没有匹配的记录" : "还没有记录"}
          </p>
        )}
        {filtered.map((t) => {
          const active = view.kind === "transcript" && view.id === t.id;
          const busy = isBusy(t.status);
          const isRenaming = renamingId === t.id;
          return (
            <div
              key={t.id}
              onClick={() => !isRenaming && setView({ kind: "transcript", id: t.id })}
              onDoubleClick={(e) => startRename(t, e)}
              className={`group mb-0.5 w-full cursor-pointer rounded-lg px-2.5 py-2 text-left transition-colors ${
                active ? "bg-hover" : "hover:bg-hover/60"
              }`}
            >
              <div className="flex items-center gap-1.5">
                {t.source === "recording" ? (
                  <Mic size={12} className="shrink-0 text-faint" />
                ) : (
                  <FileAudio size={12} className="shrink-0 text-faint" />
                )}
                {isRenaming ? (
                  <input
                    value={renameDraft}
                    autoFocus
                    onFocus={(e) => e.currentTarget.select()}
                    onClick={(e) => e.stopPropagation()}
                    onChange={(e) => setRenameDraft(e.target.value)}
                    onBlur={() => commitRename(t)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        commitRename(t);
                      } else if (e.key === "Escape") {
                        setRenamingId(null);
                      }
                    }}
                    className="min-w-0 flex-1 rounded border border-accent bg-panel px-1.5 py-0.5 text-[13px] font-medium outline-none"
                  />
                ) : (
                  <>
                    <span className="min-w-0 flex-1 truncate text-[13px] font-medium" title="双击可手动重命名">
                      {t.title}
                    </span>
                    {t.segments.length > 0 && (
                      <button
                        type="button"
                        onClick={(e) => triggerAiRename(t, e)}
                        disabled={aiNamingId === t.id}
                        title="用 AI 自动生成标题"
                        aria-label="用 AI 自动生成标题"
                        className={`shrink-0 rounded p-0.5 text-faint transition-opacity hover:bg-panel hover:text-accent ${
                          aiNamingId === t.id ? "opacity-100 text-accent" : "opacity-0 group-hover:opacity-100"
                        }`}
                      >
                        {aiNamingId === t.id ? <Loader2 size={11.5} className="animate-spin" /> : <Sparkles size={11.5} />}
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={(e) => startRename(t, e)}
                      title="手动重命名"
                      aria-label="手动重命名"
                      className="shrink-0 rounded p-0.5 text-faint opacity-0 transition-opacity hover:bg-panel hover:text-text group-hover:opacity-100"
                    >
                      <Pencil size={11.5} />
                    </button>
                  </>
                )}
              </div>
              <div className="mt-0.5 flex items-center gap-1.5 pl-[18px] text-[11.5px] text-faint">
                <span>{fmtDate(t.created_at)}</span>
                {t.duration > 0 && <span>· {fmtDuration(t.duration)}</span>}
                {busy && (
                  <span className="ml-auto text-accent">
                    {STATUS_LABEL[t.status]}
                    {t.status === "transcribing" && progress[t.id] != null ? ` ${progress[t.id]}%` : ""}
                  </span>
                )}
                {t.status === "error" && <span className="ml-auto text-danger">出错</span>}
              </div>
            </div>
          );
        })}
      </div>

      <div className="border-t border-line p-3">
        <button onClick={() => setView({ kind: "models" })} className={navBtn(view.kind === "models")}>
          <Boxes size={15} /> 模型
        </button>
        <button onClick={() => setView({ kind: "settings" })} className={navBtn(view.kind === "settings")}>
          <Settings2 size={15} /> 设置
        </button>
      </div>
    </aside>
  );
}
