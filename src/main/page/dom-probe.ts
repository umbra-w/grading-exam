/**
 * 页面探测（DOM probe）—— 让适配包的选择器在**页面里**执行，主进程只解析结果。
 *
 * 为什么不在主进程解析整页 DOM：
 *   - 主进程没有 DOM，要引入 jsdom/linkedom（几 MB 依赖 + 解析成本）；
 *   - 整页 outerHTML 可能几 MB，还带姓名考号，序列化出来又要脱敏。
 *
 * 改为：把适配包的**选择器**拼成一段只读脚本注入页面，页面回传一个精简 JSON。
 * 主进程这边只做三件事：稳定图片键（去签名）、组装快照、判定三特征。
 *
 * 安全约束：
 *   - 脚本**只读**（querySelector / getBoundingClientRect / getAttribute），
 *     不点、不填、不改 DOM；
 *   - 不回传整页文本，只回传节点标识与图片 URL。
 *
 * 边界：`PlatformBrowser` 是薄绑定（真机验证过才能算数）；本模块纯逻辑可测。
 */

import { stableImageKey, snapshotOf, isVisible, maxScoreFromOnkeydown } from '@shared/adapters/types';
import type { PaperSnapshot, ScoreUnit } from '@shared/adapters';
import { QITIAN_SELECTORS } from '@shared/adapters/qitian';
import { QITIAN_REVIEW_SELECTORS } from '@shared/adapters/qitian-review';

export interface ProbeSelectors {
  /** 题图候选选择器（按顺序，命中即用） */
  image: readonly string[];
  /** 分数输入框候选 */
  scoreInput: readonly string[];
  /** 提交按钮候选 */
  submit: readonly string[];
  /** 满分属性名（如 onkeydown）；不传则不读满分 */
  maxScoreAttr?: string;
}

/** 平台 → 选择器。新增平台在这里登记即可，探测脚本无需改。 */
const PROBE_SELECTORS: Record<string, ProbeSelectors> = {
  qitian: {
    image: [QITIAN_SELECTORS.ANSWER_IMAGE],
    scoreInput: [QITIAN_SELECTORS.SCORE_INPUT],
    submit: [QITIAN_SELECTORS.SUBMIT],
    maxScoreAttr: 'onkeydown',
  },
  // 回评页：题图容器少一个 e（paperimag），分数框换成 txtDFen/txtGFen，无提交按钮
  'qitian-review': {
    image: [QITIAN_REVIEW_SELECTORS.ANSWER_IMAGE],
    scoreInput: ['#txtDFen, #txtGFen'],
    submit: [],
    maxScoreAttr: 'onkeydown',
  },
};

export function selectorsOf(adapterId: string): ProbeSelectors | null {
  return PROBE_SELECTORS[adapterId] ?? null;
}

/**
 * 生成注入脚本。只读，且对每个候选选择器做 try/catch——
 * 平台改版导致选择器语法错时，返回空数组而不是让整段脚本炸掉。
 */
export function buildProbeScript(Selectors: ProbeSelectors): string {
  const sel = JSON.stringify({
    image: Selectors.image,
    scoreInput: Selectors.scoreInput,
    submit: Selectors.submit,
    maxAttr: Selectors.maxScoreAttr ?? '',
  });
  return `(() => {
  const S = ${sel};
  const q = (list) => {
    const out = [];
    for (const s of list) { try { out.push(...document.querySelectorAll(s)); } catch (e) {} }
    return out;
  };
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    if (!r || r.width <= 0 || r.height <= 0) return false;
    const st = getComputedStyle(el);
    return st.display !== 'none' && st.visibility !== 'hidden';
  };
  const images = q(S.image)
    .filter(visible)
    .map((el) => ({ src: el.currentSrc || el.src || el.getAttribute('href') || '' }));
  const units = q(S.scoreInput)
    .filter((el) => el.type !== 'hidden' && visible(el))
    .map((el) => ({
      id: el.id || '',
      maxAttr: S.maxAttr ? (el.getAttribute(S.maxAttr) || '') : '',
    }));
  return JSON.stringify({
    url: location.href,
    images,
    units,
    hasSubmit: q(S.submit).length > 0,
  });
})()`;
}

/** 页面回传的精简结构 */
export interface ProbeResult {
  url: string;
  images: Array<{ src: string }>;
  units: Array<{ id: string; maxAttr: string }>;
  hasSubmit: boolean;
}

export interface ParsedProbe {
  detected: boolean;
  paper: PaperSnapshot | null;
  units: ScoreUnit[];
  problems: string[];
  /** 页面当前 URL（用于核对是否被重定向到登录页） */
  pageUrl: string;
}

/**
 * 解析页面回传的 JSON。
 *
 * 与适配包同口径的判定：
 *   - 三特征：图 + 分数框 + 提交按钮，缺一不算批改页；
 *   - 图片键必须去签名（否则同一份卷两次读不等）；
 *   - 满分读不到给 null，**不猜**。
 */
export function parseProbeResult(
  raw: string,
  expectedUrlHost?: string,
  options: { requireSubmit?: boolean } = {},
): ParsedProbe {
  // 回评页本来就没有提交按钮（只读），不能拿批改页三特征去要求它。
  // 是否要求提交由适配包能力决定，调用方传进来，不在解析层猜。
  const requireSubmit = options.requireSubmit ?? true;
  const problems: string[] = [];
  let data: ProbeResult;
  try {
    data = JSON.parse(raw) as ProbeResult;
  } catch (e) {
    return {
      detected: false,
      paper: null,
      units: [],
      problems: [`页面回传不是合法 JSON：${(e as Error).message}`],
      pageUrl: '',
    };
  }

  const pageUrl = typeof data.url === 'string' ? data.url : '';
  if (expectedUrlHost && pageUrl) {
    try {
      if (new URL(pageUrl).hostname !== expectedUrlHost) {
        problems.push(`页面已跳转到 ${pageUrl}（可能掉登录），不做自动化`);
      }
    } catch {
      problems.push(`页面 URL 无法解析：${pageUrl}`);
    }
  }

  const imageKeys = (Array.isArray(data.images) ? data.images : [])
    .map((i) => stableImageKey(i?.src ?? ''))
    .filter((k): k is string => typeof k === 'string');
  const paper = snapshotOf(imageKeys);

  const units: ScoreUnit[] = (Array.isArray(data.units) ? data.units : []).map((u) => {
    const maxAttr = typeof u?.maxAttr === 'string' ? u.maxAttr : '';
    return {
      id: typeof u?.id === 'string' ? u.id : '',
      label: '',
      maxScore: maxAttr ? maxScoreFromOnkeydown(maxAttr) : null,
    };
  });

  const hasSubmit = data.hasSubmit === true;
  const detected = Boolean(paper) && units.length > 0 && (hasSubmit || !requireSubmit);

  if (!paper) problems.push('页面上没有可见的答题图（未加载完、已换卷，或不是批改页）');
  if (!units.length) problems.push('页面上没有可见的分数输入框');
  // 只读页（回评）不要求提交按钮；有要求时缺了才是问题
  if (requireSubmit && !hasSubmit) problems.push('页面上找不到提交按钮');

  return { detected, paper, units, problems, pageUrl };
}

/** 兜底导出：适配包若需要可见性判定（与页面内脚本保持同一语义） */
export { isVisible };
