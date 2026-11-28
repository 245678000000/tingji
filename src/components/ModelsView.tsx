import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Check, Cpu, Download, HardDrive, Loader2, Trash2, X } from "lucide-react";
import { api, DownloadProgress, fmtBytes, ModelStatus, Settings } from "../lib/api";
import { toast } from "./Toast";

export default function ModelsView({
  settings,
  updateSettings,
}: {
  settings: Settings;
  updateSettings: (p: Partial<Settings>) => void;
}) {
  const [models, setModels] = useState<ModelStatus[]>([]);
  const [prog, setProg] = useState<Record<string, DownloadProgress>>({});
  const refresh = () => api.listModels().then(setModels);

  useEffect(() => {
    refresh();
    const un = listen<DownloadProgress>("model-download", ({ payload }) => {
      setProg((p) => ({ ...p, [payload.id]: payload }));
      if (payload.state !== "downloading") {
        refresh();
        if (payload.state === "done") toast("模型下载完成");
        if (payload.state === "error") toast(`下载失败：${payload.error}`, "error");
      }
    });
    return () => {
      un.then((f) => f());
    };
  }, []);

  const download = async (m: ModelStatus) => {
    await api.downloadModel(m.id);
    setProg((p) => ({ ...p, [m.id]: { id: m.id, downloaded: 0, total: m.size_mb * 1e6, state: "downloading", error: null } }));
    refresh();
    // 没有任何已下载的转写模型时，自动设为当前模型
    if (m.kind === "asr" && !models.some((x) => x.kind === "asr" && x.downloaded)) updateSettings({ local_model: m.id });
  };

  const renderCard = (m: ModelStatus) => {
            const p = prog[m.id];
            const downloading = m.downloading || p?.state === "downloading";
            const pct = p && p.total ? Math.round((p.downloaded / p.total) * 100) : 0;
            const inUse = m.kind === "asr" ? settings.local_model === m.id : m.downloaded;
            return (
              <div
                key={m.id}
                className={`rounded-2xl border bg-panel p-5 transition-colors ${
                  inUse && m.downloaded ? "border-accent/50 ring-2 ring-accent-soft" : "border-line"
                }`}
              >
                <div className="flex items-start gap-4">
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="text-[14px] font-semibold">{m.name}</span>
                      {m.recommended && (
                        <span className="rounded-md bg-accent-soft px-1.5 py-0.5 text-[11px] font-medium text-accent">推荐</span>
                      )}
                      {inUse && m.downloaded && (
                        <span className="flex items-center gap-1 rounded-md bg-ok/10 px-1.5 py-0.5 text-[11px] font-medium text-ok">
                          <Check size={11} /> {m.kind === "asr" ? "使用中" : "已安装"}
                        </span>
                      )}
                    </div>
                    <p className="mt-1 text-[12.5px] text-muted">{m.description}</p>
                    <div className="mt-2 flex gap-4 text-[12px] text-faint">
                      <span className="flex items-center gap-1">
                        <HardDrive size={12} /> {m.size_mb >= 1000 ? `${(m.size_mb / 1000).toFixed(1)} GB` : `${m.size_mb} MB`}
                      </span>
                      <span className="flex items-center gap-1">
                        <Cpu size={12} /> 约需 {m.ram_gb} GB 内存
                      </span>
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    {m.downloaded ? (
                      <>
                        {m.kind === "asr" && !inUse && (
                          <button
                            onClick={() => updateSettings({ local_model: m.id, asr_engine: "local" })}
                            className="rounded-lg border border-line px-3 py-1.5 text-[12.5px] hover:bg-hover"
                          >
                            使用
                          </button>
                        )}
                        <button
                          onClick={async () => {
                            await api.deleteModel(m.id);
                            refresh();
                          }}
                          title="删除"
                          className="rounded-lg p-2 text-muted hover:bg-hover hover:text-danger"
                        >
                          <Trash2 size={14} />
                        </button>
                      </>
                    ) : downloading ? (
                      <button
                        onClick={() => api.cancelDownload(m.id)}
                        className="flex items-center gap-1 rounded-lg border border-line px-3 py-1.5 text-[12.5px] text-muted hover:bg-hover"
                      >
                        <X size={13} /> 取消
                      </button>
                    ) : (
                      <button
                        onClick={() => download(m)}
                        className="flex items-center gap-1.5 rounded-lg bg-accent px-3 py-1.5 text-[12.5px] text-white shadow-sm"
                      >
                        <Download size={13} /> 下载
                      </button>
                    )}
                  </div>
                </div>
                {downloading && (
                  <div className="mt-4">
                    <div className="h-1.5 overflow-hidden rounded-full bg-hover">
                      <div className="h-full rounded-full bg-accent transition-all" style={{ width: `${pct}%` }} />
                    </div>
                    <div className="mt-1.5 flex items-center gap-1.5 text-[11.5px] text-faint">
                      <Loader2 size={11} className="animate-spin" />
                      {p?.total ? `${fmtBytes(p.downloaded)} / ${fmtBytes(p.total)} · ${pct}%` : "正在连接…"}
                    </div>
                  </div>
                )}
              </div>
            );
  };

  return (
    <div className="flex-1 overflow-y-auto px-8 pb-10 pt-14">
      <div className="mx-auto max-w-2xl">
        <h1 className="text-[22px] font-semibold">本地模型</h1>
        <p className="mt-1 text-[13px] leading-relaxed text-muted">
          下载后完全离线运行，音频不会离开这台电脑。模型只需下载一次。也可以不下载，在「设置」里改用云端 API。
        </p>

        <div className="mt-5 flex items-center justify-between rounded-xl border border-line bg-panel px-4 py-3">
          <div>
            <div className="text-[13px] font-medium">下载源</div>
            <div className="text-[12px] text-faint">国内网络访问 Hugging Face 较慢时，可切换到镜像</div>
          </div>
          <Segmented
            value={settings.download_mirror}
            onChange={(v) => updateSettings({ download_mirror: v as Settings["download_mirror"] })}
            options={[
              ["huggingface", "Hugging Face"],
              ["hf-mirror", "hf-mirror 镜像"],
            ]}
          />
        </div>

        <h2 className="mt-8 text-[15px] font-semibold">语音转写</h2>
        <p className="mt-0.5 text-[12.5px] text-muted">把声音变成文字，选一个即可。</p>
        <div className="mt-3 space-y-3">
          {models.filter((m) => m.kind === "asr").map((m) => renderCard(m))}
        </div>

        <h2 className="mt-8 text-[15px] font-semibold">说话人区分</h2>
        <p className="mt-0.5 text-[12.5px] text-muted">
          分清「谁说了什么」。同时录麦克风和系统声音时，不装也能分出「我 / 对方」；装了以后还能把对方分成多人，导入的文件和单路录音也能区分说话人。
        </p>
        <div className="mt-3 space-y-3">
          {models.filter((m) => m.kind === "diarize").map((m) => renderCard(m))}
        </div>
      </div>
    </div>
  );
}

export function Segmented({
  value,
  onChange,
  options,
}: {
  value: string;
  onChange: (v: string) => void;
  options: [string, string][];
}) {
  return (
    <div className="inline-flex rounded-lg bg-hover p-0.5">
      {options.map(([v, label]) => (
        <button
          key={v}
          onClick={() => onChange(v)}
          className={`rounded-md px-3 py-1 text-[12.5px] transition-all ${
            value === v ? "bg-panel font-medium text-text shadow-sm" : "text-muted hover:text-text"
          }`}
        >
          {label}
        </button>
      ))}
    </div>
  );
}
