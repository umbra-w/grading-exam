/**
 * 等价表述自动挖掘（Q2）—— 用真实学生作答把 rubric 的 acceptable 表"长出来"。
 *
 * 为什么不能纯靠模型枚举同义词：覆盖率上限约 60%，且模型给的等价项无法解释。
 * 为什么不能直接对答案算 Embedding 聚类：反义词/同类干扰项余弦相似度极高
 * （「免疫防御」vs「免疫自稳」、「正相关」vs「负相关」都 >0.90），直接放行
 * 会突破"误纳 ≤2%"的红线。
 *
 * 可审计的三步（本模块做前两步与硬锁，第三步人工点勾在 UI）：
 *   1. 频次坍缩：430 份单空通常只有 35~60 种独立写法，前 20 种覆盖 >90%
 *   2. 结构化分类：完全一致 / 主体一致+修饰 / 缺要点 / 概念张冠李戴
 *   3. 人工确认：候选先入 stagedCandidates，**未点通过前不参与自动判分**
 *
 * 边界：本模块不做语义判断（那需要模型），只做"可确定的"部分：
 * 归一化、计数、包含关系、反义硬锁。模型的分类结论由调用方传入。
 */

import { normalizeText } from './grading-rubric';

export type CandidateVerdict =
  /** 与标准答案等价 → acceptable[] */
  | 'EXACT_EQUIV'
  /** 主体一致，多出可抽离的词缀 → optionalModifiers[] */
  | 'MODIFIER_WRAPPER'
  /** 概念张冠李戴（反义、换成别的功能） → forbidden[] */
  | 'CONCEPT_CONFUSION'
  /** 漏要点或多写错误事实 → 判错 */
  | 'PARTIAL_OR_EXTRA_ERR'
  /** 无关作答 */
  | 'UNRELATED';

export interface MinedWriting {
  /** 归一化后的写法（去空白/全角/尾部标点） */
  normalized: string;
  /** 出现人数（同一学生重复作答只算一次，由调用方保证） */
  studentCount: number;
  /** 原始写法样例（最多保留 3 条，供人工核对） */
  examples: string[];
  /** 来自哪些卷（可审计溯源，最多保留 5 个） */
  samplePaperKeys: string[];
}

export interface MinedCandidate {
  blankId: string;
  normalizedText: string;
  studentCount: number;
  samplePaperKeys: string[];
  /** 本地硬锁：反义/互斥词冲突（即使模型判等价也不许入库） */
  polarityBlocked: boolean;
  /** 与标准答案的结构关系（可确定部分） */
  relation: 'exact' | 'contains-answer' | 'missing-answer' | 'unrelated';
  /** 建议归类；polarityBlocked 时强制 CONCEPT_CONFUSION */
  suggestedVerdict: CandidateVerdict;
  /** 人工确认状态：默认 staged，未通过不参与判分 */
  reviewState: 'staged' | 'approved' | 'rejected';
  rationale: string;
}

/** 本地反义/互斥硬锁：标准答案有 A 无 B，候选出现 B → 冲突 */
const MUTEX_PAIRS: ReadonlyArray<[RegExp, RegExp, string]> = [
  [/正(相关|反馈|电)?/, /负(相关|反馈|电)?/, '正/负'],
  [/升|高|增|大|快|强|深/, /降|低|减|小|慢|弱|浅/, '升/降'],
  [/促进|激活|兴奋/, /抑制|静息|阻断/, '促进/抑制'],
  [/防御/, /自稳|监视/, '防御/自稳或监视'],
  [/有氧/, /无氧/, '有氧/无氧'],
  [/传入|感受器/, /传出|效应器/, '传入/传出'],
];

/** 标准答案含两者时不冲突（如「神经-体液」同时含神经与体液，不在表里） */
export function hasPolarityConflict(stdAnswer: string, candidate: string): boolean {
  const std = normalizeText(stdAnswer);
  const cand = normalizeText(candidate);
  for (const [a, b] of MUTEX_PAIRS) {
    const stdHasA = a.test(std);
    const stdHasB = b.test(std);
    const candHasA = a.test(cand);
    const candHasB = b.test(cand);
    if (stdHasA && !stdHasB && candHasB) return true;
    if (stdHasB && !stdHasA && candHasA) return true;
  }
  return false;
}

/** 冲突类型的人话说明（进 rationale，老师能看懂为什么标红） */
export function polarityConflictLabel(stdAnswer: string, candidate: string): string | null {
  const std = normalizeText(stdAnswer);
  const cand = normalizeText(candidate);
  for (const [a, b, label] of MUTEX_PAIRS) {
    const stdHasA = a.test(std);
    const stdHasB = b.test(std);
    const candHasA = a.test(cand);
    const candHasB = b.test(cand);
    if ((stdHasA && !stdHasB && candHasB) || (stdHasB && !stdHasA && candHasA)) return label;
  }
  return null;
}

/**
 * 频次坍缩：归一化去重 + 按出现人数降序。
 * 归一化只做"不影响语义"的规整（与 rubric 判定同一套），不做同义替换。
 */
export function collapseWritings(
  answers: readonly { text: string; paperKey: string }[],
  options: { maxExamples?: number; maxPapers?: number } = {},
): MinedWriting[] {
  const maxExamples = options.maxExamples ?? 3;
  const maxPapers = options.maxPapers ?? 5;
  const map = new Map<string, { raw: Set<string>; papers: Set<string> }>();

  for (const a of answers) {
    const norm = normalizeText(a.text ?? '');
    if (!norm || norm === '未作答' || norm === '无法辨认') continue;
    const entry = map.get(norm) ?? { raw: new Set<string>(), papers: new Set<string>() };
    entry.raw.add(String(a.text).trim());
    entry.papers.add(a.paperKey);
    map.set(norm, entry);
  }

  return [...map.entries()]
    .map(([normalized, e]) => ({
      normalized,
      studentCount: e.papers.size,
      examples: [...e.raw].slice(0, maxExamples),
      samplePaperKeys: [...e.papers].slice(0, maxPapers),
    }))
    .sort((a, b) => b.studentCount - a.studentCount || a.normalized.localeCompare(b.normalized));
}

/** 子序列判断：识别"答案被多写内容包裹"（与 grading-rubric 同一口径） */
function isSubsequence(needle: string, hay: string): boolean {
  let i = 0;
  for (const ch of hay) {
    if (i < needle.length && ch === needle[i]) i++;
  }
  return i === needle.length;
}

/** 结构关系：只做包含/子序列判断，不做同义判断 */
export function relationToAnswer(stdAnswer: string, candidate: string): MinedCandidate['relation'] {
  const std = normalizeText(stdAnswer);
  const cand = normalizeText(candidate);
  if (!std || !cand) return 'unrelated';
  if (std === cand) return 'exact';
  // 子序列而非连续包含：学生常把标准答案夹在修饰里（免疫自稳防御、若干只野生型…）
  if (isSubsequence(std, cand)) return 'contains-answer';
  if (isSubsequence(cand, std)) return 'missing-answer';
  return 'unrelated';
}

/**
 * 把一个空的写作池转成候选清单（按覆盖人数降序）。
 *
 * 关键纪律：`polarityBlocked` 的候选**无论模型怎么说都强制 CONCEPT_CONFUSION**，
 * 这是"误纳 ≤2%"的唯一硬保证；其余候选也只是 `staged`，必须人工点通过。
 */
export function mineCandidates(
  blankId: string,
  stdAnswer: string,
  writings: readonly MinedWriting[],
): MinedCandidate[] {
  return writings.map((w) => {
    const relation = relationToAnswer(stdAnswer, w.normalized);
    const label = polarityConflictLabel(stdAnswer, w.normalized);
    const blocked = label !== null;

    let suggested: CandidateVerdict;
    let rationale: string;
    if (blocked) {
      suggested = 'CONCEPT_CONFUSION';
      rationale = `与标准答案存在反义/互斥（${label}），本地硬锁拦截，建议进 forbidden[]`;
    } else if (relation === 'exact') {
      suggested = 'MODIFIER_WRAPPER';
      rationale = '去掉修饰后与标准答案一致，建议把词缀抽进 optionalModifiers[]';
    } else if (relation === 'contains-answer') {
      suggested = 'PARTIAL_OR_EXTRA_ERR';
      rationale = '包含标准答案但多写了其他实义内容，按「多写不算对」应判错';
    } else if (relation === 'missing-answer') {
      suggested = 'PARTIAL_OR_EXTRA_ERR';
      rationale = '只是标准答案的一部分，属于漏要点';
    } else {
      suggested = 'UNRELATED';
      rationale = '与标准答案无字面关系，需模型/人工判断是否是另一种等价表述';
    }

    return {
      blankId,
      normalizedText: w.normalized,
      studentCount: w.studentCount,
      samplePaperKeys: w.samplePaperKeys,
      polarityBlocked: blocked,
      relation,
      suggestedVerdict: suggested,
      reviewState: 'staged',
      rationale,
    };
  });
}

/** 前 N 条候选覆盖的人次占比（用于"点 10 条覆盖 90%"的验收口径） */
export function coverageOf(candidates: readonly { studentCount: number }[], totalStudents: number, topN = 10): number {
  if (totalStudents <= 0) return 0;
  const sorted = [...candidates].sort((a, b) => b.studentCount - a.studentCount).slice(0, topN);
  const covered = sorted.reduce((s, c) => s + c.studentCount, 0);
  return covered / totalStudents;
}

/** 人工确认后的可用等价表（只有 approved 且非 blocked 的） */
export function approvedAcceptable(candidates: readonly MinedCandidate[]): string[] {
  return candidates
    .filter((c) => c.reviewState === 'approved' && !c.polarityBlocked && c.suggestedVerdict === 'EXACT_EQUIV')
    .map((c) => c.normalizedText);
}
