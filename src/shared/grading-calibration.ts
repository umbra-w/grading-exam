/**
 * 题目级校准闭环 —— 回答"新题怎么保证正确率"。
 *
 * 背景：本次在真实平台上验证过一件事——同一套提示词换一道题，MAE 会变；
 * 换一位老师，宽容度也会变。所以正确率不能靠"一次调好的提示词"，只能靠
 * **每道题上线前，用该题已有的已阅卷做一次小样本校准**，再决定这道题能用到什么程度。
 *
 * 这个模块只做三件事（全部纯函数）：
 *   1. 用（老师分, 模型分）样本算校准指标；
 *   2. 按阈值判定这道题能否启用自动预填；
 *   3. 给出降级档位（自动预填 / 预填+确认 / 只给建议）。
 *
 * 它刻意不管：
 *   - 怎么抓已阅卷（那是平台适配层的事，见 `shared/adapters/`）
 *   - 怎么调模型（那是 `main/ai/` 的事）
 *   - 怎么填分/提交（薄绑定，见 `page/auto-runner.ts`）
 */

/** 一条校准样本。模型分为 null 表示没跑出有效结果，**必须排除而不是按 0 计**。 */
export interface CalibrationSample {
  questionId: string;
  /** 老师实际给分 */
  teacher: number;
  /** 模型给分；null = 无有效输出 */
  model: number | null;
  /** 该题满分，用于归一化（不同题满分不同，MAE 必须能跨题比较） */
  fullScore: number;
}

export interface CalibrationThresholds {
  /** 至少多少份样本才允许判定（少于这个数只能"未标定"） */
  minSamples: number;
  /** 归一化 MAE 上限（MAE / fullScore） */
  maxNormalizedMae: number;
  /** ±2 分以内占比下限（按满分 12 的口径；调用方按题型调整） */
  minWithinTolerance: number;
  /** 完全一致率下限 */
  minExactRate: number;
}

/**
 * 默认阈值。依据：本次真实 430 份实测——精修口径 MAE 1.03 / 满分 12 = 8.6%，
 * ±2 内 94.6%，完全一致 55.3%。阈值取在实测值附近，留一点余量，
 * 目的是"新题达不到这次水平就不许自动填"。
 */
export const DEFAULT_THRESHOLDS: CalibrationThresholds = {
  minSamples: 20,
  maxNormalizedMae: 0.12,
  minWithinTolerance: 0.9,
  minExactRate: 0.4,
};

export type CalibrationMode =
  /** 可自动预填（仍不自动提交） */
  | 'auto-prefill'
  /** 预填但必须逐份确认 */
  | 'prefill-confirm'
  /** 只给建议分，不碰平台输入框 */
  | 'assist-only'
  /** 样本不够，未标定 */
  | 'uncalibrated';

export interface CalibrationReport {
  questionId: string;
  /** 有效样本数（排除 model=null） */
  n: number;
  /** 被排除的无输出样本数 */
  missing: number;
  /** 归一化 MAE（MAE / fullScore） */
  normalizedMae: number;
  /** 原始 MAE（分） */
  mae: number;
  exactRate: number;
  withinToleranceRate: number;
  /** 偏差均值（模型 − 老师）；正数=偏松，负数=偏严 */
  bias: number;
  /** 判定档位 */
  mode: CalibrationMode;
  /** 不通过的具体原因，逐条可读 */
  reasons: string[];
}

export interface CalibrationOptions {
  thresholds?: CalibrationThresholds;
  /** ±多少分算"容忍内"，默认 2（本次实测的口径） */
  tolerance?: number;
}

/** 按题分组，便于一次导入多题样本 */
export function groupByQuestion(samples: readonly CalibrationSample[]): Map<string, CalibrationSample[]> {
  const map = new Map<string, CalibrationSample[]>();
  for (const s of samples) {
    const list = map.get(s.questionId);
    if (list) list.push(s);
    else map.set(s.questionId, [s]);
  }
  return map;
}

/**
 * 评估一道题的校准结果。
 *
 * 为什么 model=null 要排除而不是按 0：
 * 推理模型把 max_tokens 吃光时正文为空，那 20 份会被算成 0 分，
 * MAE 从 1.0 虚高到 2.76（本次实测）。把"没输出"当"给了 0 分"就是造假。
 */
export function evaluateQuestion(
  questionId: string,
  samples: readonly CalibrationSample[],
  options: CalibrationOptions = {},
): CalibrationReport {
  const th = options.thresholds ?? DEFAULT_THRESHOLDS;
  const tolerance = options.tolerance ?? 2;

  const valid = samples.filter((s) => s.model !== null && Number.isFinite(s.model) && Number.isFinite(s.teacher));
  const missing = samples.length - valid.length;
  const fullScore = samples[0]?.fullScore ?? 0;

  if (!valid.length || fullScore <= 0) {
    return {
      questionId, n: 0, missing,
      normalizedMae: NaN, mae: NaN, exactRate: 0, withinToleranceRate: 0, bias: 0,
      mode: 'uncalibrated',
      reasons: ['没有可用的校准样本（或满分缺失）'],
    };
  }

  let absSum = 0, diffSum = 0, exact = 0, within = 0;
  for (const s of valid) {
    const diff = (s.model as number) - s.teacher;
    absSum += Math.abs(diff);
    diffSum += diff;
    if (diff === 0) exact++;
    if (Math.abs(diff) <= tolerance) within++;
  }
  const n = valid.length;
  const mae = absSum / n;
  const normalizedMae = mae / fullScore;
  const exactRate = exact / n;
  const withinToleranceRate = within / n;
  const bias = diffSum / n;

  const reasons: string[] = [];
  if (n < th.minSamples) reasons.push(`样本不足：${n} < ${th.minSamples}`);
  if (normalizedMae > th.maxNormalizedMae + 1e-9) {
    reasons.push(`归一化 MAE ${(normalizedMae * 100).toFixed(1)}% 超过上限 ${(th.maxNormalizedMae * 100).toFixed(1)}%`);
  }
  if (withinToleranceRate < th.minWithinTolerance - 1e-9) {
    reasons.push(`±${tolerance} 分内占比 ${(withinToleranceRate * 100).toFixed(1)}% 低于下限 ${(th.minWithinTolerance * 100).toFixed(1)}%`);
  }
  if (exactRate < th.minExactRate - 1e-9) {
    reasons.push(`完全一致率 ${(exactRate * 100).toFixed(1)}% 低于下限 ${(th.minExactRate * 100).toFixed(1)}%`);
  }
  if (missing > 0) reasons.push(`有 ${missing} 份没有有效输出（已排除，不按 0 分计）`);

  return {
    questionId,
    n, missing,
    normalizedMae, mae, exactRate, withinToleranceRate, bias,
    mode: decideMode({ n, reasons, thresholds: th }),
    reasons,
  };
}

/**
 * 档位决策。**只要有一条硬指标不达标就不许自动预填**——
 * 这是本项目"宁可显示没做完"的纪律在校准上的落点。
 */
function decideMode(input: { n: number; reasons: string[]; thresholds: CalibrationThresholds }): CalibrationMode {
  if (input.n < input.thresholds.minSamples) return 'uncalibrated';
  const hardFail = input.reasons.some(
    (r) => r.startsWith('归一化 MAE') || r.startsWith('±') || r.startsWith('完全一致率'),
  );
  if (hardFail) return 'assist-only';
  // 无输出样本多也不许静默放行：降一级，要求逐份确认
  if (input.reasons.some((r) => r.startsWith('有 '))) return 'prefill-confirm';
  return 'auto-prefill';
}

/** 批量评估多道题 */
export function evaluateAll(
  samples: readonly CalibrationSample[],
  options: CalibrationOptions = {},
): CalibrationReport[] {
  return [...groupByQuestion(samples).entries()].map(([id, list]) => evaluateQuestion(id, list, options));
}

/**
 * 漂移监控：把"上线时校准的 MAE"与"最近抽检的 MAE"比，涨太多就降级。
 * 新题会漂，老题也会（平台改版、老师换人、题型变化）。
 */
export function detectDrift(
  baseline: Pick<CalibrationReport, 'normalizedMae'>,
  recent: Pick<CalibrationReport, 'normalizedMae'>,
  options: { maxRelativeRise?: number; minSamples?: number; recentN?: number } = {},
): { drifted: boolean; reason: string } {
  const maxRise = options.maxRelativeRise ?? 0.3;
  const recentN = options.recentN ?? Number.POSITIVE_INFINITY;
  if (recentN < (options.minSamples ?? 10)) {
    return { drifted: false, reason: `抽检样本不足（${recentN}），不判定漂移` };
  }
  if (!Number.isFinite(baseline.normalizedMae) || !Number.isFinite(recent.normalizedMae)) {
    return { drifted: false, reason: '缺少可比的基线或抽检数据' };
  }
  const rise = recent.normalizedMae - baseline.normalizedMae;
  const relative = baseline.normalizedMae > 0 ? rise / baseline.normalizedMae : 0;
  if (relative > maxRise) {
    return {
      drifted: true,
      reason: `归一化 MAE 从 ${(baseline.normalizedMae * 100).toFixed(1)}% 升到 ${(recent.normalizedMae * 100).toFixed(1)}%（+${(relative * 100).toFixed(0)}%），建议降级并重新校准`,
    };
  }
  return { drifted: false, reason: '未超过漂移阈值' };
}
