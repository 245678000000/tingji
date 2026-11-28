import { useEffect, useRef, useState } from "react";
import { Check, Pencil, UserPlus } from "lucide-react";
import { api, Speaker, Transcript } from "../lib/api";

const PALETTE = ["#0284c7", "#059669", "#7c3aed", "#d97706", "#db2777", "#4f46e5", "#0d9488", "#65a30d"];

/** 「我」固定用主题色，其他人按出现顺序取色。 */
export function speakerColor(t: Transcript, id?: string | null): string {
  if (!id) return "var(--faint)";
  if (id === "me") return "var(--accent)";
  const others = t.speakers.filter((s) => s.id !== "me");
  const i = others.findIndex((s) => s.id === id);
  return PALETTE[(i < 0 ? 0 : i) % PALETTE.length];
}

/** 说话人图例：点击名字直接改名（改名对所有段落生效）。 */
export function SpeakerLegend({ t }: { t: Transcript }) {
  if (!t.speakers.length) return null;
  return (
    <div className="mb-4 flex flex-wrap items-center gap-1.5">
      {t.speakers.map((s) => (
        <RenameChip key={s.id} t={t} speaker={s} />
      ))}
      <span className="ml-1 text-[11.5px] text-faint">点名字可改名</span>
    </div>
  );
}

function RenameChip({ t, speaker }: { t: Transcript; speaker: Speaker }) {
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(speaker.name);
  useEffect(() => setName(speaker.name), [speaker.name]);
  const count = t.segments.filter((s) => s.speaker === speaker.id).length;
  const commit = () => {
    setEditing(false);
    const v = name.trim();
    if (v && v !== speaker.name) api.renameSpeaker(t.id, speaker.id, v);
    else setName(speaker.name);
  };
  return (
    <span className="flex items-center gap-1.5 rounded-full border border-line bg-panel py-0.5 pl-2 pr-2.5 text-[12px]">
      <span className="h-2 w-2 rounded-full" style={{ background: speakerColor(t, speaker.id) }} />
      {editing ? (
        <input
          autoFocus
          value={name}
          onChange={(e) => setName(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => {
            if (e.key === "Enter") commit();
            if (e.key === "Escape") {
              setName(speaker.name);
              setEditing(false);
            }
          }}
          className="w-20 bg-transparent outline-none"
        />
      ) : (
        <button onClick={() => setEditing(true)} className="font-medium hover:text-accent">
          {speaker.name}
        </button>
      )}
      <span className="text-faint">{count}</span>
    </span>
  );
}

/** 段落前的说话人标签：点开可以把这一句改给别人，或给这个人改名。 */
export function SpeakerTag({ t, index }: { t: Transcript; index: number }) {
  const seg = t.segments[index];
  const [open, setOpen] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const current = t.speakers.find((s) => s.id === seg.speaker);
  const [name, setName] = useState(current?.name ?? "");
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => {
      if (!ref.current?.contains(e.target as Node)) {
        setOpen(false);
        setRenaming(false);
      }
    };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [open]);

  if (!current) return null;

  const assign = (speaker: string) => {
    api.setSegmentSpeaker(t.id, index, speaker);
    setOpen(false);
  };
  const commitName = () => {
    const v = name.trim();
    if (v && v !== current.name) api.renameSpeaker(t.id, current.id, v);
    setRenaming(false);
    setOpen(false);
  };

  return (
    <div ref={ref} className="relative">
      <button
        onClick={() => {
          setName(current.name);
          setOpen((o) => !o);
        }}
        className="flex items-center gap-1.5 rounded-md px-1 py-0.5 text-[12.5px] font-semibold hover:bg-hover"
        style={{ color: speakerColor(t, current.id) }}
      >
        <span className="h-1.5 w-1.5 rounded-full" style={{ background: speakerColor(t, current.id) }} />
        {current.name}
      </button>
      {open && (
        <div className="absolute left-0 top-7 z-30 w-52 rounded-xl border border-line bg-panel p-1 shadow-xl">
          {renaming ? (
            <div className="flex items-center gap-1 p-1">
              <input
                autoFocus
                value={name}
                onChange={(e) => setName(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && commitName()}
                className="field !py-1 text-[13px]"
              />
              <button onClick={commitName} className="rounded-md p-1.5 text-accent hover:bg-hover">
                <Check size={14} />
              </button>
            </div>
          ) : (
            <button
              onClick={() => setRenaming(true)}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] hover:bg-hover"
            >
              <Pencil size={13} className="text-faint" /> 给「{current.name}」改名
            </button>
          )}
          <div className="my-1 border-t border-line" />
          <div className="px-2.5 pb-1 pt-0.5 text-[11px] text-faint">这一句其实是…</div>
          {t.speakers
            .filter((s) => s.id !== current.id)
            .map((s) => (
              <button
                key={s.id}
                onClick={() => assign(s.id)}
                className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] hover:bg-hover"
              >
                <span className="h-2 w-2 rounded-full" style={{ background: speakerColor(t, s.id) }} />
                {s.name}
              </button>
            ))}
          <button
            onClick={() => assign("new")}
            className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] text-muted hover:bg-hover"
          >
            <UserPlus size={13} /> 新的说话人
          </button>
        </div>
      )}
    </div>
  );
}
