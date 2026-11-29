import { useEffect, useMemo, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { marked } from "marked";
import DOMPurify from "dompurify";
import {
  AlertCircle,
  Copy,
  Download,
  FileAudio,
  FolderOpen,
  Loader2,
  Pause,
  Pencil,
  Play,
  RefreshCw,
  Sparkles,
  Trash2,
} from "lucide-react";
import {
  api,
  ExportFormat,
  exportContent,
  fmtClock,
  fmtDate,
  fmtDuration,
  isBusy,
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

export default function TranscriptView({
  t,
  progress,
  onDelete,
}: {
  t: Transcript;
  progress?: number;
  onDelete: () => void;
}) {
  const [tab, setTab] = useState<Tab>(t.summary ? "summary" : "transcript");
  const [title, setTitle] = useState(t.title);
  const [editingSummary, setEditingSummary] = useState(false);
  const [summaryDraft, setSummaryDraft] = useState("");
  const [editIdx, setEditIdx] = useState<number | null>(null);
  const [draft, setDraft] = useState("");
  const [menu, setMenu] = useState(false);
  const [confirmDel, setConfirmDel] = useState(false);
  const [playing, setPlaying] = useState(false);
  const [time, setTime] = useState(0);
  const [aiNaming, setAiNaming] = useState(false);
  const audioRef = useRef<HTMLAudioElement>(null);
  const titleInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => setTitle(t.title), [t.title]);
  // 总结生成后自动切过去
  const hadSummary = useRef(!!t.summary);
  useEffect(() => {
    if (t.summary && !hadSummary.current) setTab("summary");
    hadSummary.current = !!t.summary;
  }, [t.summary]);

  const busy = isBusy(t.status);
  const src = useMemo(() => convertFileSrc(t.audio_path), [t.audio_path]);
  const summaryHtml = useMemo(
    () => (t.summary ? DOMPurify.sanitize(marked.parse(t.summary, { async: false }) as string) : ""),
    [t.summary],
  );
  const activeIdx = useMemo(
    () => t.segments.findIndex((s) => time >= s.start && time < s.end),
    [time, t.segments],
  );

  const seek = (sec: number) => {
    const a = audioRef.current;
    if (!a) return;
    a.currentTime = sec;
    a.play();
  };

  const commitTitle = () => {
    const v = title.trim();
    if (v && v !== t.title) {
      api.renameTranscript(t.id, v);
      toast("已重命名");
    } else {
      setTitle(t.title);
    }
  };

  const commitSegment = () => {
    if (editIdx == null) return;
    if (draft.trim() !== t.segments[editIdx].text) api.updateSegment(t.id, editIdx, draft.trim());
    setEditIdx(null);
  };

  const doExport = async (format: ExportFormat) => {
    setMenu(false);
    const path = await save({
      defaultPath: `${safeFileStem(t.title)}.${format}`,
      filters: [{ name: format.toUpperCase(), extensions: [format] }],
    });
    if (!path) return;
    try {
      await api.saveTextFile(path, exportContent(t, format));
      toast("已导出文本");
    } catch (e) {
      toast(String(e), "error");
    }
  };

  const doExportAudio = async (srcPath: string, suffix = "") => {
    setMenu(false);
    const ext = fileExt(srcPath);
    const path = await save({
      defaultPath: `${safeFileStem(t.title)}${suffix}.${ext}`,
      filters: [{ name: `音频 (${ext.toUpperCase()})`, extensions: [ext] }],
    });
    if (!path) return;
    try {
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
    const text = tab === "summary" && t.summary ? t.summary : exportContent(t, "txt");
    await navigator.clipboard.writeText(text);
    toast("已复制");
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
        <div className="flex items-start gap-4">
          <div className="min-w-0 flex-1">
            <div className="group flex items-center gap-1.5">
              <input
                ref={titleInputRef}
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                onBlur={commitTitle}
                onKeyDown={(e) => {
                  if (e.key === "Enter") (e.target as HTMLInputElement).blur();
                  if (e.key === "Escape") {
                    setTitle(t.title);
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
              {t.duration > 0 && <span>· {fmtDuration(t.duration)}</span>}
              {t.engine && <span>· {t.engine}</span>}
            </div>
          </div>
          <div className="flex shrink-0 items-center gap-0.5 pt-1">
            <button onClick={copy} className={iconBtn} disabled={!hasText} title="复制文本">
              <Copy size={14} />
            </button>
            <div className="relative">
              <button onClick={() => setMenu((m) => !m)} className={iconBtn} disabled={!hasText && !hasAudio}>
                <Download size={14} /> 导出
              </button>
              {menu && (
                <>
                  <div className="fixed inset-0" onClick={() => setMenu(false)} />
                  <div className="absolute right-0 top-9 w-56 rounded-xl border border-line bg-panel p-1 shadow-xl">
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
              onClick={() => api.retranscribe(t.id)}
              className={iconBtn}
              disabled={busy}
              title="用当前设置重新转写并识别说话人（会覆盖手动修改）"
            >
              <RefreshCw size={14} />
            </button>
            {confirmDel ? (
              <button onClick={onDelete} onMouseLeave={() => setConfirmDel(false)} className={`${iconBtn} !text-danger`}>
                确认删除
              </button>
            ) : (
              <button onClick={() => setConfirmDel(true)} className={iconBtn} title="删除">
                <Trash2 size={14} />
              </button>
            )}
          </div>
        </div>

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
                  <button onClick={() => setEditingSummary(false)} className="rounded-lg px-3 py-1.5 text-[13px] text-muted hover:bg-hover">
                    取消
                  </button>
                  <button
                    onClick={() => {
                      api.updateSummary(t.id, summaryDraft);
                      setEditingSummary(false);
                    }}
                    className="rounded-lg bg-accent px-3 py-1.5 text-[13px] text-white"
                  >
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
                  <button onClick={() => api.resummarize(t.id)} disabled={busy} className={iconBtn}>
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
                    onClick={() => api.resummarize(t.id)}
                    className="mt-4 flex items-center gap-1.5 rounded-lg bg-accent px-4 py-2 text-[13px] text-white shadow-sm"
                  >
                    <Sparkles size={14} /> 生成总结
                  </button>
                )}
              </div>
            ))}

          {tab === "transcript" && (
            <div>
              <SpeakerLegend t={t} />
              {t.segments.length === 0 && (
                <p className="py-16 text-center text-[13px] text-muted">{busy ? "正在转写…" : "没有识别到语音"}</p>
              )}
              {t.segments.map((s, i) => {
                const prev = t.segments[i - 1];
                const newSpeaker = !!s.speaker && (!prev || prev.speaker !== s.speaker);
                return (
                  <div key={i} className={newSpeaker && i > 0 ? "mt-4" : ""}>
                    {newSpeaker && (
                      <div className="mb-0.5 pl-[84px]">
                        <SpeakerTag t={t} index={i} />
                      </div>
                    )}
                    <div
                      className={`group flex gap-4 rounded-lg px-3 py-1.5 transition-colors ${
                        i === activeIdx ? "bg-accent-soft" : "hover:bg-hover/50"
                      }`}
                    >
                      <button
                        onClick={() => seek(s.start)}
                        className="w-14 shrink-0 pt-0.5 text-left font-mono text-[12px] tabular-nums text-faint hover:text-accent"
                      >
                        {fmtClock(s.start)}
                      </button>
                      {editIdx === i ? (
                        <textarea
                          value={draft}
                          autoFocus
                          onChange={(e) => setDraft(e.target.value)}
                          onBlur={commitSegment}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" && !e.shiftKey) {
                              e.preventDefault();
                              commitSegment();
                            }
                            if (e.key === "Escape") setEditIdx(null);
                          }}
                          className="field -my-1 flex-1 resize-none text-[14.5px] leading-relaxed"
                          rows={Math.max(1, Math.ceil(draft.length / 40))}
                        />
                      ) : (
                        <p
                          onDoubleClick={() => {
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
                        <div className="opacity-0 transition-opacity group-hover:opacity-100">
                          <SpeakerTag t={t} index={i} />
                        </div>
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
            if (a.paused) a.play();
            else a.pause();
          }}
          className="flex h-8 w-8 items-center justify-center rounded-full bg-text text-bg"
        >
          {playing ? <Pause size={14} fill="currentColor" /> : <Play size={14} fill="currentColor" className="ml-0.5" />}
        </button>
        <span className="w-12 font-mono text-[12px] tabular-nums text-muted">{fmtClock(time)}</span>
        <input
          type="range"
          min={0}
          max={t.duration || 1}
          step={0.1}
          value={time}
          onChange={(e) => {
            const v = Number(e.target.value);
            if (audioRef.current) audioRef.current.currentTime = v;
            setTime(v);
          }}
          className="flex-1 accent-[var(--accent)]"
        />
        <span className="w-12 text-right font-mono text-[12px] tabular-nums text-faint">{fmtClock(t.duration)}</span>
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
          onPlay={() => setPlaying(true)}
          onPause={() => setPlaying(false)}
          onTimeUpdate={(e) => setTime(e.currentTarget.currentTime)}
          onError={() => setPlaying(false)}
        />
      </footer>
    </div>
  );
}
