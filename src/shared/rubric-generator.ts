/**
 * rubric 生成与歧义探针（Q5）。
 *
 * 问题：从「试卷 docx + 答案 docx」自动生成评分标准，最危险的不是"抽不到"，
 * 而是**抽到一个看起来完整、其实有歧义的 rubric**——它会让整道题所有学生
 * 按错误口径判分，而且没人发现。
 *
 * 本模块做两件事：
 *   1. 槽位守恒：题干里有几个空，rubric 就必须有几个空（多一个少一个都报错）
 *   2. 五类歧义探针：这些地方机器无法替老师拍板，必须标红让人点一下
 *
 * 为什么不做 docx 解析：mammoth 会静默丢掉 Word 公式（<m:oMath>），解析属于
 * 薄绑定；本模块只吃"已经抽出来的题干文本 + 草稿 rubric"。
 */

import type { Rubric, RubricBlank } from './grading-rubric';
import { normalizeText } from './grading-rubric';

export type AmbiguityKind =
  /** 单空含 ≥2 个关系点：漏一点给 0 还是折半？ */
  | 'MULTI_POINT_PARTIAL_CREDIT'
  /** 答案含并列连词：缺一不可(AND) 还是任答其一(OR)？ */
  | 'CONJUNCTION_AND_OR'
  /** 题干未逐空标分值，当前各空合计与声明总分不符 */
  | 'SCORE_ALLOCATION_UNCERTAIN'
  /** 答案含"合理即可/言之成理"：不能用确定性规则 */
  | 'OPEN_ENDED_PHRASE'
  /** 答案含"前者/后者/减小"但没指明主语（方向题写反的来源） */
  | 'PRONOUN_DIRECTION_VAGUE';

export interface RubricAmbiguity {
  blankId: string;
  kind: AmbiguityKind;
  /** 直接展示给老师的问题 */
  promptForTeacher: string;
  /** 一键选项：点了就改 rubric */
  quickOptions: Array<{ label: string; patch: Record<string, unknown> }>;
}

export interface GeneratedRubricAuditInput {
  rubric: Rubric;
  /** 题干里识别出的空位数量（由 parseBlankSlots 提供） */
  stemSlotCount?: number;
  /** 题干声明的总分（如「（每空 2 分，共 12 分）」中的 12） */
  declaredTotalScore?: number;
}

const OPEN_ENDED = /(合理即可|言之成理|意思相近|意思对即可|其他合理|酌情)/;
const CONJUNCTION = /(和|与|及|、|或)/;
const DIRECTION_WORD = /(前者|后者|升高|降低|增大|减小|变深|变浅|正相关|负相关)/;

/** 单空分值：优先取 rubric.blankScores 覆盖，否则用统一 blankFullScore */
export function blankScoreOf(rubric: Rubric, blankId: string): number {
  return rubric.blankScores?.[blankId] ?? rubric.blankFullScore;
}

/**
 * 从题干文本识别空位。
 *
 * 三类写法都数：`____`（下划线簇）、`（1）`/`(1)` 子问、`①②③` 序号。
 * 刻意不追求"完美切分"——它只用于槽位守恒校验，多算一个会导致报错而不是静默放过。
 */
export function parseBlankSlots(stem: string): number {
  const text = String(stem ?? '');
  const underline = (text.match(/_{2,}|＿{2,}/g) ?? []).length;
  const subQuestions = (text.match(/[（(]\s*\d+\s*[）)]/g) ?? []).length;
  const circled = (text.match(/[①②③④⑤⑥⑦⑧⑨⑩]/g) ?? []).length;
  // 同一空可能既被下划线计数又被子问计数，取最大值而不是相加（避免重复计数）
  return Math.max(underline, subQuestions, circled);
}

/** 校验 rubric 与题干槽位是否守恒，返回人话问题 */
export function checkSlotConservation(rubric: Rubric, stemSlotCount: number): string[] {
  const issues: string[] = [];
  const blankCount = Object.keys(rubric.blanks).length;
  if (stemSlotCount > 0 && blankCount !== stemSlotCount) {
    issues.push(`题干识别到 ${stemSlotCount} 个空，rubric 有 ${blankCount} 个空——数量不一致会让整题判分错位`);
  }
  const sum = Object.entries(rubric.blanks).reduce((s, [id]) => s + blankScoreOf(rubric, id), 0);
  if (rubric.declaredTotalScore !== undefined && Math.abs(sum - rubric.declaredTotalScore) > 1e-6) {
    issues.push(`各空合计 ${sum} 分 ≠ 题干声明总分 ${rubric.declaredTotalScore} 分`);
  }
  return issues;
}

/**
 * 五类歧义探针。返回空数组 = 这份 rubric 可以自动判分。
 */
export function auditGeneratedRubric(input: GeneratedRubricAuditInput): RubricAmbiguity[] {
  const { rubric } = input;
  const out: RubricAmbiguity[] = [];

  for (const [id, blank] of Object.entries(rubric.blanks)) {
    const score = blankScoreOf(rubric, id);

    if (blank.type === 'explain' && blank.points.length >= 2 && !blank.partialCredit) {
      out.push({
        blankId: id,
        kind: 'MULTI_POINT_PARTIAL_CREDIT',
        promptForTeacher: `第 (${id}) 空拆出 ${blank.points.length} 个关系点（${blank.points.join('；')}），只答对部分给分吗？`,
        quickOptions: [
          { label: '全对才给分（0 分）', patch: { partialCredit: false } },
          { label: '按点折算给分', patch: { partialCredit: true } },
        ],
      });
    }

    if (blank.type === 'fill') {
      if (CONJUNCTION.test(blank.answer) && normalizedParts(blank.answer).length >= 2) {
        out.push({
          blankId: id,
          kind: 'CONJUNCTION_AND_OR',
          promptForTeacher: `标准答案「${blank.answer}」含并列连词，学生只写其中一半算对吗？`,
          quickOptions: [
            { label: '必须写全（AND）', patch: { partialCredit: false } },
            { label: '任写其一即算对（OR）', patch: { acceptable: normalizedParts(blank.answer) } },
          ],
        });
      }
      if (OPEN_ENDED.test(blank.answer)) {
        out.push({
          blankId: id,
          kind: 'OPEN_ENDED_PHRASE',
          promptForTeacher: `第 (${id}) 空含开放表述「${blank.answer}」，确定性规则判不了，建议改成 AI 要点评分 + 复核。`,
          quickOptions: [{ label: '转为开放简答（essay）', patch: { type: 'essay', points: [blank.answer], fullScore: score } }],
        });
      }
      if (DIRECTION_WORD.test(blank.answer) && blank.answer.length <= 6) {
        out.push({
          blankId: id,
          kind: 'PRONOUN_DIRECTION_VAGUE',
          promptForTeacher: `第 (${id}) 空答案是「${blank.answer}」，方向词没有主语——确认比较对象是谁（写反方向是本次实测的已知坑）。`,
          quickOptions: [],
        });
      }
    }
  }

  const sum = Object.entries(rubric.blanks).reduce((s, [id]) => s + blankScoreOf(rubric, id), 0);
  if (input.declaredTotalScore !== undefined && Math.abs(sum - input.declaredTotalScore) > 1e-6) {
    out.push({
      blankId: '*',
      kind: 'SCORE_ALLOCATION_UNCERTAIN',
      promptForTeacher: `原文未逐空标明分值（当前各空合计 ${sum} 分 vs 题干满分 ${input.declaredTotalScore} 分），请核对各空分值。`,
      quickOptions: [],
    });
  }

  return out;
}

function normalizedParts(answer: string): string[] {
  return normalizeText(answer)
    .split(/(?:和|与|及|、|或)/)
    .map((s) => s.trim())
    .filter(Boolean);
}

/** 把一键选项应用到 rubric 上（返回新对象，不改入参） */
export function applyAmbiguityPatch(
  rubric: Rubric,
  blankId: string,
  patch: Record<string, unknown>,
): Rubric {
  if (blankId === '*') {
    return { ...rubric, blankScores: { ...(rubric.blankScores ?? {}), ...(patch as Record<string, number>) } };
  }
  const blank = rubric.blanks[blankId];
  if (!blank) return rubric;
  return {
    ...rubric,
    // 版本必须递增：改了标准答案就要换版本，否则审计记录会指向旧口径
    version: rubric.version + 1,
    blanks: { ...rubric.blanks, [blankId]: { ...blank, ...patch } as RubricBlank },
  };
}
