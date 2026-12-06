/**
 * 老师给分口径建模（Q3）—— 在规则分之上叠一层"可解释的擦边给分率"。
 *
 * 为什么需要：430 份实测里，老师并不是"逐空 2 分累加"，而是**按整卷印象调档**：
 *   · 低分段偏严（2-4 分段模型反而偏高 +0.7~0.86）
 *   · 高分段偏宽（12 分段模型偏低 −1.55）
 * 这不是模型不够好，是老师行为本身随分数段变化。单一 rubric 不可能贴合两端，
 * 所以不改 rubric 的对错定义，只在 ruleScore 之上拟合 3~4 个可解释参数。
 *
 * 模型（潜在分 → 吸附到合法分值格点）：
 *
 *   z = strict + wM·marginal + wHalo·(strict/F)·marginal + b
 *
 *   strict   = 严格命中分（规则判定为对）
 *   marginal = 擦边球潜在满分（只答一半、多写修饰、方向对但表述含糊）
 *   wM       = 基础擦边给分率
 *   wHalo    = 光环加成：strict 占比越高，老师对擦边球越宽容（≥0）
 *   b        = 整体松紧微调
 *
 * 拟合用 L1 损失（直接最小化 MAE，与评测口径一致）+ 5 折交叉验证防过拟合。
 * 样本 <40 时冻结 wHalo（3 自由度降为 2）；交叉验证不比纯规则显著更好时回退。
 *
 * 边界：这不是"学老师的错误"。老师明显误判的样本（如空白卷给 10 分）在拟合前
 * 被截断过滤，否则会把 bias 带偏。
 */

export interface PaperFeature {
  paperKey: string;
  /** 严格规则得分 */
  strictScore: number;
  /** 擦边球潜在满分（这些空若全按老师口径给，还能加多少） */
  marginalScore: number;
  fullScore: number;
  /** 拟合阶段提供；预测阶段可缺省 */
  teacherScore?: number;
}

export interface TeacherProfileModel {
  /** 分值步长（本次题 2 分） */
  step: number;
  /** 基础擦边给分率 [0,1] */
  wMarginal: number;
  /** 光环系数 [0,1]，0 = 不使用（样本不足或无效） */
  wHalo: number;
  /** 整体松紧 [-step, step] */
  bias: number;
  /** 边界复核死区半宽（控制新增复核量） */
  deadband: number;
  /** 训练集 MAE */
  trainMae: number;
  /** 5 折交叉验证 MAE（防小样本过拟合） */
  cvMae: number;
  /** 是否真的启用了校准层（CV 不优于纯规则即 false） */
  enabled: boolean;
  /** 拟合样本数与过滤掉的异常样本数 */
  n: number;
  filteredOutliers: number;
  /** 人话说明：为什么启用/不启用 */
  notes: string[];
}

export interface FitOptions {
  /** 分值步长，默认 2 */
  step?: number;
  /** 死区半宽，默认 0.5 分 */
  deadband?: number;
  /** wHalo 生效所需的最小样本，默认 40 */
  minSamplesForHalo?: number;
  /** 某个样本的 |teacher - strict| 超过 fullScore 的这个比例视为老师误判，剔除 */
  outlierRatio?: number;
  /** 网格步长，默认 0.1（0.05 太慢且收益很小） */
  gridStep?: number;
  /** 交叉验证折数，默认 5 */
  folds?: number;
}

const DEFAULTS: Required<FitOptions> = {
  step: 2,
  deadband: 0.5,
  minSamplesForHalo: 40,
  outlierRatio: 0.5,
  gridStep: 0.1,
  folds: 5,
};

/** 吸附到合法分值格点并夹到 [0, fullScore] */
export function snapToStep(z: number, step: number, fullScore: number): number {
  const steps = Math.round(z / step);
  const clamped = Math.max(0, Math.min(fullScore, steps * step));
  return Number(clamped.toFixed(4));
}

/** 给定参数时的潜在分（不吸附） */
export function latentScore(f: PaperFeature, m: Pick<TeacherProfileModel, 'wMarginal' | 'wHalo' | 'bias'>): number {
  const ratio = f.fullScore > 0 ? f.strictScore / f.fullScore : 0;
  return f.strictScore + m.wMarginal * f.marginalScore + m.wHalo * ratio * f.marginalScore + m.bias;
}

function mae(samples: readonly PaperFeature[], w: { wMarginal: number; wHalo: number; bias: number }, step: number): number {
  if (!samples.length) return Number.POSITIVE_INFINITY;
  let sum = 0;
  for (const s of samples) {
    const pred = snapToStep(latentScore(s, w), step, s.fullScore);
    sum += Math.abs(pred - (s.teacherScore ?? 0));
  }
  return sum / samples.length;
}

/** 确定性分折（不随机，保证可复现） */
function splitFolds(n: number, folds: number): number[][] {
  const idx = Array.from({ length: n }, (_, i) => i);
  const out: number[][] = Array.from({ length: folds }, () => []);
  idx.forEach((i) => out[i % folds]!.push(i));
  return out;
}

/**
 * 拟合老师画像。
 *
 * 拟合顺序刻意是"先过滤异常 → 再网格搜索 → 最后交叉验证决定是否启用"：
 * 直接拟合会学到 2.8% 的误判样本（空白给 10 分），把 bias 整体拉高。
 */
export function fitTeacherProfile(samples: readonly PaperFeature[], options: FitOptions = {}): TeacherProfileModel {
  const opt = { ...DEFAULTS, ...options };
  const notes: string[] = [];
  const labeled = samples.filter((s) => Number.isFinite(s.teacherScore) && s.fullScore > 0);

  // 1) 截断过滤：|teacher - strict| 超过满分一半 → 大概率是老师误判
  const kept: PaperFeature[] = [];
  let filtered = 0;
  for (const s of labeled) {
    const diff = Math.abs((s.teacherScore ?? 0) - s.strictScore);
    if (diff > s.fullScore * opt.outlierRatio) {
      filtered += 1;
      continue;
    }
    kept.push(s);
  }
  if (filtered > 0) notes.push(`剔除 ${filtered} 份偏离规则超过满分 ${(opt.outlierRatio * 100).toFixed(0)}% 的样本（多半是老师误判）`);

  const useHalo = kept.length >= opt.minSamplesForHalo;
  if (!useHalo) notes.push(`样本 ${kept.length} < ${opt.minSamplesForHalo}，冻结 wHalo（只拟合 wMarginal 与 bias）`);

  // 2) 网格搜索（L1 损失）
  const grid: number[] = [];
  for (let v = 0; v <= 1.0001; v += opt.gridStep) grid.push(Number(v.toFixed(2)));
  const biases: number[] = [];
  for (let b = -opt.step; b <= opt.step + 1e-9; b += opt.step / 2) biases.push(Number(b.toFixed(2)));
  const halos = useHalo ? grid : [0];

  let best = { wMarginal: 0, wHalo: 0, bias: 0, loss: Number.POSITIVE_INFINITY };
  for (const wM of grid) {
    for (const wH of halos) {
      for (const b of biases) {
        const loss = mae(kept, { wMarginal: wM, wHalo: wH, bias: b }, opt.step);
        if (loss < best.loss - 1e-9) best = { wMarginal: wM, wHalo: wH, bias: b, loss };
      }
    }
  }

  // 3) 5 折交叉验证：训练集选参，留在验证集上算 MAE
  const folds = splitFolds(kept.length, opt.folds);
  let cvSum = 0;
  let cvCount = 0;
  for (let k = 0; k < folds.length; k++) {
    const testIdx = new Set(folds[k]);
    const train = kept.filter((_, i) => !testIdx.has(i));
    const test = kept.filter((_, i) => testIdx.has(i));
    if (!train.length || !test.length) continue;
    // 在训练折上重新搜索参数
    let local = { wMarginal: 0, wHalo: 0, bias: 0, loss: Number.POSITIVE_INFINITY };
    for (const wM of grid) {
      for (const wH of halos) {
        for (const b of biases) {
          const loss = mae(train, { wMarginal: wM, wHalo: wH, bias: b }, opt.step);
          if (loss < local.loss - 1e-9) local = { wMarginal: wM, wHalo: wH, bias: b, loss };
        }
      }
    }
    cvSum += mae(test, local, opt.step);
    cvCount += 1;
  }
  const cvMae = cvCount ? cvSum / cvCount : Number.POSITIVE_INFINITY;
  const ruleMae = kept.length ? kept.reduce((s, x) => s + Math.abs(x.strictScore - (x.teacherScore ?? 0)), 0) / kept.length : Number.POSITIVE_INFINITY;
  const enabled = Number.isFinite(cvMae) && cvMae <= ruleMae - 0.05;
  if (!enabled) notes.push(`交叉验证 MAE ${cvMae.toFixed(2)} 未显著优于纯规则 ${ruleMae.toFixed(2)}（差 <0.05），回退为不启用`);

  return {
    step: opt.step,
    wMarginal: enabled ? best.wMarginal : 0,
    wHalo: enabled ? best.wHalo : 0,
    bias: enabled ? best.bias : 0,
    deadband: opt.deadband,
    trainMae: Number(best.loss.toFixed(3)),
    cvMae: Number(cvMae.toFixed(3)),
    enabled,
    n: kept.length,
    filteredOutliers: filtered,
    notes,
  };
}

export interface PredictResult {
  /** 纯规则分（可解释、可申诉） */
  ruleScore: number;
  /** 校准后分数（落合法格点） */
  calibratedScore: number;
  /** 是否落在两个档位边界附近，建议人工确认 */
  needsBoundaryReview: boolean;
  /** 校准增量，便于审计（0 表示没动） */
  delta: number;
}

/**
 * 预测一份卷的老师分。
 *
 * 注意：`needsBoundaryReview` 只在**有擦边分**且离分界过近时为 true。
 * 没有擦边分的卷不受校准影响（delta=0），不会被这一层改分。
 */
export function predictTeacherScore(f: PaperFeature, m: TeacherProfileModel): PredictResult {
  if (!m.enabled || m.wMarginal === 0 && m.wHalo === 0 && m.bias === 0) {
    return { ruleScore: f.strictScore, calibratedScore: f.strictScore, needsBoundaryReview: false, delta: 0 };
  }
  const z = latentScore(f, m);
  const rawSteps = z / m.step;
  const snapped = snapToStep(z, m.step, f.fullScore);
  const distance = Math.abs(rawSteps - Math.round(rawSteps));
  const needsBoundaryReview = f.marginalScore > 0 && (0.5 - distance) * m.step < m.deadband;
  return {
    ruleScore: f.strictScore,
    calibratedScore: snapped,
    needsBoundaryReview,
    delta: Number((snapped - f.strictScore).toFixed(4)),
  };
}
