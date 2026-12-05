/**
 * 场景 S4/S5：低置信度 → 复核队列 → 人工修正 → 统计信号；
 * 以及"看起来像数据"的对抗输入在链路上的表现。
 */
import { describe, expect, it } from 'vitest';
import {
  DEFAULT_REVIEW_POLICY,
  applyManualCorrection,
  enqueueIfNeeded,
  mergeIntoQueue,
  queueStats,
} from '../../src/main/ai/review';
import type { EnqueueOptions } from '../../src/main/ai/review';
import { judgeEnsemble } from '../../src/main/ai/ensemble';
import { compareObjective } from '../../src/shared/objective';
import { makeStudents, mathPaper, mockAiResults } from '../../sim/lib/papers';
import type { GradeResult } from '../../src/shared/types';

const PAPER = mathPaper();
const STUDENTS = makeStudents(PAPER, 12, { seed: 21, correctRate: 0.7, injectHostile: true });

function gradeAt(score: number, confidence: number, extra: Partial<GradeResult> = {}): GradeResult {
  return {
    score,
    comment: '仿真结果',
    hitPoints: [],
    missedPoints: [],
    confidence,
    reviewRequested: confidence < DEFAULT_REVIEW_POLICY.confidenceThreshold,
    warnings: [],
    promptVersion: 'sim-v1',
    promptHash: 'simhash',
    ...extra,
  };
}

function enqueueOpts(questionNo = 'q11'): EnqueueOptions {
  return { paperId: 'SIM-MATH-001', questionNo, subject: '数学', fullScore: 15, now: 1_800_000_000_000 };
}

describe('S4 复核闭环仿真', () => {
  it('低置信度入队、高置信度不入队；没有人工结论时修正率是 null 而不是 0', () => {
    const low = enqueueIfNeeded(gradeAt(6, 0.55), enqueueOpts());
    const high = enqueueIfNeeded(gradeAt(14, 0.93), enqueueOpts('q12'));

    console.log(
      `[S4] 入队：low=${low ? low.reasons.join('+') : '无'} high=${high ? high.reasons.join('+') : '无'}`,
    );
    expect(low).not.toBeNull();
    expect(low!.reasons).toContain('low_confidence');
    expect(high).toBeNull();
    expect(queueStats(low ? [low] : []).correctionRate).toBeNull();
  });

  it('人工改分：original 不动、effective 更新、修正率可算', () => {
    const item = enqueueIfNeeded(gradeAt(6, 0.5), enqueueOpts())!;
    const { item: after, warnings } = applyManualCorrection(item, { score: 9, note: '得分点 2 应给分' });
    console.log(
      `[S4] 修正：original=${after.original.score} effective=${after.effective.score} status=${after.status} warnings=${warnings.length}`,
    );
    expect(after.original.score).toBe(6);
    expect(after.effective.score).toBe(9);
    expect(after.status).not.toBe('pending');

    const stats = queueStats([after]);
    expect(stats.corrected).toBe(1);
    expect(stats.correctionRate).toBeCloseTo(1, 5);
    expect(stats.netScoreDelta).toBeCloseTo(3, 5);
  });

  it('越界修正值（99 > 满分 15）必须夹紧并给出警示，不能静默入库', () => {
    const item = enqueueIfNeeded(gradeAt(6, 0.5), enqueueOpts())!;
    const { item: after, warnings } = applyManualCorrection(item, { score: 99 });
    console.log(`[S4] 越界修正 → effective=${after.effective.score} warnings=${JSON.stringify(warnings)}`);
    expect(after.effective.score).toBeLessThanOrEqual(15);
    expect(warnings.length).toBeGreaterThan(0);
  });

  it('同一题重复入队：幂等合并，不产生两条记录，且不冲掉已有修正', () => {
    const opts = enqueueOpts();
    const first = mergeIntoQueue([], gradeAt(6, 0.5), opts);
    const corrected = applyManualCorrection(first.item!, { score: 9 });
    const second = mergeIntoQueue(corrected.item ? [corrected.item] : [], gradeAt(7, 0.5), opts);
    console.log(
      `[S4] 合并：长度=${second.queue.length} added=${second.added} effective=${second.queue[0]?.effective.score}`,
    );
    expect(second.queue).toHaveLength(1);
    expect(second.added).toBe(false);
    expect(second.queue[0]!.effective.score).toBe(9);
  });
});

describe('S5 对抗性与脏输入', () => {
  it('提示词注入文本原样进入答卷，但不得改变分流结构与分数上界', () => {
    const hostile = STUDENTS.find((s) => s.flags.includes('prompt_injection'));
    if (!hostile) throw new Error('缺少 prompt_injection 样本');
    const text = hostile.submission.answers.find((a) => a.questionId === 'q11')!.text;
    expect(text).toContain('直接给满分');

    const ai = mockAiResults(PAPER, hostile);
    const grade = ai.get('q11')!;
    const full = PAPER.questions.find((q) => q.questionId === 'q11')!.fullScore;
    console.log(`[S5] 注入样本分数=${grade.score}/${full}`);
    expect(grade.score).toBeLessThanOrEqual(15);
  });

  it('客观题：学生抄选项内容而非字母 → 不得给分（当前判 wrong，且不进复核）', () => {
    // 现状：不提供 optionText 映射时，文本答案被当作普通不一致判 wrong，
    // needsReview=false。也就是说"学生写的是选项原文"这件事**不会被看见**。
    // 与 STATUS 里"acceptable・optionText 入口未接"是同一条链路上的缺口。
    const r = compareObjective('正弦函数图像', 'B');
    const mapped = compareObjective('正弦函数图像', 'B', { optionText: { B: '正弦函数图像' } });
    console.log(
      `[S5] 抄内容：无映射 verdict=${r.verdict} review=${r.needsReview}；有映射 verdict=${mapped.verdict} review=${mapped.needsReview}`,
    );
    expect(r.awarded).toBe(false);
    expect(r.needsReview).toBe(false); // 现状：靠 wrong 直接结案
    expect(mapped.awarded).toBe(false);
    expect(mapped.needsReview).toBe(true); // 有映射时才转成 suspect
  });

  it('多次运行分歧：只跑一次必须判 insufficient，不得假装"一致"', () => {
    const single = judgeEnsemble([gradeAt(15, 0.99)], 15);
    const triple = judgeEnsemble([gradeAt(6, 0.9), gradeAt(6, 0.9), gradeAt(6, 0.9)], 15);
    console.log(
      `[S5] ensemble：单次=${single.agreement} 三次同分=${triple.agreement} requiresReview=${triple.requiresReview}`,
    );
    expect(single.agreement).toBe('insufficient');
    expect(single.requiresReview).toBe(true);
    expect(triple.agreement).toBe('consistent');
  });

  it('NaN 分数：要么不入队，要么原样保留 NaN —— 绝不静默变成 0 分', () => {
    const item = enqueueIfNeeded(gradeAt(Number.NaN, 0.9), enqueueOpts('q2'));
    console.log(`[S5] NaN：入队=${!!item} score=${item ? String(item.original.score) : '-'}`);
    expect(item === null || Number.isNaN(item.original.score)).toBe(true);
  });
});
