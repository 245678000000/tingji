import { useEffect, useRef, useState } from "react";
import { FolderKanban, Loader2, X } from "lucide-react";
import { api, isImeComposing, Project, PROJECT_COLORS } from "../lib/api";
import { toast } from "./Toast";

export default function CreateProjectModal({
  open,
  sessionId,
  onClose,
  onCreated,
  afterCreate,
  submitLabel,
}: {
  open: boolean;
  /** 每次打开弹窗分配的递增会话 ID，防止异步回调串用或误关新打开的弹窗 */
  sessionId: number;
  onClose: (sessionId: number) => void;
  onCreated: (p: Project, sessionId: number) => void;
  /** 绑定到本次弹窗会话的创建后回调 */
  afterCreate?: (p: Project) => void;
  submitLabel?: string;
}) {
  const [name, setName] = useState("");
  const [color, setColor] = useState(PROJECT_COLORS[0]);
  const [description, setDescription] = useState("");
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);

  // 仅在开启新的弹窗会话时重置表单，创建失败停留在当前会话时保留草稿
  useEffect(() => {
    if (!open) return;
    setName("");
    setDescription("");
    setColor(PROJECT_COLORS[Math.floor(Math.random() * PROJECT_COLORS.length)]);
  }, [open, sessionId]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !savingRef.current) {
        onClose(sessionId);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, sessionId, onClose]);

  if (!open) return null;

  const requestClose = () => {
    if (savingRef.current) return;
    onClose(sessionId);
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    const n = name.trim();
    if (!n || savingRef.current) return;
    // 提交瞬间固定会话 ID 与回调快照，杜绝关闭重开后串调另一入口回调
    const submitSessionId = sessionId;
    const submitAfterCreate = afterCreate;
    savingRef.current = true;
    setSaving(true);
    try {
      const created = await api.createProject(n, color, description.trim() || undefined);
      toast(`已创建项目「${created.name}」`);
      onCreated(created, submitSessionId);
      submitAfterCreate?.(created);
      onClose(submitSessionId);
    } catch (err) {
      // 创建失败时保留弹窗与用户输入草稿，方便直接修改重试
      toast(String(err), "error");
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/35 p-4 backdrop-blur-[2px]">
      <div className="fixed inset-0" onClick={requestClose} />
      <form
        onSubmit={submit}
        className="relative z-10 w-full max-w-md rounded-2xl border border-line bg-panel p-6 shadow-2xl"
      >
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2">
            <span
              className="flex h-7 w-7 items-center justify-center rounded-lg text-white"
              style={{ background: color }}
            >
              <FolderKanban size={15} />
            </span>
            <h2 className="text-[16px] font-semibold">新建项目工作流</h2>
          </div>
          <button
            type="button"
            disabled={saving}
            onClick={requestClose}
            aria-label="关闭"
            className="rounded-lg p-1 text-faint hover:bg-hover hover:text-text disabled:cursor-not-allowed disabled:opacity-40"
          >
            <X size={16} />
          </button>
        </div>

        <p className="mt-1.5 text-[12.5px] text-muted">
          为持续推进的课题、产品或客户建立独立空间，自动串联术语转写、纪要、待办决策与跨会议问答。
        </p>

        <div className="mt-5 space-y-4">
          <div>
            <label className="block text-[12.5px] font-medium">项目名称</label>
            <input
              autoFocus
              disabled={saving}
              value={name}
              onChange={(e) => setName(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && isImeComposing(e)) e.preventDefault();
              }}
              placeholder="例如：听记 v0.2 产品迭代、生信合作课题"
              className="field mt-1.5 text-[13.5px] disabled:opacity-60"
            />
          </div>

          <div>
            <label className="block text-[12.5px] font-medium">标识色</label>
            <div className="mt-2 flex items-center gap-2">
              {PROJECT_COLORS.map((c) => (
                <button
                  key={c}
                  type="button"
                  disabled={saving}
                  onClick={() => setColor(c)}
                  className={`h-6 w-6 rounded-full transition-transform disabled:cursor-not-allowed disabled:opacity-60 ${
                    color === c ? "scale-110 ring-2 ring-text/50 ring-offset-2 ring-offset-panel" : "hover:scale-105"
                  }`}
                  style={{ background: c }}
                  aria-label={`选择颜色 ${c}`}
                />
              ))}
            </div>
          </div>

          <div>
            <label className="block text-[12.5px] font-medium">
              项目背景与目标 <span className="font-normal text-faint">（可选，创建后可随时补充词表和成员）</span>
            </label>
            <textarea
              rows={3}
              disabled={saving}
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder="简要说明项目背景、目标或当前阶段，AI 生成纪要与回答问题时会自动参考。"
              className="field mt-1.5 resize-none text-[13px] leading-relaxed disabled:opacity-60"
            />
          </div>
        </div>

        <div className="mt-6 flex justify-end gap-2">
          <button
            type="button"
            disabled={saving}
            onClick={requestClose}
            className="rounded-lg px-3.5 py-1.5 text-[13px] text-muted hover:bg-hover hover:text-text disabled:cursor-not-allowed disabled:opacity-45"
          >
            取消
          </button>
          <button
            type="submit"
            disabled={!name.trim() || saving}
            className="flex items-center gap-1.5 rounded-lg bg-accent px-4 py-1.5 text-[13px] font-medium text-accent-fg shadow-sm disabled:opacity-45"
          >
            {saving && <Loader2 size={13} className="animate-spin" />}
            {submitLabel ?? "创建项目"}
          </button>
        </div>
      </form>
    </div>
  );
}
