/**
 * 声明式适配器（Q6）—— 把"每接一个平台写一个 .ts"降级成"录一次、生成一份 JSON"。
 *
 * 64 个平台拆到底层只有 4 个正交维度：
 *   ① 题图载体：img / svg image / canvas / iframe
 *   ② 分数落点：受控 input / 给分按钮板 / canvas 坐标
 *   ③ 满分来源：属性正则 / 邻近文本 / 手填
 *   ④ 换卷信号：去签名 URL 变化 / Canvas 像素指纹变化
 *
 * 本模块做两件可纯逻辑验证的事：
 *   1. 空间：把 `DeclarativeAdapterSpec` 解释成 `PlatformAdapter`（只读契约）
 *   2. 生成：从"两份人工批阅的快照"里差分出 paperSource / scoreSink / submitTrigger
 *
 * 边界：真实录制器（抓 DOM 快照、导脱敏夹具）是薄绑定，需要浏览器；
 * 本模块只吃快照数组。约 12%~15% 的私有状态/加密混淆平台无法用声明式表达，
 * 仍要手写适配包——这一点不做"全覆盖"的承诺。
 */

import type { PaperSnapshot, PlatformAdapter, ScoreUnit, SubmitCheck } from './types';
import { stableImageKey } from './types';

/* ------------------------------------------------------------ 规格 */

export type MaxScoreRule =
  | { kind: 'attr-regex'; attr: string; pattern: string }
  | { kind: 'text-regex'; scopeCss: string; pattern: string }
  | { kind: 'none' };

export interface DeclarativeAdapterSpec {
  id: string;
  name: string;
  urlMatch: { hostSuffixes: string[]; excludeHosts?: string[] };
  paperSource:
    | { kind: 'dom-img'; selectors: string[] }
    | { kind: 'svg-image'; selectors: string[] }
    | { kind: 'canvas-hash'; selectors: string[] };
  scoreSink:
    | { kind: 'input-list'; selectors: string[]; maxScoreSource: MaxScoreRule }
    | { kind: 'button-pad'; buttonSelectors: string[] }
    | { kind: 'canvas-coord'; x: number; y: number };
  submitTrigger: { selectors: string[] };
}

/* ------------------------------------------------------------ URL 匹配 */

/** 域名后缀匹配：必须显式命中后缀，不做模糊包含（防串台） */
export function matchSpecUrl(spec: DeclarativeAdapterSpec, url: URL): boolean {
  const host = url.hostname.toLowerCase();
  if ((spec.urlMatch.excludeHosts ?? []).some((h) => host === h.toLowerCase() || host.endsWith('.' + h.toLowerCase()))) {
    return false;
  }
  return spec.urlMatch.hostSuffixes.some((suffix) => {
    const s = suffix.toLowerCase();
    return host === s || host.endsWith('.' + s);
  });
}

/* ------------------------------------------------------------ 快照差分 */

/** 录制期间采集的最小元素快照（由薄绑定填，本模块只读） */
export interface ElementSnapshot {
  /** 稳定路径（nth-child 链或 id） */
  path: string;
  tag: string;
  width: number;
  height: number;
  /** 图片类元素的去签名 URL 键 */
  srcKey?: string;
  /** Canvas 的 16×16 灰度指纹（十六进制） */
  canvasHash?: string;
  /** 录制时该元素是否被聚焦/输入过 */
  interacted?: boolean;
  /** 当前值（输入框） */
  value?: string;
  /** 是否被点击过（按钮） */
  clicked?: boolean;
}

export interface RecordingSnapshot {
  elements: ElementSnapshot[];
  /** 这份快照是"批阅并提交后"还是"提交前" */
  phase: 'before-submit' | 'after-submit';
}

export interface DiffResult {
  /** 疑似题图源（面积大且 src/指纹在两次快照间变化） */
  paperSourcePaths: string[];
  /** 疑似分数落点（录制期间被输入/聚焦） */
  scoreSinkPaths: string[];
  /** 疑似提交按钮（最后一次被点击且换卷后仍在） */
  submitTriggerPaths: string[];
  /** 满分候选（从邻近文本里读到的 "N 分"） */
  maxScoreHints: Array<{ path: string; maxScore: number }>;
  /** 差分是否足以生成 spec；不足时给出原因 */
  warnings: string[];
}

const MIN_PAPER_AREA = 150 * 80;

function areaOf(e: ElementSnapshot): number {
  return (e.width || 0) * (e.height || 0);
}

function imageIdentity(e: ElementSnapshot): string | null {
  return e.srcKey ?? e.canvasHash ?? null;
}

function maxScoreFromText(text: string | undefined): number | null {
  if (!text) return null;
  const m = /(\d+(?:\.\d+)?)\s*分/.exec(text);
  return m ? Number(m[1]) : null;
}

/**
 * 两份快照差分。
 *
 * 规则（每条都对应一次实测误判）：
 *  · 题图：面积 > 150×80 且 identity 在 before/after 间**变化**（换卷才会变）
 *  · 分数框：录制期间 interacted=true 的可编辑元素
 *  · 提交按钮：clicked=true 且 after 快照里仍存在（提交后按钮常在）
 *  · 满分：从邻近文本抓 "N 分"；抓不到就留空（**不猜**）
 */
export function diffSnapshots(before: RecordingSnapshot, after: RecordingSnapshot): DiffResult {
  const warnings: string[] = [];
  const afterByPath = new Map(after.elements.map((e) => [e.path, e]));

  const paperSourcePaths: string[] = [];
  for (const e of before.elements) {
    if (areaOf(e) < MIN_PAPER_AREA) continue;
    const beforeId = imageIdentity(e);
    if (!beforeId) continue;
    const afterEl = afterByPath.get(e.path);
    const afterId = afterEl ? imageIdentity(afterEl) : null;
    if (!afterId || afterId !== beforeId) paperSourcePaths.push(e.path);
  }
  if (!paperSourcePaths.length) warnings.push('没找到换卷时会变的题图元素（面积 > 150×80 且 src/指纹变化）');

  const scoreSinkPaths = before.elements.filter((e) => e.interacted).map((e) => e.path);
  if (!scoreSinkPaths.length) warnings.push('录制期间没有元素被输入/聚焦，无法定位分数框');

  const submitTriggerPaths = before.elements.filter((e) => e.clicked && afterByPath.has(e.path)).map((e) => e.path);
  if (!submitTriggerPaths.length) warnings.push('没找到提交按钮（录制期间未被点击或换卷后消失）');

  const maxScoreHints: Array<{ path: string; maxScore: number }> = [];
  for (const e of before.elements) {
    const hint = maxScoreFromText((e as ElementSnapshot & { nearText?: string }).nearText);
    if (hint !== null) maxScoreHints.push({ path: e.path, maxScore: hint });
  }

  return { paperSourcePaths, scoreSinkPaths, submitTriggerPaths, maxScoreHints, warnings };
}

/* ------------------------------------------------------------ 解释器 */

function cssEscapeId(id: string): string {
  return id.replace(/([^\w-])/g, '\\$1');
}

/** 把 spec 解释成只读 PlatformAdapter */
export function createDeclarativeAdapter(spec: DeclarativeAdapterSpec): PlatformAdapter {
  function queryAll(doc: Document, selectors: readonly string[]): Element[] {
    const out: Element[] = [];
    for (const sel of selectors) {
      try {
        out.push(...Array.from(doc.querySelectorAll(sel)));
      } catch {
        // 选择器语法错误是平台配置问题，不能让整个批改崩掉
      }
    }
    return out;
  }

  function unitId(el: Element, index: number): string {
    return el.id ? cssEscapeId(el.id) : `u:${index}`;
  }

  function readMaxScore(el: Element, rule: MaxScoreRule): number | null {
    if (rule.kind === 'none') return null;
    try {
      if (rule.kind === 'attr-regex') {
        const attr = el.getAttribute(rule.attr) ?? '';
        const m = new RegExp(rule.pattern).exec(attr);
        return m && m[1] ? Number(m[1]) : null;
      }
      const scope = el.closest(rule.scopeCss) ?? el.parentElement;
      const text = scope?.textContent ?? '';
      const m = new RegExp(rule.pattern).exec(text);
      return m && m[1] ? Number(m[1]) : null;
    } catch {
      return null;
    }
  }

  return {
    id: spec.id,
    name: spec.name,
    matches(url: URL): boolean {
      return matchSpecUrl(spec, url);
    },
    detect(doc: Document): boolean {
      const papers = queryAll(doc, spec.paperSource.selectors);
      const sinks = spec.scoreSink.kind === 'input-list' ? queryAll(doc, spec.scoreSink.selectors) : [];
      const submit = queryAll(doc, spec.submitTrigger.selectors);
      // 三特征齐备才算：只有提交按钮的页面不是批改页
      return papers.length > 0 && (sinks.length > 0 || spec.scoreSink.kind !== 'input-list') && submit.length > 0;
    },
    readTaskKey(url: URL, doc: Document): string | null {
      const segments = url.pathname.split('/').filter(Boolean);
      if (!segments.length) return null;
      // 用"路径 + 页面标题"做题目级键：同一题换学生不变
      return `${url.host}/${segments.slice(0, 2).join('/')}::${(doc.title || '').trim()}`.slice(0, 200);
    },
    readPaper(doc: Document): PaperSnapshot | null {
      const keys: string[] = [];
      for (const el of queryAll(doc, spec.paperSource.selectors)) {
        if (spec.paperSource.kind === 'canvas-hash') {
          // Canvas 指纹由薄绑定算好后放在 data-paper-key 上；这里只读
          const k = el.getAttribute('data-paper-key');
          if (k) keys.push(k);
          continue;
        }
        const raw = el.getAttribute('src') ?? el.getAttribute('href') ?? '';
        const key = stableImageKey(raw);
        if (key) keys.push(key);
      }
      if (!keys.length) return null;
      const identity = JSON.stringify([...keys].sort());
      return { imageKeys: keys, identity };
    },
    readScoreUnits(doc: Document): ScoreUnit[] {
      const sink = spec.scoreSink;
      if (sink.kind === 'button-pad') {
        return queryAll(doc, sink.buttonSelectors).map((el, i) => ({
          id: unitId(el, i),
          label: (el.textContent ?? '').trim(),
          maxScore: Number((el.textContent ?? '').trim()) || null,
        }));
      }
      if (sink.kind === 'canvas-coord') {
        return [{ id: 'canvas', label: '', maxScore: null }];
      }
      // 解构后再进闭包：直接把 spec.scoreSink 写进 map 回调时 TS 收窄会失效
      const inputSink = sink;
      return queryAll(doc, inputSink.selectors).map((el, i) => ({
        id: unitId(el, i),
        label: (el.getAttribute('aria-label') ?? el.getAttribute('title') ?? '').trim(),
        maxScore: readMaxScore(el, inputSink.maxScoreSource),
      }));
    },
    checkSubmit(doc: Document, expected: PaperSnapshot): SubmitCheck {
      const reasons: string[] = [];
      const paper = this.readPaper(doc);
      if (!paper) reasons.push('读不到当前答卷图片（可能仍在加载）');
      else if (paper.identity !== expected.identity) reasons.push('页面答卷已变（图片身份不一致），拒绝提交');

      const units = this.readScoreUnits(doc);
      const inputs = spec.scoreSink.kind === 'input-list' ? queryAll(doc, spec.scoreSink.selectors) : [];
      const values = inputs.map((el) => {
        const raw = (el as HTMLInputElement).value ?? '';
        const n = Number(raw);
        return raw.trim() && Number.isFinite(n) ? n : null;
      });
      values.forEach((v, i) => {
        if (v === null) reasons.push(`第 ${i + 1} 个评分单元为空或非数字`);
        else if (units[i]?.maxScore !== null && units[i]?.maxScore !== undefined && v > (units[i]!.maxScore as number)) {
          reasons.push(`第 ${i + 1} 个评分单元 ${v} 分超过满分 ${units[i]!.maxScore}`);
        }
      });

      const submit = queryAll(doc, spec.submitTrigger.selectors)[0];
      if (!submit) reasons.push('找不到提交按钮');
      else if ((submit as HTMLButtonElement).disabled) reasons.push('提交按钮处于禁用态');

      return { ok: reasons.length === 0, reasons, values };
    },
  };
}
