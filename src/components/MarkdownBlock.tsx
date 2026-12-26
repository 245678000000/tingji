import { memo, useCallback, useMemo } from "react";
import { marked } from "marked";
import DOMPurify, { type Config } from "dompurify";

/** 可跳转的会议引用目标（仅保留必要字段以保证 memo 稳定） */
export interface CiteTarget {
  id: string;
  title: string;
}

interface MarkdownBlockProps {
  /** 待渲染的 Markdown 原文 */
  content?: string | null;
  /** 容器自定义样式类 */
  className?: string;
  /** 当前项目内可用于匹配 [会议标题 MM:SS] 的会议列表 */
  targets?: CiteTarget[];
  /** 点击引用徽章时的安全跳转回调 */
  onCiteClick?: (transcriptId: string, seekTo?: number) => void;
}

/** 跳过内部文本替换的 HTML 标签，防止破坏代码块与已有交互元素 */
const SKIP_TAGS = new Set(["CODE", "PRE", "A", "BUTTON", "SCRIPT", "STYLE"]);

/**
 * 严格 HTML 净化配置：
 * 1. 禁止原始 Markdown HTML 注入按钮、脚本、样式与表单控件；
 * 2. 禁止外部 HTML 携带内部引用委托属性与内联事件/样式；
 * 3. 仅放行 https://、http:// 与 mailto: 协议链接。
 */
const SANITIZE_CONFIG: Config = {
  FORBID_TAGS: [
    "button",
    "script",
    "style",
    "iframe",
    "object",
    "embed",
    "form",
    "input",
    "textarea",
    "select",
    "option",
  ],
  FORBID_ATTR: [
    "data-cite-tid",
    "data-cite-seek",
    "data-cite-ambiguous",
    "style",
    "onerror",
    "onload",
    "onclick",
    "onmouseover",
    "onfocus",
  ],
  ALLOW_DATA_ATTR: false,
  ALLOWED_URI_REGEXP: /^(?:https?:\/\/|mailto:)/i,
};

type MatchResult =
  | { kind: "unique"; target: CiteTarget }
  | { kind: "ambiguous"; count: number }
  | { kind: "none" };

interface TargetIndex {
  items: Array<{ target: CiteTarget; norm: string }>;
  /** 按规范化标题分组，统计同名会议数量以防止歧义误跳 */
  exactByNorm: Map<string, CiteTarget[]>;
}

/** 规范化标题文本用于宽松匹配（去除外层书名号/引号与多余空白） */
function normalizeTitle(raw: string): string {
  return raw
    .trim()
    .replace(/^[《「『"“'‘【]+/, "")
    .replace(/[》」』"”'’】]+$/, "")
    .replace(/\s+/g, " ")
    .trim()
    .toLowerCase();
}

/** 构建规范化标题索引并统计同名会议数，同 ID 去重 */
function buildTargetIndex(targets: CiteTarget[]): TargetIndex {
  const items: Array<{ target: CiteTarget; norm: string }> = [];
  const exactByNorm = new Map<string, CiteTarget[]>();
  const seenIds = new Set<string>();

  for (const target of targets) {
    if (!target.id || seenIds.has(target.id)) continue;
    seenIds.add(target.id);
    const norm = normalizeTitle(target.title);
    if (!norm) continue;
    items.push({ target, norm });
    const group = exactByNorm.get(norm);
    if (group) {
      group.push(target);
    } else {
      exactByNorm.set(norm, [target]);
    }
  }
  return { items, exactByNorm };
}

/**
 * 严格解析 MM:SS 或 H:MM:SS / HH:MM:SS（兼容全角冒号）为秒数。
 * 强制校验范围：小时 0..23、分钟 0..59、秒 0..59，拒绝 99:99、60:00 等非法时间。
 */
function parseClockSeconds(raw: string): number | null {
  const normalized = raw.trim().replace(/：/g, ":");
  if (/^\d{1,2}:\d{2}$/.test(normalized)) {
    const [m, s] = normalized.split(":").map(Number);
    if (m < 0 || m > 59 || s < 0 || s > 59) return null;
    return m * 60 + s;
  }
  if (/^\d{1,2}:\d{2}:\d{2}$/.test(normalized)) {
    const [h, m, s] = normalized.split(":").map(Number);
    if (h < 0 || h > 23 || m < 0 || m > 59 || s < 0 || s > 59) return null;
    return h * 3600 + m * 60 + s;
  }
  return null;
}

/** 仅执行精确标题匹配（用于判定完整括号内容本身是否为某场会议标题） */
function matchExactTarget(rawTitle: string, index: TargetIndex): MatchResult {
  const norm = normalizeTitle(rawTitle);
  if (!norm) return { kind: "none" };
  const exact = index.exactByNorm.get(norm);
  if (!exact || exact.length === 0) return { kind: "none" };
  if (exact.length >= 2) return { kind: "ambiguous", count: exact.length };
  return { kind: "unique", target: exact[0] };
}

/**
 * 按标题文本匹配项目会议：
 * 1. 优先精确匹配，若存在 ≥2 场同名会议直接标记为歧义，绝不盲跳第一条；
 * 2. 包含匹配要求双方长度 >= 3、相似度 >= 0.45，且仅当候选唯一时允许跳转。
 */
function matchTarget(rawTitle: string, index: TargetIndex): MatchResult {
  const norm = normalizeTitle(rawTitle);
  if (!norm) return { kind: "none" };

  // 第一轮：精确匹配并检测同名冲突
  const exact = index.exactByNorm.get(norm);
  if (exact && exact.length > 0) {
    if (exact.length >= 2) return { kind: "ambiguous", count: exact.length };
    return { kind: "unique", target: exact[0] };
  }

  // 第二轮：安全包含匹配，若存在多场相近候选同样判定为歧义
  if (norm.length < 3) return { kind: "none" };
  const candidates: Array<{ target: CiteTarget; norm: string }> = [];
  for (const item of index.items) {
    if (item.norm.length < 3) continue;
    if (item.norm.includes(norm) || norm.includes(item.norm)) {
      const score = Math.min(item.norm.length, norm.length) / Math.max(item.norm.length, norm.length);
      if (score >= 0.45) {
        candidates.push(item);
      }
    }
  }
  if (candidates.length === 0) return { kind: "none" };
  if (candidates.length >= 2) return { kind: "ambiguous", count: candidates.length };

  const only = candidates[0];
  const sameNormCount = index.exactByNorm.get(only.norm)?.length ?? 1;
  if (sameNormCount >= 2) return { kind: "ambiguous", count: sameNormCount };
  return { kind: "unique", target: only.target };
}

/** 收集安全区域内的全部文本节点，避开代码块与已有交互元素 */
function collectReplaceableTextNodes(root: Node, out: Text[]) {
  for (let child = root.firstChild; child; child = child.nextSibling) {
    if (child.nodeType === Node.TEXT_NODE) {
      const text = child as Text;
      if (text.nodeValue && text.nodeValue.includes("[")) {
        out.push(text);
      }
    } else if (child.nodeType === Node.ELEMENT_NODE) {
      const el = child as Element;
      if (!SKIP_TAGS.has(el.tagName)) {
        collectReplaceableTextNodes(el, out);
      }
    }
  }
}

/** 严格解析单点时间戳或时间区间（要求 end >= start），返回起始秒数与规范展示文本 */
function parseTimeExpr(expr: string): { seekSecs: number; displayTime: string } | null {
  const trimmed = expr.trim();
  if (!trimmed) return null;

  const rangeMatch = /^([^\s\-~—–到至]+)\s*[-~—–到至]\s*([^\s\-~—–到至]+)$/.exec(trimmed);
  if (rangeMatch) {
    const startSecs = parseClockSeconds(rangeMatch[1]);
    const endSecs = parseClockSeconds(rangeMatch[2]);
    if (startSecs == null || endSecs == null || endSecs < startSecs) return null;
    return {
      seekSecs: startSecs,
      displayTime: rangeMatch[1].replace(/：/g, ":"),
    };
  }

  const startSecs = parseClockSeconds(trimmed);
  if (startSecs == null) return null;
  return {
    seekSecs: startSecs,
    displayTime: trimmed.replace(/：/g, ":"),
  };
}

type TimeTailParseResult =
  | { kind: "none" }
  | { kind: "invalid" }
  | { kind: "valid"; titlePart: string; seekSecs: number; displayTime: string };

/**
 * 先探测括号内容末尾是否带有疑似时间尾缀，再执行严格时间解析。
 * 一旦检测到带冒号的时间样尾缀（如 12:xx、99:99、1:2:3:4、ab:cd、:30、12:、-12:30、12:30-15:xx 等）
 * 且无法通过 parseClockSeconds 合法解析，一律返回 "invalid"，严禁回退进入模糊标题匹配。
 */
function extractTimeTail(inner: string, targetIndex: TargetIndex): TimeTailParseResult {
  // 1. 拦截空白/标点后紧跟负号的疑似负时间戳（如 [周例会 -12:30]、[周例会 -12:xx]）
  if (/(?:^|[\s,，·@:：])-\S*[:：]\S*(?:\s*[-~—–到至]\s*\S*)?$/.test(inner)) {
    return { kind: "invalid" };
  }

  // 辅助解析紧贴标题的无空格分隔符（如 [Q1 复盘会-12:30]、[周例会:12:30]），
  // 要求分隔符前非 ASCII 字母/数字/冒号，避免将 1:02:03:04 或 ab:12:30 从中间误拆
  const tightSepRe =
    /^(.*[^A-Za-z0-9:：\s])([-—:：])([^\s,，·@]*[:：][^\s,，·@]*(?:\s*[-~—–到至]\s*[^\s,，·@]+)*)$/;
  const tryTightSep = (): TimeTailParseResult | null => {
    const tightCap = tightSepRe.exec(inner);
    if (!tightCap) return null;
    const titlePart = tightCap[1].trim();
    const tailRaw = tightCap[3].trim();
    if (!titlePart) return { kind: "invalid" };
    const parsed = parseTimeExpr(tailRaw);
    if (!parsed) return { kind: "invalid" };
    return { kind: "valid", titlePart, ...parsed };
  };

  // 2. 探测「主体 + 明确分隔符（破折号/冒号空格/空白标点）+ 含冒号的末尾完整时间样片段（含可选区间）」
  // 尾段起始段强制要求包含冒号，避免把标题中的普通中文词（如 "Q1 复盘会 - 05:10" 的 "复盘会"）误并入时间区间
  const tailRangeRe =
    /^(.*?)(?:\s+[-—]\s+|[:：]\s+|[\s,，·@]+)([^\s,，·@]*[:：][^\s,，·@]*(?:\s*[-~—–到至]\s*[^\s,，·@]+)*)$/;
  const rangeCap = tailRangeRe.exec(inner);
  if (rangeCap) {
    const titlePart = rangeCap[1].trim();
    const tailRaw = rangeCap[2].trim();
    if (titlePart) {
      // 避免三段以上连续时间戳被部分拆解（如 "周例会 12:30 - 15:00 - 16:00"）
      const titleEndsWithTimeLike =
        /(?:^|[\s,，·@])[^\s,，·@]*[:：][^\s,，·@]*$/.test(titlePart) &&
        matchExactTarget(titlePart, targetIndex).kind === "none";
      if (!titleEndsWithTimeLike) {
        const parsed = parseTimeExpr(tailRaw);
        if (parsed) {
          return { kind: "valid", titlePart, ...parsed };
        }
      }
    }
    // 兼容「标题含空格 + 紧贴无空格分隔符 + 合法时间」（如 [Q1 复盘会-12:30]）
    const tightResult = tryTightSep();
    if (tightResult) return tightResult;
    return { kind: "invalid" };
  }

  // 3. 单独尝试紧贴标题的无空格分隔符（如 [周例会-12:30]、[周例会:12:xx]）
  const tightResult = tryTightSep();
  if (tightResult) return tightResult;

  // 4. 兜底拦截其余所有末尾疑似时间形态（如 [会议 :xx]、[会议 12:30 -]、[会议12:xx]、[会议99:99]）
  if (
    /\s+[:：][^\s]*$/.test(inner) ||
    /(?:^|[\s,，·@])[^\s,，·@]*[:：][^\s,，·@]*\s*[-~—–到至]\s*$/.test(inner) ||
    /(?:\d[:：][^\s]*|[^\s]*[:：]\d)$/.test(inner)
  ) {
    return { kind: "invalid" };
  }

  return { kind: "none" };
}

/**
 * 仅在 DOMPurify 净化完成后调用：将安全文本节点中的 [会议标题 MM:SS] / [会议标题]
 * 转为可信 DOM 引用按钮；同名歧义会议仅标注提示不跳转，非法时间戳直接忽略。
 * 全程使用 DOM API 与 textContent 构造节点，严禁拼接未转义 HTML。
 */
function enhanceCitationsInSanitizedHtml(sanitizedHtml: string, targets: CiteTarget[]): string {
  if (!sanitizedHtml || targets.length === 0 || typeof document === "undefined") {
    return sanitizedHtml;
  }

  const targetIndex = buildTargetIndex(targets);
  if (targetIndex.items.length === 0) return sanitizedHtml;

  const tpl = document.createElement("template");
  tpl.innerHTML = sanitizedHtml;

  const textNodes: Text[] = [];
  collectReplaceableTextNodes(tpl.content, textNodes);
  if (textNodes.length === 0) return sanitizedHtml;

  let changed = false;
  const bracketRe = /\[([^\[\]\n]{1,120})\]/g;

  for (const node of textNodes) {
    const raw = node.nodeValue ?? "";
    bracketRe.lastIndex = 0;

    let match: RegExpExecArray | null;
    let lastIdx = 0;
    let nodeChanged = false;
    const frag = document.createDocumentFragment();

    while ((match = bracketRe.exec(raw)) !== null) {
      const fullMatch = match[0];
      const inner = match[1].trim();
      if (!inner) continue;

      let result: MatchResult = { kind: "none" };
      let seekSecs: number | undefined;
      let displayTime: string | undefined;

      // 先检查完整文本是否精确对应某场会议标题（避免标题本身含冒号或数字被误拆）
      const exactFull = matchExactTarget(inner, targetIndex);
      if (exactFull.kind !== "none") {
        result = exactFull;
      } else {
        const tail = extractTimeTail(inner, targetIndex);
        if (tail.kind === "invalid") {
          // 检测到疑似时间尾缀但无法合法解析：保持纯文本，严禁回退至模糊标题匹配
          continue;
        }
        if (tail.kind === "valid") {
          result = matchTarget(tail.titlePart, targetIndex);
          if (result.kind === "unique") {
            seekSecs = tail.seekSecs;
            displayTime = tail.displayTime;
          }
        } else {
          result = matchTarget(inner, targetIndex);
        }
      }

      if (result.kind === "none") continue;

      if (match.index > lastIdx) {
        frag.appendChild(document.createTextNode(raw.slice(lastIdx, match.index)));
      }

      if (result.kind === "ambiguous") {
        // 同名/相近多场会议存在歧义：仅展示不可点击提示标签，避免盲跳错误会议
        const badge = document.createElement("span");
        badge.className =
          "mx-0.5 inline-flex max-w-full cursor-help items-center gap-1 rounded-md border border-dashed border-line bg-hover/60 px-1.5 py-0.5 align-baseline text-[11.5px] leading-tight text-muted";
        badge.title = `存在 ${result.count} 场同名或相近会议，无法仅凭标题唯一跳转（请使用下方原话证据或从会议时间线打开）`;
        badge.textContent = fullMatch;
        frag.appendChild(badge);
      } else {
        const matched = result.target;
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className =
          "mx-0.5 inline-flex max-w-full cursor-pointer items-center gap-1 rounded-md bg-accent-soft/80 px-1.5 py-0.5 align-baseline text-[11.5px] font-medium leading-tight text-accent transition-colors hover:bg-accent-soft hover:underline";
        btn.setAttribute("data-cite-tid", matched.id);
        if (seekSecs != null) {
          btn.setAttribute("data-cite-seek", String(seekSecs));
        }
        btn.title =
          displayTime != null
            ? `跳转到《${matched.title}》 ${displayTime} 回放原声`
            : `跳转到会议《${matched.title}》`;
        btn.textContent = displayTime != null ? `▶ ${matched.title} ${displayTime}` : matched.title;
        frag.appendChild(btn);
      }

      lastIdx = match.index + fullMatch.length;
      nodeChanged = true;
      changed = true;
    }

    if (nodeChanged) {
      if (lastIdx < raw.length) {
        frag.appendChild(document.createTextNode(raw.slice(lastIdx)));
      }
      node.parentNode?.replaceChild(frag, node);
    }
  }

  return changed ? tpl.innerHTML : sanitizedHtml;
}

/**
 * 带缓存的 Markdown 安全渲染组件：
 * 1. 通过 React.memo + useMemo 避免高频状态刷新时重复执行 marked.parse 与 DOMPurify.sanitize；
 * 2. 先经严格 DOMPurify 配置净化（禁止原始 HTML 注入按钮、内部属性与危险链接），
 *    再由可信 DOM 遍历器将正文中的唯一 [会议标题 MM:SS] / [会议标题] 识别为受控跳转徽章。
 */
const MarkdownBlock = memo(function MarkdownBlock({
  content,
  className = "prose-summary selectable",
  targets,
  onCiteClick,
}: MarkdownBlockProps) {
  const validTargetIds = useMemo(() => {
    if (!targets || targets.length === 0) return null;
    return new Set(targets.map((t) => t.id));
  }, [targets]);

  const html = useMemo(() => {
    if (!content) return "";
    const parsed = marked.parse(content, { async: false }) as string;
    const sanitized = DOMPurify.sanitize(parsed, SANITIZE_CONFIG);
    if (onCiteClick && targets && targets.length > 0) {
      return enhanceCitationsInSanitizedHtml(sanitized, targets);
    }
    return sanitized;
  }, [content, targets, onCiteClick]);

  // 受控事件委托：仅响应当前容器内且通过白名单校验的可信会议引用徽章点击
  const handleClick = useCallback(
    (e: React.MouseEvent<HTMLElement>) => {
      if (!onCiteClick) return;
      const targetEl = e.target as HTMLElement | null;
      const btn = targetEl?.closest<HTMLButtonElement>("button[data-cite-tid]");
      if (!btn || !e.currentTarget.contains(btn)) return;
      const tid = btn.getAttribute("data-cite-tid");
      if (!tid) return;
      if (validTargetIds && !validTargetIds.has(tid)) return;

      e.preventDefault();
      e.stopPropagation();
      const rawSeek = btn.getAttribute("data-cite-seek");
      const seek = rawSeek != null && rawSeek !== "" ? Number(rawSeek) : undefined;
      const validSeek =
        seek != null && Number.isFinite(seek) && seek >= 0 && seek < 86400 ? seek : undefined;
      onCiteClick(tid, validSeek);
    },
    [onCiteClick, validTargetIds],
  );

  if (!html) return null;

  return (
    <article
      className={className}
      onClick={onCiteClick ? handleClick : undefined}
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
});

export default MarkdownBlock;
