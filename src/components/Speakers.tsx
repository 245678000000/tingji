import { useEffect, useRef, useState } from "react";
import { Check, Loader2, Pencil, UserCheck, UserPlus } from "lucide-react";
import { api, isImeComposing, Project, Speaker, Transcript } from "../lib/api";
import { toast } from "./Toast";

const PALETTE = ["#0284c7", "#059669", "#7c3aed", "#d97706", "#db2777", "#4f46e5", "#0d9488", "#65a30d"];

/** 「我」固定用主题色，其他人按出现顺序取色。 */
export function speakerColor(t: Transcript, id?: string | null): string {
  if (!id) return "var(--faint)";
  if (id === "me") return "var(--accent)";
  const others = t.speakers.filter((s) => s.id !== "me");
  const i = others.findIndex((s) => s.id === id);
  return PALETTE[(i < 0 ? 0 : i) % PALETTE.length];
}

/** 说话人图例：点击名字直接改名（归属项目时支持一键选用常驻成员）。 */
export function SpeakerLegend({ t, project }: { t: Transcript; project?: Project }) {
  if (!t.speakers.length) return null;
  return (
    <div className="mb-4 flex flex-wrap items-center gap-1.5">
      {t.speakers.map((s) => (
        <RenameChip key={s.id} t={t} speaker={s} project={project} />
      ))}
      <span className="ml-1 text-[11.5px] text-faint">
        {project?.members.length ? "点名字可改名或一键映射项目成员" : "点名字可改名"}
      </span>
    </div>
  );
}

function RenameChip({ t, speaker, project }: { t: Transcript; speaker: Speaker; project?: Project }) {
  const [open, setOpen] = useState(false);
  const [name, setName] = useState(speaker.name);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  const ref = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  // 仅在浮层关闭时同步外部名称，避免编辑或保存失败期间覆盖用户草稿
  useEffect(() => {
    if (!open) setName(speaker.name);
  }, [speaker.name, open]);

  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => {
      if (savingRef.current) return;
      if (!ref.current?.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !savingRef.current) setOpen(false);
    };
    document.addEventListener("mousedown", close);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const count = t.segments.filter((s) => s.speaker === speaker.id).length;
  const commit = async (val?: string) => {
    if (savingRef.current) return;
    const v = (val ?? name).trim();
    if (!v || v === speaker.name) {
      setName(speaker.name);
      setOpen(false);
      return;
    }
    if (val !== undefined) {
      setName(v);
    }
    savingRef.current = true;
    setSaving(true);
    try {
      const updatedTasks = await api.renameSpeaker(t.id, speaker.id, v);
      if (updatedTasks > 0) {
        toast(`已同步更新 ${updatedTasks} 项待办负责人，如需也可重新生成纪要`);
      } else if (project) {
        toast("已同步更新负责人，如需也可重新生成纪要");
      }
      setOpen(false);
    } catch (e) {
      toast(String(e), "error");
      // 保存失败保留编辑浮层、用户输入草稿与焦点，方便重试或复制
      requestAnimationFrame(() => {
        inputRef.current?.focus();
      });
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  const members = project?.members ?? [];

  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        onClick={() => {
          if (savingRef.current) return;
          if (!open) setName(speaker.name);
          setOpen((o) => !o);
        }}
        className="flex items-center gap-1.5 rounded-full border border-line bg-panel py-0.5 pl-2 pr-2.5 text-[12px] hover:border-accent/50"
      >
        <span className="h-2 w-2 rounded-full" style={{ background: speakerColor(t, speaker.id) }} />
        <span className="font-medium hover:text-accent">{speaker.name}</span>
        <span className="text-faint">{count}</span>
      </button>
      {open && (
        <div className="absolute left-0 top-7 z-30 w-56 rounded-xl border border-line bg-panel p-1.5 shadow-xl">
          <div className="flex items-center gap-1">
            <input
              ref={inputRef}
              autoFocus
              readOnly={saving}
              value={name}
              onChange={(e) => setName(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !isImeComposing(e)) {
                  e.preventDefault();
                  void commit();
                }
                if (e.key === "Escape" && !savingRef.current) setOpen(false);
              }}
              placeholder="输入说话人姓名"
              className={`field py-1 text-[12.5px] ${saving ? "opacity-70" : ""}`}
            />
            <button
              type="button"
              disabled={saving}
              onClick={() => void commit()}
              aria-label="确认改名"
              className="rounded-md p-1.5 text-accent hover:bg-hover disabled:cursor-not-allowed disabled:opacity-45"
            >
              {saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />}
            </button>
          </div>
          {members.length > 0 && (
            <>
              <div className="my-1.5 border-t border-line" />
              <div className="px-2 pb-1 text-[11px] text-faint">项目常驻成员</div>
              <div className="max-h-40 overflow-y-auto">
                {members.map((m) => (
                  <button
                    key={m.id}
                    type="button"
                    disabled={saving}
                    onClick={() => void commit(m.name)}
                    className="flex w-full items-center justify-between rounded-lg px-2 py-1.5 text-left text-[12.5px] hover:bg-hover disabled:cursor-not-allowed disabled:opacity-45"
                  >
                    <span className="flex items-center gap-1.5 truncate font-medium">
                      <UserCheck size={12.5} className="shrink-0 text-accent" />
                      <span className="truncate">{m.name}</span>
                    </span>
                    {m.role && <span className="ml-2 shrink-0 text-[11px] text-faint">{m.role}</span>}
                  </button>
                ))}
              </div>
            </>
          )}
        </div>
      )}
    </div>
  );
}

/** 段落前的说话人标签：点开可以把这一句改给别人，或给这个人改名/映射项目成员。 */
export function SpeakerTag({
  t,
  index,
  project,
  align = "left",
  revealOnGroupHover = false,
}: {
  t: Transcript;
  index: number;
  project?: Project;
  /** 菜单水平对齐方向：右侧悬浮标签传 "right" 避免向右溢出被裁切 */
  align?: "left" | "right";
  /** 是否在父行 hover 时显示，菜单展开期间始终保持完全可见 */
  revealOnGroupHover?: boolean;
}) {
  const seg = t.segments[index];
  const [open, setOpen] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  const current = t.speakers.find((s) => s.id === seg.speaker);
  const [name, setName] = useState(current?.name ?? "");
  const ref = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => {
      if (savingRef.current) return;
      if (!ref.current?.contains(e.target as Node)) {
        setOpen(false);
        setRenaming(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !savingRef.current) {
        setOpen(false);
        setRenaming(false);
      }
    };
    document.addEventListener("mousedown", close);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  if (!current) return null;

  const assign = async (speaker: string) => {
    if (savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    try {
      await api.setSegmentSpeaker(t.id, index, speaker);
      setOpen(false);
      setRenaming(false);
    } catch (e) {
      toast(String(e), "error");
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  const commitName = async (val?: string) => {
    if (savingRef.current) return;
    const v = (val ?? name).trim();
    if (!v || v === current.name) {
      setName(current.name);
      setRenaming(false);
      setOpen(false);
      return;
    }
    if (val !== undefined) {
      setName(v);
    }
    savingRef.current = true;
    setSaving(true);
    try {
      const updatedTasks = await api.renameSpeaker(t.id, current.id, v);
      if (updatedTasks > 0) {
        toast(`已同步更新 ${updatedTasks} 项待办负责人，如需也可重新生成纪要`);
      } else if (project) {
        toast("已同步更新负责人，如需也可重新生成纪要");
      }
      setRenaming(false);
      setOpen(false);
    } catch (e) {
      toast(String(e), "error");
      // 保存失败保留改名编辑态、用户输入草稿与焦点，方便重试或复制
      setRenaming(true);
      setOpen(true);
      requestAnimationFrame(() => {
        inputRef.current?.focus();
      });
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  const members = (project?.members ?? []).filter((m) => m.name !== current.name);

  return (
    <div
      ref={ref}
      className={`relative ${
        revealOnGroupHover
          ? open
            ? "opacity-100"
            : "opacity-0 transition-opacity group-hover:opacity-100"
          : ""
      }`}
    >
      <button
        type="button"
        onClick={() => {
          if (savingRef.current) return;
          if (!open) {
            setName(current.name);
            setRenaming(false);
          }
          setOpen((o) => !o);
        }}
        className="flex items-center gap-1.5 rounded-md px-1 py-0.5 text-[12.5px] font-semibold hover:bg-hover"
        style={{ color: speakerColor(t, current.id) }}
      >
        <span className="h-1.5 w-1.5 rounded-full" style={{ background: speakerColor(t, current.id) }} />
        {current.name}
      </button>
      {open && (
        <div
          className={`absolute top-7 z-30 w-56 rounded-xl border border-line bg-panel p-1 shadow-xl ${
            align === "right" ? "right-0" : "left-0"
          }`}
        >
          {renaming ? (
            <div className="flex items-center gap-1 p-1">
              <input
                ref={inputRef}
                autoFocus
                readOnly={saving}
                value={name}
                onChange={(e) => setName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !isImeComposing(e)) {
                    e.preventDefault();
                    void commitName();
                  } else if (e.key === "Escape" && !savingRef.current) {
                    setRenaming(false);
                  }
                }}
                className={`field py-1 text-[13px] ${saving ? "opacity-70" : ""}`}
              />
              <button
                type="button"
                disabled={saving}
                onClick={() => void commitName()}
                aria-label="确认改名"
                className="rounded-md p-1.5 text-accent hover:bg-hover disabled:cursor-not-allowed disabled:opacity-45"
              >
                {saving ? <Loader2 size={14} className="animate-spin" /> : <Check size={14} />}
              </button>
            </div>
          ) : (
            <button
              type="button"
              disabled={saving}
              onClick={() => setRenaming(true)}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] hover:bg-hover disabled:cursor-not-allowed disabled:opacity-45"
            >
              <Pencil size={13} className="text-faint" /> 给「{current.name}」改名
            </button>
          )}
          {members.length > 0 && (
            <>
              <div className="my-1 border-t border-line" />
              <div className="px-2.5 pb-1 pt-0.5 text-[11px] text-faint">映射为项目常驻成员</div>
              <div className="max-h-40 overflow-y-auto">
                {members.map((m) => (
                  <button
                    key={m.id}
                    type="button"
                    disabled={saving}
                    onClick={() => void commitName(m.name)}
                    className="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left text-[12.5px] hover:bg-hover disabled:cursor-not-allowed disabled:opacity-45"
                  >
                    <span className="flex items-center gap-1.5 truncate">
                      <UserCheck size={12.5} className="shrink-0 text-accent" />
                      <span className="truncate">{m.name}</span>
                    </span>
                    {m.role && <span className="ml-2 shrink-0 text-[11px] text-faint">{m.role}</span>}
                  </button>
                ))}
              </div>
            </>
          )}
          <div className="my-1 border-t border-line" />
          <div className="px-2.5 pb-1 pt-0.5 text-[11px] text-faint">这一句其实是…</div>
          <div className="max-h-40 overflow-y-auto">
            {t.speakers
              .filter((s) => s.id !== current.id)
              .map((s) => (
                <button
                  key={s.id}
                  type="button"
                  disabled={saving}
                  onClick={() => void assign(s.id)}
                  className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] hover:bg-hover disabled:cursor-not-allowed disabled:opacity-45"
                >
                  <span className="h-2 w-2 rounded-full" style={{ background: speakerColor(t, s.id) }} />
                  {s.name}
                </button>
              ))}
          </div>
          <button
            type="button"
            disabled={saving}
            onClick={() => void assign("new")}
            className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] text-muted hover:bg-hover disabled:cursor-not-allowed disabled:opacity-45"
          >
            <UserPlus size={13} /> 新的说话人
          </button>
        </div>
      )}
    </div>
  );
}
