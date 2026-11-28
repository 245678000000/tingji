import { useMemo, useState } from "react";
import { AudioLines, Boxes, FileAudio, Mic, Plus, Search, Settings2 } from "lucide-react";
import type { View } from "../App";
import { fmtDate, fmtDuration, isBusy, STATUS_LABEL, Transcript } from "../lib/api";

export default function Sidebar({
  view,
  setView,
  transcripts,
  progress,
}: {
  view: View;
  setView: (v: View) => void;
  transcripts: Transcript[];
  progress: Record<string, number>;
}) {
  const [q, setQ] = useState("");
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
          <Mic size={15} /> 录音与导入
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
          return (
            <button
              key={t.id}
              onClick={() => setView({ kind: "transcript", id: t.id })}
              className={`mb-0.5 w-full rounded-lg px-2.5 py-2 text-left transition-colors ${
                active ? "bg-hover" : "hover:bg-hover/60"
              }`}
            >
              <div className="flex items-center gap-1.5">
                {t.source === "recording" ? (
                  <Mic size={12} className="shrink-0 text-faint" />
                ) : (
                  <FileAudio size={12} className="shrink-0 text-faint" />
                )}
                <span className="truncate text-[13px] font-medium">{t.title}</span>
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
            </button>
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
