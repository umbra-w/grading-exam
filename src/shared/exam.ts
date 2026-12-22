/**
 * 阅卷任务（考试档案）—— 纯逻辑层：校验、评分、人工改分、排名、答卷导入。
 *
 * 为什么单独成模块而不是写进面板：
 *   本项目的唯一本地验证手段是 vitest（本机 Electron 长期不稳，见 BLOCKERS B3）。
 *   阅卷的核心口径——"多选题选对不全给几分"、"未作答与做错分开"、
 *   "人工改分不能被重算覆盖"——必须能被不依赖界面的单测钉死；
 *   面板只负责把这里的返回值画出来。
 *
 * ── 三条口径 ────────────────────────────────────────────────────────
 * 1. 客观题（选择/判断/填空）走本地比对，零网络零 token（SPEC F3.2/F3.6）。
 * 2. 主观题没有 AI 分也没有人工分时是「待评」，不是 0 分：score=0 只是占位，
 *    同时置 pending=true 与 reviewRequested=true，导出与界面都要能看出来。
 * 3. 人工改分 append-only 留痕，且重算（改参考答案后重跑）不得覆盖人工结论。
 */

import { compareObjective, normalizeAnswer, toDetailFields } from './objective';
import type {
  AnswerSheet,
  ExamArchive,
  ExamDefinition,
  ExamQuestion,
  ExamSummary,
  GradeResult,
  GradingDetail,
  QuestionType,
  ScoreAdjustment,
  StudentResult,
} from './types';

/* ------------------------------------------------------------ 基础工具 */

export function roundScore(n: number): number {
  return Math.round((n + Number.EPSILON) * 100) / 100;
}

function clamp(n: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, n));
}

export function sumQuestionFullScore(questions: readonly ExamQuestion[]): number {
  return roundScore(questions.reduce((s, q) => s + (Number.isFinite(q.fullScore) ? q.fullScore : 0), 0));
}

/** 生成安全的导出文件名片段（Windows 非法字符替换为下划线，去尾部点/空格） */
export function safeFileName(name: string): string {
  const cleaned = String(name ?? '')
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, '_')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/[. ]+$/g, '');
  return (cleaned || '未命名试卷').slice(0, 80);
}

/* ------------------------------------------------------------ 试卷校验 */

export interface ExamValidation {
  errors: string[];
  warnings: string[];
}

const VALID_TYPES: ReadonlySet<QuestionType> = new Set<QuestionType>([
  'choice',
  'judge',
  'fill',
  'short',
  'calc',
  'essay',
]);

export function isObjectiveType(t: QuestionType): boolean {
  return t === 'choice' || t === 'judge' || t === 'fill';
}

/** 校验试卷定义。errors 阻止保存；warnings 只提示（如客观题缺参考答案） */
export function validateExam(exam: ExamDefinition): ExamValidation {
  const errors: string[] = [];
  const warnings: string[] = [];

  if (!exam || typeof exam !== 'object') {
    return { errors: ['试卷定义不是有效对象'], warnings: [] };
  }
  if (!String(exam.id ?? '').trim()) errors.push('缺少试卷 id');
  if (!String(exam.title ?? '').trim()) errors.push('缺少试卷名称');
  if (!Array.isArray(exam.questions) || exam.questions.length === 0) {
    errors.push('试卷至少需要一道题（评分单元）');
    return { errors, warnings };
  }

  const seen = new Set<string>();
  const perQuestion: string[] = [];
  exam.questions.forEach((q, i) => {
    const where = `第 ${i + 1} 个评分单元${q?.questionId ? `（${q.questionId}）` : ''}`;
    if (!q || typeof q !== 'object') {
      errors.push(`${where}不是有效对象`);
      return;
    }
    const qid = String(q.questionId ?? '').trim();
    if (!qid) errors.push(`${where}缺少题号 id`);
    else if (seen.has(qid)) errors.push(`${where}题号重复：${qid}`);
    else seen.add(qid);

    if (!VALID_TYPES.has(q.type)) errors.push(`${where}题型未知：${String(q.type)}`);
    if (!Number.isFinite(q.fullScore) || q.fullScore <= 0) {
      errors.push(`${where}满分必须为正数（当前 ${String(q.fullScore)}）`);
    }
    if (!Number.isInteger(q.index) || q.index < 1) {
      perQuestion.push(`${where}的 index 不是正整数（当前 ${String(q.index)}）`);
    }
    if (q.partialScore !== undefined) {
      if (!Number.isFinite(q.partialScore) || q.partialScore < 0) {
        errors.push(`${where}部分得分不能为负`);
      } else if (Number.isFinite(q.fullScore) && q.partialScore > q.fullScore) {
        errors.push(`${where}部分得分（${q.partialScore}）不能超过满分（${q.fullScore}）`);
      }
    }
    if (isObjectiveType(q.type) && !String(q.referenceAnswer ?? '').trim()) {
      warnings.push(`${where}未填写参考答案，该单元无法本地判分，将标记为需人工处理`);
    }
  });
  errors.push(...perQuestion);

  const sum = sumQuestionFullScore(exam.questions);
  if (Number.isFinite(exam.fullScore) && exam.fullScore > 0 && Math.abs(sum - exam.fullScore) > 1e-6) {
    errors.push(`试卷总分 ${exam.fullScore} 与各评分单元满分之和 ${sum} 不一致`);
  }
  if (!(exam.fullScore > 0)) errors.push('试卷总分必须为正数');

  return { errors, warnings };
}

/** 保存前对整份档案的形状校验（主进程侧兜底，防止坏数据落盘） */
export function validateArchive(archive: ExamArchive): string[] {
  const errors: string[] = [];
  if (!archive || typeof archive !== 'object') return ['档案不是有效对象'];
  if (archive.version !== 1) errors.push(`不支持的档案版本：${String(archive.version)}`);
  const v = validateExam(archive.exam);
  errors.push(...v.errors);
  if (!Array.isArray(archive.sheets)) errors.push('sheets 必须是数组');
  if (!Array.isArray(archive.results)) errors.push('results 必须是数组');

  if (Array.isArray(archive.sheets)) {
    const seen = new Set<string>();
    archive.sheets.forEach((s, i) => {
      if (!s || typeof s !== 'object') {
        errors.push(`第 ${i + 1} 份答卷不是对象`);
        return;
      }
      if (!String(s.id ?? '').trim()) errors.push(`第 ${i + 1} 份答卷缺少 id`);
      else if (seen.has(s.id)) errors.push(`答卷 id 重复：${s.id}`);
      else seen.add(s.id);
      if (s.examId !== archive.exam?.id) {
        errors.push(`第 ${i + 1} 份答卷归属的试卷（${String(s.examId)}）与档案不一致`);
      }
      if (!s.answers || typeof s.answers !== 'object') errors.push(`第 ${i + 1} 份答卷缺少 answers`);
    });
  }
  if (Array.isArray(archive.results)) {
    const seen = new Set<string>();
    archive.results.forEach((r, i) => {
      if (!r || typeof r !== 'object') {
        errors.push(`第 ${i + 1} 条成绩不是对象`);
        return;
      }
      if (!String(r.submissionId ?? '').trim()) errors.push(`第 ${i + 1} 条成绩缺少 submissionId`);
      else if (seen.has(r.submissionId)) errors.push(`成绩 submissionId 重复：${r.submissionId}`);
      else seen.add(r.submissionId);
      if (!Number.isFinite(r.total) || !Number.isFinite(r.fullTotal)) {
        errors.push(`第 ${i + 1} 条成绩的总分/满分不是数字`);
      }
      if (!Array.isArray(r.details)) errors.push(`第 ${i + 1} 条成绩缺少逐题明细`);
    });
  }
  return errors;
}

export function toExamSummary(archive: ExamArchive): ExamSummary {
  const pendingCount = archive.results.reduce(
    (n, r) => n + (r.details ?? []).filter((d) => d.pending).length,
    0,
  );
  return {
    id: archive.exam.id,
    title: archive.exam.title,
    subject: archive.exam.subject,
    questionCount: archive.exam.questions.length,
    fullScore: archive.exam.fullScore,
    sheetCount: archive.sheets.length,
    resultCount: archive.results.length,
    pendingCount,
    updatedAt: archive.updatedAt,
  };
}

/* ------------------------------------------------------- 客观题本地判分 */

export interface ChoiceParse {
  letters: string[];
  blank: boolean;
  invalid: boolean;
}

/**
 * 解析选择题作答：接受 "AC"、"A,C"、"A、C"、"ac"、全角字母/逗号等；
 * 去掉分隔符与括号后若仍有非字母字符 → invalid（不猜）。
 */
export function parseChoiceAnswer(raw: string): ChoiceParse {
  const s = normalizeAnswer(String(raw ?? ''), { ignoreCase: true, ignoreSpace: true, unifyPunct: true });
  const cleaned = s
    .replace(/[\s,，、;；/\\|()（）\[\]【】.。_\-]/g, '')
    .toUpperCase();
  if (!cleaned) return { letters: [], blank: true, invalid: false };
  if (!/^[A-Z]+$/.test(cleaned)) return { letters: [], blank: false, invalid: true };
  return { letters: [...new Set(cleaned.split(''))].sort(), blank: false, invalid: false };
}

/** 一道评分单元（客观题）的判分结果；主观题返回 null */
export interface ItemScore {
  score: number;
  comment: string;
  hitPoints: string[];
  missedPoints: string[];
  confidence: number;
  reviewRequested: boolean;
  local: boolean;
  pending?: boolean;
}

function ungradeable(reason: string): ItemScore {
  return {
    score: 0,
    comment: reason,
    hitPoints: [],
    missedPoints: [],
    confidence: 0,
    reviewRequested: true,
    local: true,
  };
}

/**
 * 给一道客观题（选择/判断/填空）判分。
 *
 * 规则：
 * - 选择题若配置了 partialScore（多选）：全对得满分；所选是标准答案的非空真子集
 *   得 partialScore；含任一错误选项得 0；未作答得 0（blank，不算错，不入复核）。
 * - 单选 / 判断 / 填空：复用 shared/objective.ts 的归一化比对（全角、大小写、
 *   空白、不可见字符、备选答案）。
 * - 标准答案为空或格式非法 → 不猜，记 0 并强制复核。
 */
export function gradeObjectiveQuestion(q: ExamQuestion, studentRaw: string): ItemScore | null {
  if (!isObjectiveType(q.type)) return null;
  const full = q.fullScore;
  const ref = String(q.referenceAnswer ?? '').trim();
  if (!ref) return ungradeable('未配置参考答案，无法本地判分');

  if (q.type === 'choice' && q.partialScore !== undefined && q.partialScore > 0) {
    const exp = parseChoiceAnswer(ref);
    if (exp.invalid || exp.blank) return ungradeable(`参考答案格式无法识别：「${ref}」`);
    const st = parseChoiceAnswer(studentRaw);
    if (st.blank) {
      return {
        score: 0,
        comment: '学生未作答',
        hitPoints: [],
        missedPoints: ['未作答'],
        confidence: 1,
        reviewRequested: false,
        local: true,
      };
    }
    if (st.invalid) {
      return {
        score: 0,
        comment: `学生答案「${String(studentRaw).trim().slice(0, 20)}」含无法识别的字符，需人工确认`,
        hitPoints: [],
        missedPoints: [],
        confidence: 0.5,
        reviewRequested: true,
        local: true,
      };
    }
    const expectedText = exp.letters.join('');
    const studentText = st.letters.join('');
    if (studentText === expectedText) {
      return {
        score: full,
        comment: `全部选对（${studentText}）`,
        hitPoints: [`选出全部正确选项 ${expectedText}`],
        missedPoints: [],
        confidence: 1,
        reviewRequested: false,
        local: true,
      };
    }
    const subset = st.letters.every((l) => exp.letters.includes(l));
    if (subset) {
      const partial = clamp(q.partialScore, 0, full);
      return {
        score: roundScore(partial),
        comment: `选对但不全（${studentText}，标准答案 ${expectedText}），得 ${partial} 分`,
        hitPoints: [`选对但不全（${studentText}）`],
        missedPoints: [`漏选 ${exp.letters.filter((l) => !st.letters.includes(l)).join('')}`],
        confidence: 1,
        reviewRequested: false,
        local: true,
      };
    }
    return {
      score: 0,
      comment: `有错选（${studentText}，标准答案 ${expectedText}）`,
      hitPoints: [],
      missedPoints: [`有错选（${studentText}）`],
      confidence: 1,
      reviewRequested: false,
      local: true,
    };
  }

  const cmp = compareObjective(studentRaw, ref, { acceptable: q.acceptableAnswers ?? [] });
  const f = toDetailFields(cmp);
  return {
    score: roundScore((f.score * full) || 0),
    comment: f.comment,
    hitPoints: f.hitPoints,
    missedPoints: f.missedPoints,
    confidence: f.confidence,
    reviewRequested: f.reviewRequested,
    local: true,
  };
}

/* ------------------------------------------------------- 整卷判分与汇总 */

export interface GradeSheetOutcome {
  result: StudentResult;
  /** 待人工评分的主观题 id */
  pending: string[];
  /** 建议复核的题 id（含待评） */
  review: string[];
}

export interface GradeSheetOptions {
  aiGrades?: ReadonlyMap<string, GradeResult>;
  /**
   * 已有结果：其中**人工改过或人工确认过**（adjustments 非空）的明细会被保留，
   * 防止老师改完分后重跑批量评分把人工结论冲掉。
   */
  existing?: StudentResult;
  now?: number;
}

function finalizeResult(
  exam: ExamDefinition,
  base: { submissionId: string; name: string; examNo: string; gradedAt: number },
  details: GradingDetail[],
): StudentResult {
  const total = roundScore(details.reduce((s, d) => s + (Number.isFinite(d.score) ? d.score : 0), 0));
  const fullTotal = roundScore(details.reduce((s, d) => s + d.fullScore, 0));
  const pending = details.filter((d) => d.pending).length;
  const review = details.filter((d) => d.reviewRequested).length;
  const parts: string[] = [];
  if (pending > 0) parts.push(`${pending} 题待评`);
  if (review > 0) parts.push(`${review} 题需复核`);
  return {
    ...base,
    details,
    total,
    fullTotal: fullTotal > 0 ? fullTotal : exam.fullScore,
    comment: parts.join('，'),
    gradedAt: base.gradedAt,
  };
}

/**
 * 给一份答卷判分（纯函数）。
 *
 * 逐个评分单元：
 * - 已有人工调整的明细原样保留（口径 3）。
 * - 客观题本地判分（零网络）。
 * - 主观题有 AI 分则用 AI 分（夹取到 [0, 满分]）；否则记为「待评」。
 */
export function gradeExamSheet(
  sheet: AnswerSheet,
  exam: ExamDefinition,
  opts: GradeSheetOptions = {},
): GradeSheetOutcome {
  const now = opts.now ?? Date.now();
  const existingById = new Map((opts.existing?.details ?? []).map((d) => [d.questionId, d]));
  const ordered = [...exam.questions].sort((a, b) => a.index - b.index);
  const details: GradingDetail[] = [];

  for (const q of ordered) {
    const base = { questionId: q.questionId, index: q.index, type: q.type, fullScore: q.fullScore };
    const prev = existingById.get(q.questionId);
    if (prev && (prev.adjustments?.length ?? 0) > 0) {
      details.push({ ...prev, ...base });
      continue;
    }

    const studentText = sheet.answers[q.questionId] ?? '';
    const obj = gradeObjectiveQuestion(q, studentText);
    if (obj) {
      details.push({ ...base, ...obj });
      continue;
    }

    // 主观题
    const ai = opts.aiGrades?.get(q.questionId);
    if (ai && !ai.ungradable) {
      const confidence = Number.isFinite(ai.confidence) ? clamp(ai.confidence, 0, 1) : 0;
      const reviewRequested = Boolean(ai.reviewRequested) || confidence < 0.75;
      details.push({
        ...base,
        score: roundScore(clamp(Number.isFinite(ai.score) ? ai.score : 0, 0, q.fullScore)),
        comment: ai.comment || 'AI 评分',
        hitPoints: ai.hitPoints ?? [],
        missedPoints: ai.missedPoints ?? [],
        local: false,
        confidence,
        reviewRequested,
      });
    } else {
      details.push({
        ...base,
        score: 0,
        comment: '未评分：主观题需人工评分（或配置 AI 后重试）',
        hitPoints: [],
        missedPoints: [],
        local: false,
        confidence: 0,
        reviewRequested: true,
        pending: true,
      });
    }
  }

  const result = finalizeResult(
    exam,
    { submissionId: sheet.id, name: sheet.name, examNo: sheet.examNo, gradedAt: now },
    details,
  );
  return {
    result,
    pending: details.filter((d) => d.pending).map((d) => d.questionId),
    review: details.filter((d) => d.reviewRequested).map((d) => d.questionId),
  };
}

/* ------------------------------------------------------- 人工改分 / 确认 */

export type ManualOutcome =
  | { ok: true; result: StudentResult; detail: GradingDetail }
  | { ok: false; error: string };

function replaceDetail(
  exam: ExamDefinition,
  result: StudentResult,
  nextDetail: GradingDetail,
): StudentResult {
  const details = result.details.map((d) =>
    d.questionId === nextDetail.questionId ? nextDetail : d,
  );
  return finalizeResult(
    exam,
    {
      submissionId: result.submissionId,
      name: result.name,
      examNo: result.examNo,
      gradedAt: Date.now(),
    },
    details,
  );
}

/** 人工给分（覆盖自动分/待评），留痕到 adjustments；超出 [0, 满分] 拒绝 */
export function applyManualScore(
  result: StudentResult,
  exam: ExamDefinition,
  questionId: string,
  score: number,
  opts: { note?: string; by?: string; now?: number } = {},
): ManualOutcome {
  const q = exam.questions.find((x) => x.questionId === questionId);
  const d = result.details.find((x) => x.questionId === questionId);
  if (!q || !d) return { ok: false, error: `找不到题号 ${questionId}` };
  if (typeof score !== 'number' || !Number.isFinite(score)) {
    return { ok: false, error: '分数必须是数字' };
  }
  if (score < 0 || score > q.fullScore + 1e-9) {
    return { ok: false, error: `分数必须在 0 ~ ${q.fullScore} 之间（收到 ${score}）` };
  }
  const to = roundScore(clamp(score, 0, q.fullScore));
  const note = String(opts.note ?? '').trim();
  const rec: ScoreAdjustment = {
    at: opts.now ?? Date.now(),
    from: d.score,
    to,
    note,
    ...(opts.by ? { by: opts.by } : {}),
  };
  const adjustments = [...(d.adjustments ?? []), rec];
  const next: GradingDetail = {
    ...d,
    score: to,
    comment: note ? `人工评分：${note}` : '人工评分',
    hitPoints: [],
    missedPoints: to <= 0 ? ['人工判定 0 分'] : [],
    confidence: 1,
    reviewRequested: false,
    pending: false,
    local: false,
    originalScore: d.originalScore ?? d.score,
    adjustments,
  };
  return { ok: true, result: replaceDetail(exam, result, next), detail: next };
}

/** 人工确认某题分数无误（不改分，只清复核标记）；待评题不能直接确认 */
export function confirmDetail(
  result: StudentResult,
  exam: ExamDefinition,
  questionId: string,
  opts: { note?: string; by?: string; now?: number } = {},
): ManualOutcome {
  const q = exam.questions.find((x) => x.questionId === questionId);
  const d = result.details.find((x) => x.questionId === questionId);
  if (!q || !d) return { ok: false, error: `找不到题号 ${questionId}` };
  if (d.pending) return { ok: false, error: '该题尚未评分，请先给分再确认' };
  const note = String(opts.note ?? '').trim() || '人工确认分数无误';
  const rec: ScoreAdjustment = {
    at: opts.now ?? Date.now(),
    from: d.score,
    to: d.score,
    note,
    ...(opts.by ? { by: opts.by } : {}),
  };
  const next: GradingDetail = {
    ...d,
    confidence: Math.max(d.confidence, 0.75),
    reviewRequested: false,
    adjustments: [...(d.adjustments ?? []), rec],
  };
  return { ok: true, result: replaceDetail(exam, result, next), detail: next };
}

/* ------------------------------------------------------------ 排名 */

export interface RankedResult {
  /** 名次：同分同名次，下一名跳跃（1,2,2,4） */
  rank: number;
  result: StudentResult;
}

/** 按总分降序排名（同分同名次；同分按考号、姓名稳定排序） */
export function rankResults(results: readonly StudentResult[]): RankedResult[] {
  const sorted = [...results].sort((a, b) => {
    if (Math.abs(b.total - a.total) > 1e-9) return b.total - a.total;
    const byNo = String(a.examNo).localeCompare(String(b.examNo), 'zh-CN', { numeric: true });
    if (byNo !== 0) return byNo;
    return String(a.name).localeCompare(String(b.name), 'zh-CN');
  });
  const out: RankedResult[] = [];
  let prevTotal: number | null = null;
  let prevRank = 0;
  sorted.forEach((r, i) => {
    if (prevTotal !== null && Math.abs(r.total - prevTotal) <= 1e-9) {
      out.push({ rank: prevRank, result: r });
    } else {
      prevRank = i + 1;
      prevTotal = r.total;
      out.push({ rank: prevRank, result: r });
    }
  });
  return out;
}

/* ------------------------------------------------------- 答卷 CSV 导入 */

/** 解析一行 CSV（支持双引号包裹与 "" 转义；不处理跨行字段） */
export function parseCsvLine(line: string): string[] {
  const cells: string[] = [];
  let cur = '';
  let quoted = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i]!;
    if (quoted) {
      if (ch === '"') {
        if (line[i + 1] === '"') {
          cur += '"';
          i++;
        } else {
          quoted = false;
        }
      } else {
        cur += ch;
      }
    } else if (ch === '"') {
      quoted = true;
    } else if (ch === ',' || ch === '\t') {
      cells.push(cur);
      cur = '';
    } else {
      cur += ch;
    }
  }
  cells.push(cur);
  return cells.map((c) => c.trim());
}

export function csvCell(s: string): string {
  return /[",\n\r\t]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

export interface SheetImportOutcome {
  sheets: AnswerSheet[];
  errors: string[];
  warnings: string[];
}

/**
 * 把粘贴的答卷表格解析成 AnswerSheet[]。
 *
 * 格式（首行表头）：
 *   姓名,考号,1,2,...,17-1,...
 *   张三,001,B,D,...,叶绿体类囊体薄膜,...
 * 表头里的题目列必须与试卷的 questionId（或显示题号 label）对应；
 * 无法识别的列只警告不猜。重复考号、缺姓名/考号按行报错。
 */
export function parseAnswerSheetCsv(
  text: string,
  exam: ExamDefinition,
  opts: { now?: number; idPrefix?: string } = {},
): SheetImportOutcome {
  const errors: string[] = [];
  const warnings: string[] = [];
  const sheets: AnswerSheet[] = [];
  const now = opts.now ?? Date.now();
  const lines = String(text ?? '').replace(/^\ufeff/, '').split(/\r?\n/);

  const headerIdx = lines.findIndex((l) => l.trim() !== '');
  if (headerIdx < 0) {
    return { sheets, errors: ['没有可解析的内容'], warnings };
  }
  const header = parseCsvLine(lines[headerIdx]!);
  const nameCol = header.findIndex((h) => h === '姓名' || h.includes('姓名'));
  const examNoCol = header.findIndex((h) => h === '考号' || h === '准考证号' || h.includes('考号'));
  if (nameCol < 0 || examNoCol < 0) {
    return {
      sheets,
      errors: [`第 ${headerIdx + 1} 行必须是表头，且包含「姓名」与「考号」两列`],
      warnings,
    };
  }

  // 题目列映射：questionId 精确优先，其次 label
  const colToQid = new Map<number, string>();
  const byId = new Map(exam.questions.map((q) => [q.questionId, q]));
  const byLabel = new Map(
    exam.questions.filter((q) => q.label).map((q) => [String(q.label), q.questionId]),
  );
  for (let c = 0; c < header.length; c++) {
    if (c === nameCol || c === examNoCol) continue;
    const h = header[c]!;
    if (!h) continue;
    const qid = byId.has(h) ? h : byLabel.get(h);
    if (qid) colToQid.set(c, qid);
    else warnings.push(`表头第 ${c + 1} 列「${h}」不是本试卷的题号，已忽略`);
  }
  if (colToQid.size === 0) {
    errors.push('表头里没有任何与试卷题号对应的列，无法导入答案');
    return { sheets, errors, warnings };
  }

  const seenNo = new Map<string, number>();
  const prefix = opts.idPrefix ?? 'S';
  let n = 0;
  for (let li = headerIdx + 1; li < lines.length; li++) {
    const raw = lines[li]!;
    if (raw.trim() === '') continue;
    const lineNo = li + 1;
    const cells = parseCsvLine(raw);
    const name = (cells[nameCol] ?? '').trim();
    const examNo = (cells[examNoCol] ?? '').trim();
    if (!name) {
      errors.push(`第 ${lineNo} 行：缺少姓名`);
      continue;
    }
    if (!examNo) {
      errors.push(`第 ${lineNo} 行（${name}）：缺少考号`);
      continue;
    }
    const dup = seenNo.get(examNo);
    if (dup !== undefined) {
      errors.push(`第 ${lineNo} 行：考号 ${examNo} 与第 ${dup} 行重复`);
      continue;
    }
    seenNo.set(examNo, lineNo);

    const answers: Record<string, string> = {};
    for (const [c, qid] of colToQid) {
      const v = (cells[c] ?? '').trim();
      if (v !== '') answers[qid] = v;
    }
    if (Object.keys(answers).length === 0) {
      warnings.push(`第 ${lineNo} 行（${name}）：没有任何作答内容`);
    }
    n++;
    sheets.push({
      id: `${prefix}-${now}-${n}`,
      examId: exam.id,
      name,
      examNo,
      answers,
      source: 'paste',
      importedAt: now,
      updatedAt: now,
    });
  }
  if (sheets.length === 0 && errors.length === 0) {
    errors.push('表头之后没有任何数据行');
  }
  return { sheets, errors, warnings };
}

/** 生成可照抄的答卷导入示例（表头 + 1 行示例作答） */
export function formatAnswerSheetExample(exam: ExamDefinition): string {
  const ids = exam.questions.map((q) => q.questionId);
  const header = ['姓名', '考号', ...ids].map(csvCell).join(',');
  const cells = exam.questions.map((q) => {
    if (q.type === 'choice') return q.referenceAnswer ?? '';
    if (q.type === 'fill') return q.referenceAnswer ?? '';
    return '（在此填写学生答案）';
  });
  const row = ['示例学生', '2024001', ...cells].map(csvCell).join(',');
  return `${header}\n${row}`;
}

/** 创建一份空答卷（手工添加） */
export function createEmptySheet(
  exam: ExamDefinition,
  input: { name: string; examNo: string; answers?: Record<string, string> },
  now = Date.now(),
): AnswerSheet {
  return {
    id: `S-${now}-${Math.random().toString(36).slice(2, 8)}`,
    examId: exam.id,
    name: input.name.trim(),
    examNo: input.examNo.trim(),
    answers: input.answers ?? {},
    source: 'manual',
    importedAt: now,
    updatedAt: now,
  };
}

/** 题目按大题分组的视图（纯函数，界面与校验共用） */
export function groupQuestions(
  questions: readonly ExamQuestion[],
): Array<{ key: string; section: string; items: ExamQuestion[] }> {
  const map = new Map<string, { key: string; section: string; items: ExamQuestion[] }>();
  for (const q of [...questions].sort((a, b) => a.index - b.index)) {
    const key = q.parent ?? q.questionId;
    const section = q.section ?? '未分组';
    if (!map.has(key)) map.set(key, { key, section, items: [] });
    map.get(key)!.items.push(q);
  }
  return [...map.values()];
}
