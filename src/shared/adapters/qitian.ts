/**
 * 七天网络（7net.cc）适配包 —— 首个真实平台适配，依据现场勘测 + 前端源码。
 *
 * 证据来源（2026-12-06 实测，账号为本人的阅卷账号，全程只读）：
 *  - 批改页 `https://yj.7net.cc/Review?first=yes&reviewMode=0&km=…&th=…&yjType=yj&teacherGuid=…`
 *  - 答题图由 `reviewer.js` 动态插入：`#paperImage > span.reviewimg > img`
 *  - 评分表 `#dutailBot`，每个评分单元 `input#tbsN`，带 `onkeydown="inputByKey(event,i,n,max)"`
 *  - 提交按钮 `input#subfen[onclick=yjsubmit()]`，提交成功后 `nextRegion()` 换下一份
 *  - 回评页 `record?...` 用 `img.papimg`，分页 `input.pageNum`（1/431），无提交按钮
 *
 * 为什么高亮这些而不是写"通用选择器"：
 * 图是运行时插进来的（静态 HTML 里没有），分数框 id 带序号且选做题会变
 * （`tbs1a`），提交按钮是 input 不是 button。这三条任何一条按"常见写法"猜都会失效。
 */

import {
  type PlatformAdapter,
  type ScoreUnit,
  isVisible,
  maxScoreFromOnkeydown,
  parseScore,
  snapshotOf,
  stableImageKey,
} from './types';

const ANSWER_IMAGE = '#paperImage .reviewimg img';
const SCORE_AREA = '#dutailBot';
const SCORE_INPUT = '#dutailBot input[id^="tbs"]';
const SUBMIT = '#subfen';

/** 旧版阅卷域名；新版 yj5 的 DOM 不同，必须另写包（不要在这里兜底） */
function isLegacyHost(host: string): boolean {
  const h = host.toLowerCase();
  return h.endsWith('7net.cc') || h.endsWith('qt7.cn') || h.endsWith('qt7.net');
}

function query(doc: Document, sel: string): Element[] {
  return Array.from(doc.querySelectorAll(sel));
}

export const qitianAdapter: PlatformAdapter = {
  id: 'qitian',
  name: '七天网络',

  matches(url) {
    if (!isLegacyHost(url.hostname)) return false;
    // 新版 yj5 的批改页是另一套结构，交给 qitian-new（未实现前不要误命中）
    if (url.hostname.toLowerCase().startsWith('yj5.')) return false;
    // /record（回评页）交给 qitian-review 包：两页 DOM 不同，选择器不能混用。
    // 两个包都认 /record 会让 resolveAdapter 抛「多包命中」，直接停用整页。
    return url.pathname === '/Review';
  },

  detect(doc) {
    const hasImage = query(doc, ANSWER_IMAGE).length > 0;
    const hasInput = query(doc, SCORE_INPUT).length > 0;
    const hasSubmit = query(doc, SUBMIT).length > 0;
    // 三特征必须同框：普通页也可能有 input/按钮（如查询框），单独出现不得放行
    return hasImage && hasInput && hasSubmit;
  },

  readTaskKey(url) {
    const km = url.searchParams.get('km');
    const th = url.searchParams.get('th');
    if (!km || !th) return null;
    const yjType = url.searchParams.get('yjType') || 'yj';
    return `qitian|${yjType}|${km}|${th}`;
  },

  readPaper(doc) {
    const imgs = query(doc, ANSWER_IMAGE).filter((el) => isVisible(el));
    return snapshotOf(imgs.map((el) => stableImageKey((el as HTMLImageElement).src || '')));
  },

  readScoreUnits(doc) {
    const units: ScoreUnit[] = [];
    for (const el of query(doc, SCORE_INPUT)) {
      const input = el as HTMLInputElement;
      if (input.type === 'hidden' || !isVisible(input)) continue;
      const row = input.closest('.timuArea');
      const label =
        row?.querySelector('.timuScore p, tr td:first-child p')?.textContent?.trim().replace(/\s+/g, '') ?? '';
      units.push({
        id: input.id || `tbs:${units.length + 1}`,
        label,
        maxScore: maxScoreFromOnkeydown(input.getAttribute('onkeydown')),
      });
    }
    return units;
  },

  checkSubmit(doc, expected) {
    const reasons: string[] = [];
    const paper = this.readPaper(doc);
    if (!paper) {
      reasons.push('页面上没有可见的答题图（可能还在加载，或已换卷）');
    } else if (paper.identity !== expected.identity) {
      reasons.push('答题图已变化：当前页不是评分时的那份卷');
    }

    const units = this.readScoreUnits(doc);
    if (!units.length) reasons.push('没有找到任何分数输入框');

    const values: (number | null)[] = [];
    for (const unit of units) {
      const el = doc.getElementById(unit.id) as HTMLInputElement | null;
      const raw = el?.value ?? '';
      const value = parseScore(raw);
      values.push(value);
      if (value === null) {
        reasons.push(`${unit.label || unit.id} 的分数为空或不是纯数值（读到「${raw}」）`);
        continue;
      }
      if (value < 0) reasons.push(`${unit.label || unit.id} 的分数为负（${value}）`);
      if (unit.maxScore !== null && value > unit.maxScore) {
        reasons.push(`${unit.label || unit.id} 的分数 ${value} 超过满分 ${unit.maxScore}`);
      }
    }

    const submit = doc.querySelector(SUBMIT) as HTMLInputElement | null;
    if (!submit) reasons.push('找不到提交按钮 #subfen');
    else if (submit.disabled) reasons.push('提交按钮处于禁用状态');

    return { ok: reasons.length === 0, reasons, values };
  },
};

export const QITIAN_SELECTORS = {
  ANSWER_IMAGE,
  SCORE_AREA,
  SCORE_INPUT,
  SUBMIT,
  /** 回评页（record）用的结构，与批改页不同，别混用 */
  REVIEW_IMAGE: 'img.papimg',
  REVIEW_PAGER: 'input.pageNum',
} as const;
