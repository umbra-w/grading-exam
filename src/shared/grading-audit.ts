/**
 * 评分审计记录 —— 每条自动评分都必须能回答"当时凭什么给这个分"。
 *
 * 这不是日志，是**证据**。老师申诉、平台对账、模型回归都要靠它：
 *  - 用了哪版 rubric / 提示词 / 模型（都变过，必须钉死）
 *  - 转写出来的答案原文（识别错了要能看见，而不是只看到一个分数）
 *  - 逐空判定与依据（为什么算对/算错）
 *  - 模型分、规则分、最终分（三者不同时必须能解释）
 *  - 人工是否改过、改成多少、谁改的
 *  - 填进平台的值与平台回读值（防止"填了但平台没收到"）
 *
 * 记录只读写本地文件（JSONL），不出网；与 SPEC 的"数据落本机"一致。
 */

import type { BlankJudgment } from './grading-rubric';

export interface GradeAuditRecord {
  /** 记录 id：建议 `题目|答卷guid|时间` 生成，稳定可查 */
  id: string;
  questionId: string;
  /** 答卷在平台上的稳定标识（如试题ID/guid），用于与回评页对账 */
  paperKey: string;
  /** rubric 版本与内容哈希 */
  rubricVersion: number;
  rubricHash: string;
  /** 提示词版本（prompts.ts 的 PROMPT_VERSION） */
  promptVersion: string;
  /** 模型标识，如 `deepseek-flash` / `qwen3-vl-30b-a3b-instruct` */
  model: string;
  /** 采样参数（温度、thinking 开关等），用于复现 */
  modelParams?: Record<string, unknown>;
  /** 答卷图内容哈希（sha256 或本地文件 hash），防止图片错位 */
  imageHash: string;
  /** 逐空保真转写（识别原文） */
  transcripts: Record<string, string>;
  /** 逐空判定 */
  judgments: BlankJudgment[];
  /** 模型直接给的总分（可能为空） */
  modelScore: number | null;
  /** 按 rubric 规则重算的分数 */
  ruleScore: number;
  /** 最终采用的分数（人工改过则为人工值） */
  finalScore: number;
  /** 当时校准档位 */
  mode: 'auto-prefill' | 'prefill-confirm' | 'assist-only' | 'uncalibrated';
  /** 当时使用的阈值（阈值会变，必须记录） */
  thresholds?: Record<string, number>;
  /** 人工修正（不改则 null） */
  humanOverride: { score: number; reason: string; operator: string; at: string } | null;
  /** 填进平台的值；未填则 null */
  submittedValue: number | null;
  /** 平台回读值；未回读则 null。与 submittedValue 不等即"填分未生效" */
  readbackValue: number | null;
  /** 时间戳 ISO */
  createdAt: string;
  /** 处理耗时（毫秒），用于成本/性能统计 */
  elapsedMs?: number;
}

export interface AuditIssue {
  field: string;
  level: 'error' | 'warning';
  message: string;
}

/** 校验一条审计记录是否自洽。error 级问题说明这条记录不可作为证据。 */
export function validateAuditRecord(r: GradeAuditRecord): AuditIssue[] {
  const issues: AuditIssue[] = [];
  const need = (v: unknown, f: string) => {
    if (v === undefined || v === null || v === '') issues.push({ field: f, level: 'error', message: `缺少 ${f}` });
  };
  need(r.id, 'id');
  need(r.questionId, 'questionId');
  need(r.paperKey, 'paperKey');
  need(r.rubricHash, 'rubricHash');
  need(r.promptVersion, 'promptVersion');
  need(r.model, 'model');
  need(r.imageHash, 'imageHash');
  need(r.createdAt, 'createdAt');

  if (!Number.isInteger(r.rubricVersion) || r.rubricVersion < 1) {
    issues.push({ field: 'rubricVersion', level: 'error', message: 'rubricVersion 必须是 ≥1 的整数' });
  }
  if (!Number.isFinite(r.ruleScore) || r.ruleScore < 0) {
    issues.push({ field: 'ruleScore', level: 'error', message: 'ruleScore 非法' });
  }
  if (!Number.isFinite(r.finalScore) || r.finalScore < 0) {
    issues.push({ field: 'finalScore', level: 'error', message: 'finalScore 非法' });
  }
  if (r.modelScore !== null && (!Number.isFinite(r.modelScore) || r.modelScore < 0)) {
    issues.push({ field: 'modelScore', level: 'error', message: 'modelScore 非法' });
  }
  if (!r.judgments.length) {
    issues.push({ field: 'judgments', level: 'error', message: '没有任何逐空判定' });
  }
  for (const j of r.judgments) {
    if (!(j.blankId in r.transcripts)) {
      issues.push({ field: `judgments.${j.blankId}`, level: 'error', message: '判定对应的空没有转写记录' });
    }
    if (j.hit && !j.matchedBy) {
      issues.push({ field: `judgments.${j.blankId}`, level: 'error', message: '判对但没有命中依据（不可追溯）' });
    }
  }
  // 人工修正必须写理由，否则无法解释"为什么和模型不一样"
  if (r.humanOverride) {
    if (!r.humanOverride.reason) issues.push({ field: 'humanOverride.reason', level: 'error', message: '人工改分没有写理由' });
    if (r.humanOverride.score !== r.finalScore) {
      issues.push({ field: 'finalScore', level: 'warning', message: 'finalScore 与人工修正值不一致' });
    }
  }
  // 提交了就必须有回读；回读不等要显式报错（这是"填了但平台没收到"的信号）
  if (r.submittedValue !== null && r.readbackValue === null) {
    issues.push({ field: 'readbackValue', level: 'warning', message: '已提交但未回读，无法确认平台是否收到' });
  }
  if (r.submittedValue !== null && r.readbackValue !== null && r.submittedValue !== r.readbackValue) {
    issues.push({ field: 'readbackValue', level: 'error', message: '回读值与提交值不一致（填分未生效或落到别的框）' });
  }
  return issues;
}

/** 一条记录是否"可自动采信"：无 error、无人改、模式允许、提交已回读一致 */
export function isTrustworthy(r: GradeAuditRecord): boolean {
  if (validateAuditRecord(r).some((i) => i.level === 'error')) return false;
  if (r.mode !== 'auto-prefill') return false;
  if (r.humanOverride) return false;
  if (r.submittedValue !== null && r.readbackValue !== r.submittedValue) return false;
  return true;
}

/** 导出 JSONL（一行一条，便于 grep / 导入 Excel） */
export function toJsonl(records: readonly GradeAuditRecord[]): string {
  return records.map((r) => JSON.stringify(r)).join('\n') + (records.length ? '\n' : '');
}

/** 按题与时间过滤，供"此题的审计记录"面板使用 */
export function filterRecords(
  records: readonly GradeAuditRecord[],
  filter: { questionId?: string; from?: string; to?: string; overriddenOnly?: boolean },
): GradeAuditRecord[] {
  return records.filter((r) => {
    if (filter.questionId && r.questionId !== filter.questionId) return false;
    if (filter.from && r.createdAt < filter.from) return false;
    if (filter.to && r.createdAt > filter.to) return false;
    if (filter.overriddenOnly && !r.humanOverride) return false;
    return true;
  });
}

/** 从审计记录直接生成校准样本（老师分取最终分；人工改过的以人工分为准） */
export function toCalibrationSamples(
  records: readonly GradeAuditRecord[],
  teacherScoreOf: (r: GradeAuditRecord) => number | null,
  fullScore: number,
): { questionId: string; teacher: number; model: number | null; fullScore: number }[] {
  const out: { questionId: string; teacher: number; model: number | null; fullScore: number }[] = [];
  for (const r of records) {
    const teacher = teacherScoreOf(r);
    if (teacher === null || !Number.isFinite(teacher)) continue;
    out.push({ questionId: r.questionId, teacher, model: r.finalScore, fullScore });
  }
  return out;
}
