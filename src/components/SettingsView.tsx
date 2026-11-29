import { ReactNode, useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { Check, Copy, FolderOpen, KeyRound, Loader2, RotateCcw, Terminal } from "lucide-react";
import type { View } from "../App";
import { api, ModelStatus, Settings } from "../lib/api";
import { Segmented } from "./ModelsView";
import { toast } from "./Toast";

const ASR_PRESETS: { name: string; base: string; model: string }[] = [
  { name: "OpenAI", base: "https://api.openai.com/v1", model: "whisper-1" },
  { name: "Groq", base: "https://api.groq.com/openai/v1", model: "whisper-large-v3-turbo" },
  { name: "硅基流动", base: "https://api.siliconflow.cn/v1", model: "FunAudioLLM/SenseVoiceSmall" },
];

const LLM_PRESETS: { name: string; provider: Settings["llm_provider"]; base: string; model: string; local?: boolean }[] = [
  { name: "Ollama（本地）", provider: "openai", base: "http://localhost:11434/v1", model: "qwen3:8b", local: true },
  { name: "LM Studio（本地）", provider: "openai", base: "http://localhost:1234/v1", model: "", local: true },
  { name: "DeepSeek", provider: "openai", base: "https://api.deepseek.com/v1", model: "deepseek-chat" },
  { name: "通义千问", provider: "openai", base: "https://dashscope.aliyuncs.com/compatible-mode/v1", model: "qwen-plus" },
  { name: "OpenAI", provider: "openai", base: "https://api.openai.com/v1", model: "gpt-4.1-mini" },
  { name: "Claude", provider: "anthropic", base: "https://api.anthropic.com", model: "claude-sonnet-5-5" },
];

const LANGS: [string, string][] = [
  ["auto", "自动检测"],
  ["zh", "中文"],
  ["en", "英文"],
  ["ja", "日语"],
  ["ko", "韩语"],
  ["yue", "粤语"],
  ["de", "德语"],
  ["fr", "法语"],
  ["es", "西班牙语"],
];

export default function SettingsView({
  settings: s,
  updateSettings: up,
  setView,
}: {
  settings: Settings;
  updateSettings: (p: Partial<Settings>) => void;
  setView: (v: View) => void;
}) {
  const [models, setModels] = useState<ModelStatus[]>([]);
  const [keys, setKeys] = useState({ asr: false, llm: false });
  const [testing, setTesting] = useState(false);
  const [dataDir, setDataDir] = useState("");
  const [mcp, setMcp] = useState<{ config_json: string; claude_cmd: string } | null>(null);

  useEffect(() => {
    api.listModels().then(setModels);
    api.secretStatus().then(setKeys);
    api.dataDir().then(setDataDir);
    api.mcpInfo().then(setMcp);
  }, []);

  const downloaded = models.filter((m) => m.kind === "asr" && m.downloaded);
  const diarizeModel = models.find((m) => m.kind === "diarize");

  const test = async () => {
    setTesting(true);
    try {
      const r = await api.testLlm();
      toast(`连接成功：${r.slice(0, 60)}`);
    } catch (e) {
      toast(String(e), "error");
    } finally {
      setTesting(false);
    }
  };

  return (
    <div className="flex-1 overflow-y-auto px-8 pb-14 pt-14">
      <div className="mx-auto max-w-2xl space-y-8">
        <h1 className="text-[22px] font-semibold">设置</h1>

        {/* 转写 */}
        <Section title="语音转写" desc="把声音变成文字。本地模型离线、免费；云端 API 不占电脑资源。">
          <Row label="转写方式">
            <Segmented
              value={s.asr_engine}
              onChange={(v) => up({ asr_engine: v as Settings["asr_engine"] })}
              options={[
                ["local", "本地模型"],
                ["api", "云端 API"],
              ]}
            />
          </Row>

          {s.asr_engine === "local" ? (
            <Row label="本地模型">
              {downloaded.length ? (
                <select value={s.local_model} onChange={(e) => up({ local_model: e.target.value })} className="field !w-64">
                  {downloaded.map((m) => (
                    <option key={m.id} value={m.id}>
                      {m.name}
                    </option>
                  ))}
                </select>
              ) : (
                <button onClick={() => setView({ kind: "models" })} className="text-[13px] text-accent">
                  还没有下载模型，去下载 →
                </button>
              )}
            </Row>
          ) : (
            <>
              <Presets
                items={ASR_PRESETS}
                isActive={(p) => p.base === s.asr_api_base}
                onPick={(p) => up({ asr_api_base: p.base, asr_api_model: p.model })}
              />
              <Row label="接口地址" hint="OpenAI 兼容的 /audio/transcriptions">
                <TextField value={s.asr_api_base} onCommit={(v) => up({ asr_api_base: v })} />
              </Row>
              <Row label="模型名">
                <TextField value={s.asr_api_model} onCommit={(v) => up({ asr_api_model: v })} />
              </Row>
              <Row label="API Key">
                <KeyField name="asr" saved={keys.asr} onSaved={(v) => setKeys((k) => ({ ...k, asr: v }))} />
              </Row>
            </>
          )}

          <Row label="语言">
            <select value={s.language} onChange={(e) => up({ language: e.target.value })} className="field !w-64">
              {LANGS.map(([v, l]) => (
                <option key={v} value={v}>
                  {l}
                </option>
              ))}
            </select>
          </Row>
          <Row label="提示词 / 词表" hint="写入人名、产品名或专业术语，帮助模型准确拼写" top>
            <TextField
              multiline
              value={s.initial_prompt}
              onCommit={(v) => up({ initial_prompt: v })}
              placeholder="例如：会议纪要，讨论项目进度与技术方案。术语：听记、Tauri、Whisper。"
            />
          </Row>
        </Section>

        {/* 说话人 */}
        <Section
          title="说话人"
          desc="同时录麦克风和系统声音时，始终会分出「我 / 对方」。其余情况需要下载说话人模型（34 MB）。"
        >
          <Row label="区分说话人" hint="关闭后单路录音和文件不再区分">
            <Toggle checked={s.diarize} onChange={(v) => up({ diarize: v })} />
          </Row>
          <Row label="说话人模型">
            {diarizeModel?.downloaded ? (
              <span className="flex items-center gap-1 text-[13px] text-ok">
                <Check size={14} /> 已安装
              </span>
            ) : (
              <button onClick={() => setView({ kind: "models" })} className="text-[13px] text-accent">
                未下载，去下载 →
              </button>
            )}
          </Row>
          <Row label="人数" hint="知道有几个人时指定，结果更准">
            <select
              value={s.num_speakers}
              onChange={(e) => up({ num_speakers: Number(e.target.value) })}
              className="field !w-40"
            >
              <option value={0}>自动判断</option>
              {[2, 3, 4, 5, 6, 8].map((n) => (
                <option key={n} value={n}>
                  {n} 人
                </option>
              ))}
            </select>
          </Row>
        </Section>

        {/* 总结 */}
        <Section title="AI 总结" desc="转写完成后生成会议纪要。可连本机的 Ollama / LM Studio 完全离线，也可用任意云端大模型。">
          <Presets
            items={LLM_PRESETS}
            isActive={(p) => p.base === s.llm_api_base && p.provider === s.llm_provider}
            onPick={(p) => up({ llm_provider: p.provider, llm_api_base: p.base, llm_model: p.model || s.llm_model })}
          />
          <Row label="接口格式">
            <Segmented
              value={s.llm_provider}
              onChange={(v) => up({ llm_provider: v as Settings["llm_provider"] })}
              options={[
                ["openai", "OpenAI 兼容"],
                ["anthropic", "Anthropic"],
              ]}
            />
          </Row>
          <Row label="接口地址">
            <TextField value={s.llm_api_base} onCommit={(v) => up({ llm_api_base: v })} />
          </Row>
          <Row label="模型名">
            <TextField value={s.llm_model} onCommit={(v) => up({ llm_model: v })} />
          </Row>
          <Row label="API Key" hint="本地 Ollama / LM Studio 不需要">
            <KeyField name="llm" saved={keys.llm} onSaved={(v) => setKeys((k) => ({ ...k, llm: v }))} />
          </Row>
          <Row label="">
            <button
              onClick={test}
              disabled={testing}
              className="flex items-center gap-1.5 rounded-lg border border-line px-3 py-1.5 text-[12.5px] hover:bg-hover"
            >
              {testing && <Loader2 size={13} className="animate-spin" />} 测试连接
            </button>
          </Row>
          <Row label="自动总结" hint="转写完成后自动生成会议纪要">
            <Toggle checked={s.auto_summary} onChange={(v) => up({ auto_summary: v })} />
          </Row>
          <Row label="AI 自动命名" hint="未手动起名时，根据转录内容自动生成标题（仍可随时手动修改）">
            <Toggle checked={s.auto_title} onChange={(v) => up({ auto_title: v })} />
          </Row>
          <Row label="总结模板" top>
            <div className="w-full">
              <TextField multiline rows={9} value={s.summary_prompt} onCommit={(v) => up({ summary_prompt: v })} />
              <button
                onClick={async () => up({ summary_prompt: await api.resetSummaryPrompt() })}
                className="mt-1.5 flex items-center gap-1 text-[12px] text-faint hover:text-accent"
              >
                <RotateCcw size={11} /> 恢复默认
              </button>
            </div>
          </Row>
        </Section>

        <Section
          title="AI 外部接入（MCP）"
          desc="内置标准 MCP 服务，无需保持窗口开启即可让 Claude、Cursor、Claude Code、Antigravity 等检索会议记录或写回纪要。"
        >
          <Row label="MCP 配置" hint="粘贴到 AI 客户端的 mcpServers 配置中">
            <div className="flex flex-wrap justify-end gap-2">
              <button
                onClick={async () => {
                  if (!mcp) return;
                  await navigator.clipboard.writeText(mcp.config_json);
                  toast("已复制 MCP JSON 配置");
                }}
                className="flex items-center gap-1.5 rounded-lg border border-line px-3 py-1.5 text-[12.5px] hover:bg-hover"
              >
                <Copy size={13} /> 复制 MCP JSON
              </button>
              <button
                onClick={async () => {
                  if (!mcp) return;
                  await navigator.clipboard.writeText(mcp.claude_cmd);
                  toast("已复制 Claude Code 添加命令");
                }}
                className="flex items-center gap-1.5 rounded-lg border border-line px-3 py-1.5 text-[12.5px] text-muted hover:bg-hover hover:text-text"
              >
                <Terminal size={13} /> Claude Code 命令
              </button>
            </div>
          </Row>
          <Row label="自动同步 Markdown" hint="转写或总结后自动导出 .md，方便接入 Obsidian 或本地知识库">
            <div className="flex min-w-0 items-center gap-2">
              {s.export_dir ? (
                <>
                  <button
                    onClick={() => revealItemInDir(s.export_dir)}
                    className="flex max-w-[220px] items-center gap-1 truncate text-[12.5px] text-muted hover:text-accent"
                    title={s.export_dir}
                  >
                    <FolderOpen size={13} className="shrink-0" />
                    <span className="truncate">{s.export_dir}</span>
                  </button>
                  <button
                    onClick={() => up({ export_dir: "" })}
                    className="text-[12px] text-faint hover:text-danger"
                  >
                    关闭
                  </button>
                </>
              ) : null}
              <button
                onClick={async () => {
                  const dir = await open({ directory: true, multiple: false });
                  if (typeof dir === "string" && dir) {
                    up({ export_dir: dir });
                    toast("已开启自动导出 Markdown");
                  }
                }}
                className="shrink-0 rounded-lg border border-line px-3 py-1.5 text-[12.5px] hover:bg-hover"
              >
                {s.export_dir ? "更换目录" : "选择文件夹"}
              </button>
            </div>
          </Row>
        </Section>

        <Section title="数据" desc="录音、转录、模型和配置都保存在本机这个文件夹里（API Key 以仅当前系统用户可读权限存放）。">
          <Row label="数据目录">
            <button
              onClick={() => revealItemInDir(dataDir)}
              className="flex max-w-full items-center gap-1.5 truncate text-[12.5px] text-muted hover:text-accent"
            >
              <FolderOpen size={13} className="shrink-0" />
              <span className="truncate">{dataDir}</span>
            </button>
          </Row>
        </Section>
      </div>
    </div>
  );
}

function Section({ title, desc, children }: { title: string; desc: string; children: ReactNode }) {
  return (
    <section>
      <h2 className="text-[15px] font-semibold">{title}</h2>
      <p className="mt-0.5 text-[12.5px] text-muted">{desc}</p>
      <div className="mt-3 divide-y divide-line rounded-2xl border border-line bg-panel px-5">{children}</div>
    </section>
  );
}

function Row({ label, hint, top, children }: { label: string; hint?: string; top?: boolean; children: ReactNode }) {
  return (
    <div className={`flex gap-6 py-3.5 ${top ? "items-start" : "items-center"}`}>
      <div className="w-32 shrink-0">
        <div className="text-[13px] font-medium">{label}</div>
        {hint && <div className="mt-0.5 text-[11.5px] leading-snug text-faint">{hint}</div>}
      </div>
      <div className="flex min-w-0 flex-1 justify-end">{children}</div>
    </div>
  );
}

function Presets<T extends { name: string }>({
  items,
  isActive,
  onPick,
}: {
  items: T[];
  isActive: (p: T) => boolean;
  onPick: (p: T) => void;
}) {
  return (
    <div className="flex flex-wrap gap-1.5 py-3.5">
      <span className="mr-1 self-center text-[12px] text-faint">快速填入</span>
      {items.map((p) => (
        <button
          key={p.name}
          onClick={() => onPick(p)}
          className={`rounded-full border px-2.5 py-1 text-[12px] transition-colors ${
            isActive(p) ? "border-accent bg-accent-soft text-accent" : "border-line text-muted hover:bg-hover hover:text-text"
          }`}
        >
          {p.name}
        </button>
      ))}
    </div>
  );
}

function TextField({
  value,
  onCommit,
  multiline,
  rows = 3,
  placeholder,
}: {
  value: string;
  onCommit: (v: string) => void;
  multiline?: boolean;
  rows?: number;
  placeholder?: string;
}) {
  const [v, setV] = useState(value);
  useEffect(() => setV(value), [value]);
  const commit = () => v !== value && onCommit(v);
  return multiline ? (
    <textarea
      value={v}
      rows={rows}
      placeholder={placeholder}
      onChange={(e) => setV(e.target.value)}
      onBlur={commit}
      className="field resize-y text-[13px] leading-relaxed"
    />
  ) : (
    <input
      value={v}
      placeholder={placeholder}
      spellCheck={false}
      onChange={(e) => setV(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => e.key === "Enter" && (e.target as HTMLInputElement).blur()}
      className="field text-[13px]"
    />
  );
}

function KeyField({ name, saved, onSaved }: { name: "asr" | "llm"; saved: boolean; onSaved: (v: boolean) => void }) {
  const [v, setV] = useState("");
  const commit = async () => {
    if (!v) return;
    try {
      await api.setSecret(name, v);
      setV("");
      onSaved(true);
      toast("API Key 已保存");
    } catch (e) {
      toast(String(e), "error");
    }
  };
  return (
    <div className="flex w-full items-center gap-2">
      <div className="relative flex-1">
        <KeyRound size={13} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-faint" />
        <input
          type="password"
          value={v}
          placeholder={saved ? "已保存（输入新值可替换）" : "sk-..."}
          onChange={(e) => setV(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => e.key === "Enter" && commit()}
          className="field !pl-8 text-[13px]"
        />
      </div>
      {saved && (
        <>
          <Check size={15} className="text-ok" />
          <button
            onClick={async () => {
              await api.setSecret(name, "");
              onSaved(false);
            }}
            className="text-[12px] text-faint hover:text-danger"
          >
            清除
          </button>
        </>
      )}
    </div>
  );
}

function Toggle({ checked, onChange }: { checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <button
      onClick={() => onChange(!checked)}
      className={`relative h-[22px] w-[38px] rounded-full transition-colors ${checked ? "bg-accent" : "bg-line"}`}
    >
      <span
        className={`absolute top-[2px] h-[18px] w-[18px] rounded-full bg-white shadow transition-all ${
          checked ? "left-[18px]" : "left-[2px]"
        }`}
      />
    </button>
  );
}
