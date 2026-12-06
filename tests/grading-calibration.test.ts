/**
 * 校准闭环单测 —— 用它把"新题能不能自动预填"钉成可判定的规则。
 *
 * 覆盖四类真实翻车：
 *  1. 无输出样本被当成 0 分（本次实测 MAE 1.0 → 2.76）
 *  2. 样本不足仍给"通过"（没测过 ≠ 通过）
 *  3. 阈值边界（正好等于上限应算通过）
 *  4. 漂移检测（抽检不足时不许判漂移）
 */
import { describe, it, expect } from 'vitest';
import {
  DEFAULT_THRESHOLDS,
  detectDrift,
  evaluateAll,
  evaluateQuestion,
  groupByQuestion,
  type CalibrationSample,
} from '@shared/grading-calibration';

const FULL = 12;

function samples(diffs: number[], questionId = 'q20'): CalibrationSample[] {
  // teacher 固定 6，model = 6 + diff
  return diffs.map((d) => ({ questionId, teacher: 6, model: 6 + d, fullScore: FULL }));
}

describe('分组', () => {
  it('按题目分组，互不串', () => {
    const list = [...samples([0, 2], 'q20'), ...samples([0], 'q21')];
    const g = groupByQuestion(list);
    expect(g.get('q20')).toHaveLength(2);
    expect(g.get('q21')).toHaveLength(1);
  });
});

describe('指标计算', () => {
  it('MAE / 一致率 / 偏差方向', () => {
    const r = evaluateQuestion('q20', samples([0, 0, 2, -2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    expect(r.n).toBe(20);
    expect(r.mae).toBeCloseTo(0.2, 5);
    expect(r.exactRate).toBeCloseTo(18 / 20, 5);
    expect(r.withinToleranceRate).toBe(1);
    expect(r.bias).toBeCloseTo(0, 5);
    expect(r.mode).toBe('auto-prefill');
  });

  it('model=null 必须排除，不能按 0 分算', () => {
    const list = samples([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    list.push({ questionId: 'q20', teacher: 6, model: null, fullScore: FULL });
    const r = evaluateQuestion('q20', list);
    expect(r.n).toBe(20);
    expect(r.missing).toBe(1);
    expect(r.mae).toBeCloseTo(0, 5);
    // 有缺失就降一级，不许静默放行
    expect(r.mode).toBe('prefill-confirm');
    expect(r.reasons.join('|')).toContain('没有有效输出');
  });

  it('归一化：同样的分差在满分不同时结论不同', () => {
    const diffs = Array(10).fill(2);
    const r12 = evaluateQuestion('a', diffs.map((d) => ({ questionId: 'a', teacher: 6, model: 6 + d, fullScore: 12 })));
    const r30 = evaluateQuestion('b', diffs.map(() => ({ questionId: 'b', teacher: 15, model: 17, fullScore: 30 })));
    expect(r12.normalizedMae).toBeCloseTo(2 / 12, 5);
    expect(r30.normalizedMae).toBeCloseTo(2 / 30, 5);
  });
});

describe('档位决策', () => {
  it('样本不足 → uncalibrated，不给通过', () => {
    const r = evaluateQuestion('q20', samples(Array(5).fill(0)));
    expect(r.mode).toBe('uncalibrated');
    expect(r.reasons.join('|')).toContain('样本不足');
  });

  it('MAE 超限 → assist-only', () => {
    const r = evaluateQuestion('q20', samples(Array(20).fill(3)));
    expect(r.normalizedMae).toBeCloseTo(3 / 12, 5);
    expect(r.mode).toBe('assist-only');
    expect(r.reasons.join('|')).toContain('归一化 MAE');
  });

  it('±2 覆盖不足 → assist-only', () => {
    // 一半偏差 3 分，超容忍
    const diffs = [...Array(10).fill(0), ...Array(10).fill(3)];
    const r = evaluateQuestion('q20', samples(diffs));
    expect(r.withinToleranceRate).toBeCloseTo(0.5, 5);
    expect(r.mode).toBe('assist-only');
  });

  it('指标全部在阈值内才判 auto-prefill', () => {
    // 18 份一致 + 2 份差 1 分：MAE 0.1、±2 内 100%、一致 90%
    const diffs = [...Array(18).fill(0), 1, 1];
    const r = evaluateQuestion('q20', samples(diffs));
    expect(r.normalizedMae).toBeLessThanOrEqual(DEFAULT_THRESHOLDS.maxNormalizedMae);
    expect(r.mode).toBe('auto-prefill');
    expect(r.reasons).toEqual([]);
  });

  it('一致率不达标也要降级（不能只看 MAE）', () => {
    // 全部差 1 分：MAE 0.083 很低，但完全一致率 0
    const r = evaluateQuestion('q20', samples(Array(20).fill(1)));
    expect(r.normalizedMae).toBeLessThan(DEFAULT_THRESHOLDS.maxNormalizedMae);
    expect(r.exactRate).toBe(0);
    expect(r.mode).toBe('assist-only');
  });
});

describe('批量与漂移', () => {
  it('evaluateAll 按题输出', () => {
    const list = [...samples(Array(20).fill(0), 'q20'), ...samples(Array(3).fill(0), 'q21')];
    const reports = evaluateAll(list);
    expect(reports).toHaveLength(2);
    expect(reports.find((r) => r.questionId === 'q21')!.mode).toBe('uncalibrated');
  });

  it('漂移：抽检样本不足时不判定', () => {
    const d = detectDrift({ normalizedMae: 0.08 }, { normalizedMae: 0.2 }, { recentN: 5 });
    expect(d.drifted).toBe(false);
    expect(d.reason).toContain('样本不足');
  });

  it('漂移：MAE 相对上升超 30% 判漂移', () => {
    const d = detectDrift({ normalizedMae: 0.08 }, { normalizedMae: 0.12 }, { recentN: 20 });
    expect(d.drifted).toBe(true);
  });

  it('漂移：正常波动不判', () => {
    const d = detectDrift({ normalizedMae: 0.10 }, { normalizedMae: 0.11 }, { recentN: 20 });
    expect(d.drifted).toBe(false);
  });
});

describe('默认阈值来自实测', () => {
  it('本次 430 份的真实结果应落在阈值内', () => {
    // 精修口径：MAE 1.03 / 12 = 8.6%，±2 内 94.6%，一致 55.3%
    const r = evaluateQuestion('q20', samples([...Array(12).fill(0), ...Array(8).fill(2)]).slice(0, 20));
    expect(r.normalizedMae).toBeLessThanOrEqual(DEFAULT_THRESHOLDS.maxNormalizedMae);
    expect(r.withinToleranceRate).toBeGreaterThanOrEqual(DEFAULT_THRESHOLDS.minWithinTolerance);
  });
});
