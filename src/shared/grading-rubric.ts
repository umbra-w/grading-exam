/**
 * 题目级 rubric：把"什么算对"从提示词里搬进数据。
 *
 * 为什么必须这么做（本次实测教训）：
 *  - 同一道题，模型对「免疫自愈，防御」「若干只野生型小鼠」这类表述时对时错；
 *  - 每次换题都要重新调提示词，等于每次重开发一遍；
 *  - 老师对「多写算不算错」「部分对给不给分」有稳定口径，应该固化成规则。
 *
 * 所以 rubric 是**数据**：每空一条，含标准答案、等价表述、修饰词白名单、
 * 错误项黑名单、部分给分开关。判定由纯函数执行，结果可解释、可回溯。
 *
 * 边界：rubric 只回答"这个空对不对"，不负责给总分（总分由 grade-pipeline 汇总），
 * 也不负责读图（转写由上游视觉模型产出）。
 */

/** 空/评分点的题型。决定用哪种判定器。 */
export type BlankType =
  /** 填空：单一答案 + 等价表 */
  | 'fill'
  /** 说明/依据：多个关系点必须同时命中 */
  | 'explain'
  /** 计算：数值 + 容差 */
  | 'calc'
  /** 论述/作文：不逐字判，交给 AI + 复核 */
  | 'essay';

export interface FillBlank {
  type: 'fill';
  answer: string;
  /** 与标准答案等价的完整表述（人确认后生效） */
  acceptable?: string[];
  /** 不影响判定的修饰词：答案里出现这些不扣分 */
  optionalModifiers?: string[];
  /** 出现任一项即算错（即使标准答案也在） */
  forbidden?: string[];
  /** 是否允许部分给分；默认 false（本次老师口径） */
  partialCredit?: boolean;
}

export interface ExplainBlank {
  type: 'explain';
  /** 必须同时命中的关系点，如 ["②<①","③>②"] */
  points: string[];
  /** 每个关系点的判定关键词/模式；与 points 一一对应 */
  patterns: string[][];
  partialCredit?: boolean;
}

export interface CalcBlank {
  type: 'calc';
  answer: number;
  /** 允许误差（绝对值） */
  tolerance: number;
  unit?: string;
}

export interface EssayBlank {
  type: 'essay';
  /** 交给 AI 评分时的要点 */
  points: string[];
  fullScore: number;
}

export type RubricBlank = FillBlank | ExplainBlank | CalcBlank | EssayBlank;

export interface Rubric {
  questionId: string;
  /** rubric 版本号；每次人工修改必须递增，并进审计记录 */
  version: number;
  /** 题目原文（用于复核与审计，不参与判定） */
  stem?: string;
  /** 每空满分（各空相同时用这个，避免每题都写一遍） */
  blankFullScore: number;
  /**
   * 单空分值覆盖（可选）。真实试卷常出现"前 4 空各 2 分、最后 1 空 4 分"，
   * 统一的 blankFullScore 表达不了，必须允许逐空覆盖。
   */
  blankScores?: Record<string, number>;
  /** 题干声明的总分（用于槽位守恒校验，不参与判定） */
  declaredTotalScore?: number;
  blanks: Record<string, RubricBlank>;
}

export interface BlankJudgment {
  blankId: string;
  /** 是否算对 */
  hit: boolean;
  /** 命中依据，写进审计记录：answer / acceptable[1] / modifier / points 等 */
  matchedBy: string;
  /** 不命中时给人看的原因 */
  reason: string;
}

/* ------------------------------------------------------------ 归一化 */

/**
 * 文本归一化：全角转半角、去空白、统一破折号、去尾部标点。
 * 只做"不影响语义"的规整，不做同义替换（那属于 acceptable 的职责）。
 */
export function normalizeText(input: string): string {
  return String(input ?? '')
    .replace(/[\uFF01-\uFF5E]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0xfee0))
    .replace(/\u3000/g, ' ')
    .replace(/[—–－-]/g, '-')
    .replace(/\s+/g, '')
    .replace(/[。.;；,，]+$/, '')
    .trim();
}

/** 去掉修饰词后再比较（仅 fill 使用） */
export function stripModifiers(text: string, modifiers: readonly string[] | undefined): string {
  let out = normalizeText(text);
  for (const m of modifiers ?? []) {
    const mm = normalizeText(m);
    if (!mm) continue;
    out = out.split(mm).join('');
  }
  return out;
}

/* ------------------------------------------------------------ 判定 */

/** 判断 needle 是否为 hay 的子序列（用于识别"答案被多写内容包裹"） */
function isSubsequence(needle: string, hay: string): boolean {
  let i = 0;
  for (const ch of hay) {
    if (i < needle.length && ch === needle[i]) i++;
  }
  return i === needle.length;
}

function judgeFill(blank: FillBlank, transcript: string): BlankJudgment {
  const raw = normalizeText(transcript);
  if (!raw) return { blankId: '', hit: false, matchedBy: '', reason: '空白或无法辨认' };

  const forbidden = (blank.forbidden ?? []).map(normalizeText).filter(Boolean);
  for (const f of forbidden) {
    if (raw.includes(f)) {
      return { blankId: '', hit: false, matchedBy: '', reason: `出现错误项「${f}」` };
    }
  }

  const answer = normalizeText(blank.answer);
  if (!answer) return { blankId: '', hit: false, matchedBy: '', reason: 'rubric 缺少标准答案' };

  // 1) 完全等于标准答案
  if (raw === answer) return { blankId: '', hit: true, matchedBy: 'answer', reason: '' };
  // 2) 等于某个等价表述
  for (const [i, a] of (blank.acceptable ?? []).entries()) {
    if (raw === normalizeText(a)) return { blankId: '', hit: true, matchedBy: `acceptable[${i}]`, reason: '' };
  }
  // 3) 去掉修饰词后等于标准答案或等价表述
  const stripped = stripModifiers(transcript, blank.optionalModifiers);
  if (stripped === answer) return { blankId: '', hit: true, matchedBy: 'modifier', reason: '' };
  for (const [i, a] of (blank.acceptable ?? []).entries()) {
    if (stripped === normalizeText(a)) return { blankId: '', hit: true, matchedBy: `modifier+acceptable[${i}]`, reason: '' };
  }
  // 4) 包含标准答案（按字符顺序）但多了其他实义内容 → 按"多写不算对"判错
  if (isSubsequence(answer, raw) && raw.length > answer.length) {
    return { blankId: '', hit: false, matchedBy: '', reason: '包含标准答案但多写了其他内容' };
  }
  return { blankId: '', hit: false, matchedBy: '', reason: '与标准答案不等价' };
}

function judgeExplain(blank: ExplainBlank, transcript: string): BlankJudgment {
  const text = normalizeText(transcript);
  if (!text) return { blankId: '', hit: false, matchedBy: '', reason: '空白或无法辨认' };
  if (blank.points.length !== blank.patterns.length) {
    return { blankId: '', hit: false, matchedBy: '', reason: 'rubric 配置错误：points 与 patterns 数量不一致' };
  }
  const hitPoints: number[] = [];
  const missPoints: number[] = [];
  blank.points.forEach((_, i) => {
    const ok = (blank.patterns[i] ?? []).some((p) => {
      const n = normalizeText(p);
      return n.length > 0 && text.includes(n);
    });
    if (ok) hitPoints.push(i);
    else missPoints.push(i);
  });

  const allHit = missPoints.length === 0;
  if (allHit) return { blankId: '', hit: true, matchedBy: `points[${hitPoints.join(',')}]`, reason: '' };
  if (blank.partialCredit && hitPoints.length > 0) {
    return {
      blankId: '', hit: true,
      matchedBy: `partial[${hitPoints.join(',')}]`,
      reason: `只命中部分要点：缺 ${missPoints.map((i) => blank.points[i]).join('、')}`,
    };
  }
  return {
    blankId: '', hit: false, matchedBy: '',
    reason: `未同时命中全部要点：缺 ${missPoints.map((i) => blank.points[i]).join('、')}`,
  };
}

function judgeCalc(blank: CalcBlank, transcript: string): BlankJudgment {
  const m = String(transcript ?? '').match(/-?\d+(?:\.\d+)?/);
  if (!m) return { blankId: '', hit: false, matchedBy: '', reason: '没有读出数值' };
  const value = Number(m[0]);
  if (!Number.isFinite(value)) return { blankId: '', hit: false, matchedBy: '', reason: '数值非法' };
  const diff = Math.abs(value - blank.answer);
  if (diff <= blank.tolerance + 1e-9) {
    return { blankId: '', hit: true, matchedBy: `calc(${value})`, reason: '' };
  }
  return { blankId: '', hit: false, matchedBy: '', reason: `数值 ${value} 超出容差 ±${blank.tolerance}` };
}

/**
 * 判定一个空。
 * essay 不在这里判（要 AI + 复核），返回 hit=false 并标记 matchedBy='essay:needs-ai'，
 * 让调用方知道"这不是判错，是没判"。
 */
export function judgeBlank(blankId: string, blank: RubricBlank, transcript: string): BlankJudgment {
  let j: BlankJudgment;
  switch (blank.type) {
    case 'fill': j = judgeFill(blank, transcript); break;
    case 'explain': j = judgeExplain(blank, transcript); break;
    case 'calc': j = judgeCalc(blank, transcript); break;
    case 'essay':
      j = { blankId: '', hit: false, matchedBy: 'essay:needs-ai', reason: '论述题需 AI 评分 + 人工复核' };
      break;
  }
  return { ...j, blankId };
}

/** 对整题判定，返回逐空结果与得分 */
export function judgeQuestion(
  rubric: Rubric,
  transcripts: Record<string, string>,
): { judgments: BlankJudgment[]; score: number } {
  const judgments = Object.entries(rubric.blanks).map(([id, blank]) => judgeBlank(id, blank, transcripts[id] ?? ''));
  const hits = judgments.filter((j) => j.hit && j.matchedBy !== 'essay:needs-ai').length;
  return { judgments, score: hits * rubric.blankFullScore };
}

/* ------------------------------------------------------------ 校验与版本 */

export interface RubricIssue {
  blankId: string;
  level: 'error' | 'warning';
  message: string;
}

/**
 * 校验 rubric 完整性。**空标准答案必须报错**——否则整题所有学生都会被判错（或全对）。
 */
export function validateRubric(rubric: Rubric): RubricIssue[] {
  const issues: RubricIssue[] = [];
  if (!rubric.questionId) issues.push({ blankId: '', level: 'error', message: '缺少 questionId' });
  if (!Number.isInteger(rubric.version) || rubric.version < 1) {
    issues.push({ blankId: '', level: 'error', message: 'version 必须是 ≥1 的整数（每次修改必须递增）' });
  }
  if (!(rubric.blankFullScore > 0)) {
    issues.push({ blankId: '', level: 'error', message: 'blankFullScore 必须为正数' });
  }
  const ids = Object.keys(rubric.blanks);
  if (!ids.length) issues.push({ blankId: '', level: 'error', message: '没有任何评分空' });

  for (const [id, blank] of Object.entries(rubric.blanks)) {
    if (blank.type === 'fill') {
      if (!normalizeText(blank.answer)) issues.push({ blankId: id, level: 'error', message: 'fill 缺少标准答案' });
      const dup = (blank.acceptable ?? []).filter((a) => normalizeText(a) === normalizeText(blank.answer));
      if (dup.length) issues.push({ blankId: id, level: 'warning', message: 'acceptable 与答案重复' });
    }
    if (blank.type === 'explain') {
      if (!blank.points.length) issues.push({ blankId: id, level: 'error', message: 'explain 没有要点' });
      if (blank.points.length !== (blank.patterns ?? []).length) {
        issues.push({ blankId: id, level: 'error', message: 'points 与 patterns 数量不一致' });
      }
      (blank.patterns ?? []).forEach((p, i) => {
        if (!p.length) issues.push({ blankId: id, level: 'error', message: `要点 ${i + 1} 没有判定关键词` });
      });
    }
    if (blank.type === 'calc' && !(blank.tolerance >= 0)) {
      issues.push({ blankId: id, level: 'error', message: 'calc 容差不能为负' });
    }
    if (blank.type === 'essay' && !(blank.fullScore > 0)) {
      issues.push({ blankId: id, level: 'error', message: 'essay 缺少满分' });
    }
  }
  return issues;
}

/** 内容哈希：用于审计"这次判分用的是哪版 rubric" */
export function rubricHash(rubric: Rubric): string {
  const payload = JSON.stringify({ q: rubric.questionId, v: rubric.version, b: rubric.blankFullScore, blanks: rubric.blanks });
  let h = 0xcbf29ce484222325n;
  const prime = 0x100000001b3n;
  const mask = 0xffffffffffffffffn;
  for (let i = 0; i < payload.length; i++) {
    h ^= BigInt(payload.charCodeAt(i));
    h = (h * prime) & mask;
  }
  return h.toString(16).padStart(16, '0');
}
