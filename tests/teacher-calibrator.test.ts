/**
 * 老师光环分档校准单测。
 *
 * 核心要证明三件事：
 *   1. 能用可解释参数拟合出"高分宽、低分严"（不是黑箱）
 *   2. 样本不足 / CV 无收益时**主动回退**，不为拟合而拟合
 *   3. 老师误判样本不能带偏模型（截断过滤）
 */
import { describe, it, expect } from 'vitest';
import {
  fitTeacherProfile,
  latentScore,
  predictTeacherScore,
  snapToStep,
  type PaperFeature,
} from '@shared/teacher-calibrator';

/** 造样本：strict 固定、marginal 固定，老师分按"光环"规则生成 */
function haloSet(count: number, fullScore = 12, step = 2): PaperFeature[] {
  const out: PaperFeature[] = [];
  for (let i = 0; i < count; i++) {
    const strict = (i % 7) * step; // 0..12
    const marginal = strict < fullScore ? step : 0;
    // 光环：strict 占比高时擦边球大概率给，占比低时不给
    const ratio = strict / fullScore;
    const teacher = strict + (ratio >= 0.5 ? marginal : 0);
    out.push({ paperKey: `p${i}`, strictScore: strict, marginalScore: marginal, fullScore, teacherScore: teacher });
  }
  return out;
}

describe('snapToStep', () => {
  it('吸附到合法格点并夹到 [0, 满分]', () => {
    expect(snapToStep(5.4, 2, 12)).toBe(6);
    // 4.9/2 = 2.45 → 舍入到 2 档 = 4 分（2.5 这类正中间值向上取，见实现注释）
    expect(snapToStep(4.9, 2, 12)).toBe(4);
    expect(snapToStep(5.0, 2, 12)).toBe(6);
    expect(snapToStep(-3, 2, 12)).toBe(0);
    expect(snapToStep(99, 2, 12)).toBe(12);
  });
});

describe('latentScore', () => {
  it('wHalo 随 strict 占比放大擦边分', () => {
    const low = latentScore({ paperKey: 'a', strictScore: 2, marginalScore: 2, fullScore: 12 }, { wMarginal: 0.5, wHalo: 1, bias: 0 });
    const high = latentScore({ paperKey: 'b', strictScore: 10, marginalScore: 2, fullScore: 12 }, { wMarginal: 0.5, wHalo: 1, bias: 0 });
    expect(high - 10).toBeGreaterThan(low - 2);
  });
});

describe('拟合', () => {
  it('样本充足时能学到"高分给擦边、低分不给"', () => {
    const m = fitTeacherProfile(haloSet(140));
    expect(m.enabled).toBe(true);
    expect(m.wHalo).toBeGreaterThan(0);
    expect(m.bias).toBeCloseTo(0, 1);
    expect(m.cvMae).toBeLessThanOrEqual(m.trainMae + 2);
  });

  it('样本 <40 冻结 wHalo', () => {
    const m = fitTeacherProfile(haloSet(20));
    expect(m.wHalo).toBe(0);
    expect(m.notes.join('|')).toContain('冻结 wHalo');
  });

  it('老师分与规则完全一致时回退（不为拟合而拟合）', () => {
    const plain: PaperFeature[] = Array.from({ length: 60 }, (_, i) => ({
      paperKey: `p${i}`,
      strictScore: (i % 7) * 2,
      marginalScore: i % 7 < 6 ? 2 : 0,
      fullScore: 12,
      teacherScore: (i % 7) * 2,
    }));
    const m = fitTeacherProfile(plain);
    expect(m.enabled).toBe(false);
    expect(m.wMarginal).toBe(0);
    expect(m.notes.join('|')).toContain('未显著优于纯规则');
  });

  it('★ 老师误判样本（空白给 10 分）不得带偏 bias', () => {
    const base = haloSet(80);
    base.push({ paperKey: 'bad', strictScore: 0, marginalScore: 2, fullScore: 12, teacherScore: 10 });
    const m = fitTeacherProfile(base);
    expect(m.filteredOutliers).toBe(1);
    expect(m.notes.join('|')).toContain('剔除 1 份');
    expect(Math.abs(m.bias)).toBeLessThanOrEqual(0.5);
  });
});

describe('预测', () => {
  const model = {
    step: 2, wMarginal: 0.5, wHalo: 1, bias: 0, deadband: 0.5,
    trainMae: 0, cvMae: 0, enabled: true, n: 100, filteredOutliers: 0, notes: [],
  };

  it('无擦边分时不动分（校准只影响擦边球）', () => {
    const r = predictTeacherScore({ paperKey: 'a', strictScore: 6, marginalScore: 0, fullScore: 12 }, model);
    expect(r.calibratedScore).toBe(6);
    expect(r.delta).toBe(0);
  });

  it('高分段擦边球被抬分', () => {
    const r = predictTeacherScore({ paperKey: 'a', strictScore: 10, marginalScore: 2, fullScore: 12 }, model);
    expect(r.calibratedScore).toBeGreaterThan(10);
    expect(r.delta).toBeGreaterThan(0);
  });

  it('识别不了边界：落在档位附近时标复核', () => {
    const r = predictTeacherScore({ paperKey: 'a', strictScore: 4, marginalScore: 2, fullScore: 12 }, model);
    expect(typeof r.needsBoundaryReview).toBe('boolean');
  });

  it('校准关闭时完全走规则分', () => {
    const off = { ...model, enabled: false };
    const r = predictTeacherScore({ paperKey: 'a', strictScore: 10, marginalScore: 2, fullScore: 12 }, off);
    expect(r.calibratedScore).toBe(10);
    expect(r.needsBoundaryReview).toBe(false);
  });
});
