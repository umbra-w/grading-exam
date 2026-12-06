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

/* ------------------------------------------------ 小样本置信界（Q4） */

/**
 * 确定性 PRNG（Mulberry32）。为什么不用 Math.random：
 * 校准结论必须可复现——同一个样本集重跑要给出同一组区间，否则"今天通过、
 * 明天不通过"就成了掷骰子。种子固定后，测试也能断言确定值。
 */
export function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export interface MaeBounds {
  /** 90% 双侧区间（覆盖率目标 ≥ 90%） */
  ci90: [number, number];
  /** 99% 单侧上界：用它判放行，把误放行率压到 ≤ 1% */
  ucb99: number;
}

/**
 * 归一化 MAE 的 Dirichlet 后验区间（Bayesian Bootstrap）。
 *
 * 为什么需要它：n=20 时样本均值标准误约 2.3%（σ≈0.10 / √20），
 * 点估计 <= 12% 就直接放行，一道真实 13.5% 的题有 >25% 概率被误放行。
 * 更糟的是 20 份恰好全对时，普通 bootstrap 会给出 [0,0] 的退化区间。
 *
 * 做法：给观测误差附加**一个保守伪样本**（默认 0.20，即比阈值宽 1.25 倍的
 * 归一化误差），用 Exp(1) 权重抽样逼近 Dirichlet(1,...,1) 后验。
 * 伪样本的作用是"不让区间塌缩"——代价是永远偏保守，这正是我们要的。
 */
export function bayesianMaeBounds(
  normErrors: readonly number[],
  options: { priorError?: number; rounds?: number; seed?: number } = {},
): MaeBounds {
  const priorError = options.priorError ?? 0.2;
  const rounds = options.rounds ?? 2000;
  const xs = [...normErrors.map((x) => (Number.isFinite(x) && x >= 0 ? x : 0)), priorError];
  const n = xs.length;
  const rand = mulberry32(options.seed ?? 20261206 + normErrors.length);
  const draws = new Float64Array(rounds);

  for (let b = 0; b < rounds; b++) {
    let wSum = 0;
    let weighted = 0;
    for (let i = 0; i < n; i++) {
      const u = Math.max(1e-12, rand());
      const w = -Math.log(u);
      wSum += w;
      weighted += w * xs[i]!;
    }
    draws[b] = wSum > 0 ? weighted / wSum : priorError;
  }
  draws.sort();
  const at = (p: number) => draws[Math.min(rounds - 1, Math.max(0, Math.floor(rounds * p)))]!;
  return { ci90: [at(0.05), at(0.95)], ucb99: at(0.99) };
}

/**
 * 比例（如"±2 分内占比"）的 99% 单侧下界（Wilson + 一个保守伪失败）。
 *
 * 为什么加伪失败：20/20 全中时 Wilson 下界仍是 0.83 左右，看起来"很稳"，
 * 但 20 份全中不能证明总体 95%。加 1 个伪失败后 20/20 的下界约为 0.79，
 * 更接近"只测了 20 份"的真实不确定性。
 */
export function conservativeRateLcb99(hits: number, n: number): number {
  if (!Number.isFinite(hits) || !Number.isFinite(n) || n <= 0) return 0;
  const z = 2.3263;
  const nEff = n + 1;
  const p = Math.min(1, Math.max(0, hits / nEff));
  const denom = 1 + (z * z) / nEff;
  const centre = (p + (z * z) / (2 * nEff)) / denom;
  const half = (z * Math.sqrt((p * (1 - p)) / nEff + (z * z) / (4 * nEff * nEff))) / denom;
  return Math.max(0, centre - half);
}

/**
 * 带置信界的定档：点估计达标还不够，**99% 上界也要达标**才允许 auto-prefill。
 *
 * 为什么不用 `evaluateQuestion` 里的点估计直接放行：那正是"20 份全对就放飞"的
 * 一类错误来源。这里把灰色地带引导到 `prefill-confirm`（预填 + 逐份确认），
 * 老师本来就要看，不会额外增加太多负担。
 */
export function decideModeWithBounds(
  report: Pick<CalibrationReport, 'n' | 'normalizedMae' | 'withinToleranceRate' | 'missing'>,
  bounds: MaeBounds,
  options: { thresholds?: CalibrationThresholds; toleranceLcb99?: number } = {},
): { mode: CalibrationMode; reasons: string[] } {
  const th = options.thresholds ?? DEFAULT_THRESHOLDS;
  const reasons: string[] = [];
  if (report.n < th.minSamples) return { mode: 'uncalibrated', reasons: [`样本不足：${report.n} < ${th.minSamples}`] };

  if (report.normalizedMae > th.maxNormalizedMae + 1e-9) {
    reasons.push(`点估计 ${(report.normalizedMae * 100).toFixed(1)}% 已超上限，直接降级`);
    return { mode: 'assist-only', reasons };
  }
  if (bounds.ucb99 > th.maxNormalizedMae + 1e-9) {
    reasons.push(
      `点估计达标但 99% 上界 ${(bounds.ucb99 * 100).toFixed(1)}% 仍超上限（样本不足以排除坏运气），先走预填+确认`,
    );
    return { mode: 'prefill-confirm', reasons };
  }
  if (report.withinToleranceRate < th.minWithinTolerance - 1e-9) {
    reasons.push(`±2 内占比 ${(report.withinToleranceRate * 100).toFixed(1)}% 低于下限`);
    return { mode: 'assist-only', reasons };
  }
  if (report.missing > 0) {
    reasons.push(`有 ${report.missing} 份无有效输出`);
    return { mode: 'prefill-confirm', reasons };
  }
  return { mode: 'auto-prefill', reasons };
}