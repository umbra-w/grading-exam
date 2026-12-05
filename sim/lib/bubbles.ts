/**
 * 合成答题卡填涂区（灰度矩阵）。
 *
 * ── 为什么是"合成像素"而不是"拍一张照片" ────────────────────────────
 * OMR 的输入是灰度矩阵，不是照片。用合成矩阵可以在**不引入任何图像库、
 * 不依赖任何真实答卷**的前提下，精确控制每一个变量：
 * 涂了几个、涂得多深、有没有阴影、有没有斜照、纸上有没有铅笔灰。
 * 每个条件都能对应一个已知真值的样本，误差才可归因。
 *
 * 真值不是"我觉得应该是 B"，而是生成时写下的 `truth` —— 这是这套仿真
 * 能报出准确率的唯一前提。
 */

export interface BubbleRowSpec {
  /** 正确填涂的选项（空数组 = 空白未涂） */
  truth: readonly string[];
  /** 干扰性误涂（学生多涂的项，不含 truth） */
  strayMarks?: readonly string[];
  optionCount?: number;
  /** 涂点灰度：45 ≈ 2B 铅笔，120 ≈ 浅铅，170 ≈ 很淡（高于阈值的盲区） */
  inkGray?: number;
  /** 环境光增益：>0 左上偏暗，模拟拍照/扫描阴影 */
  shadow?: number;
  /** 像素噪声幅度 ±noise */
  noise?: number;
  /** 纸张底色（255=纯白，235≈偏灰纸） */
  paperGray?: number;
  rowHeight?: number;
  slotWidth?: number;
}

export interface BubbleRow {
  matrix: number[][];
  truth: string[];
  label: string;
}

const LETTERS = ['A', 'B', 'C', 'D', 'E', 'F'];

/** 确定性伪随机：同一 seed 永远同一张图，失败可复现 */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * 画一行气泡。
 *
 * 布局与 `detectBubbleMarks` 的切分假设一致：宽度均分成 optionCount 个槽，
 * 槽内 10% 内边距，纵向 10%~90%。气泡画在槽中心。
 */
export function renderBubbleRow(spec: BubbleRowSpec, seed = 1): BubbleRow {
  const optionCount = spec.optionCount ?? 4;
  const rowHeight = spec.rowHeight ?? 48;
  const slotWidth = spec.slotWidth ?? 56;
  const width = slotWidth * optionCount;
  const inkGray = spec.inkGray ?? 45;
  const paperGray = spec.paperGray ?? 255;
  const shadow = spec.shadow ?? 0;
  const noise = spec.noise ?? 0;
  const rng = mulberry32(seed);

  const marks = new Set<string>([...spec.truth, ...(spec.strayMarks ?? [])]);
  // 半径取槽位的 42%：`detectBubbleMarks` 的 isFilled 同时要求
  // 「区域内黑像素占比 ≥ 阈值」与「区域平均灰度 < 150」。后者意味着
  // 涂点必须覆盖区域 **40% 以上**才可能把均值拖到 150 以下 ——
  // 小于这个尺寸的气泡无论涂得多黑都会被判"未作答"。
  // 真实答题卡的气泡直径通常占题行高度的 60%~70%，用 0.42 才符合实物。
  const radius = Math.min(rowHeight, slotWidth) * 0.42;
  const cy = rowHeight / 2;

  const matrix: number[][] = [];
  for (let y = 0; y < rowHeight; y++) {
    const row: number[] = [];
    for (let x = 0; x < width; x++) {
      // 底纸 + 方向性阴影（左上更暗，右侧衰减）
      let v = paperGray - shadow * (1 - x / width) * (1 - y / rowHeight);
      for (let i = 0; i < optionCount; i++) {
        const label = LETTERS[i] ?? '?';
        const cx = i * slotWidth + slotWidth / 2;
        const d = Math.hypot(x - cx, y - cy);
        if (d <= radius) {
          if (marks.has(label)) {
            // 涂满：中心最深，边缘抗锯齿
            const edge = d / radius;
            const depth = 1 - 0.25 * edge * edge;
            v = Math.min(v, inkGray * depth + (1 - depth) * v);
          } else {
            // 未涂：印刷圆圈描边（很淡），真实答题卡不是纯白
            if (d > radius - 1.6 && d <= radius + 0.4) v = Math.min(v, paperGray - 25);
          }
        }
      }
      if (noise > 0) v += (rng() * 2 - 1) * noise;
      row.push(Math.max(0, Math.min(255, Math.round(v))));
    }
    matrix.push(row);
  }

  return { matrix, truth: [...spec.truth], label: describe(spec) };
}

function describe(spec: BubbleRowSpec): string {
  const parts: string[] = [];
  parts.push(spec.truth.length === 0 ? '空白' : `涂${spec.truth.join('')}`);
  if (spec.strayMarks?.length) parts.push(`多涂${spec.strayMarks.join('')}`);
  if ((spec.inkGray ?? 45) >= 150) parts.push('浅铅');
  if (spec.shadow) parts.push(`阴影${spec.shadow}`);
  if (spec.noise) parts.push(`噪声${spec.noise}`);
  if ((spec.paperGray ?? 255) < 250) parts.push('灰纸');
  return parts.join('·');
}

/** 把若干行拼成一页（行间留白），用于产出人眼可看的扫描件。
 *
 * 入参是**多张行矩阵**（`number[][][]`）：外层是行列表，每行是一张灰度图。 */
export function composePage(
  rows: readonly (readonly (readonly number[])[])[],
  gap = 14,
  margin = 20,
): number[][] {
  if (rows.length === 0) return [];
  const width = Math.max(...rows.map((r) => r[0]?.length ?? 0)) + margin * 2;
  const page: number[][] = [];
  for (let i = 0; i < margin; i++) page.push(new Array<number>(width).fill(250));
  for (const row of rows) {
    for (const line of row) {
      const padded = new Array<number>(width).fill(250);
      for (let x = 0; x < line.length; x++) padded[margin + x] = line[x]!;
      page.push(padded);
    }
    for (let g = 0; g < gap; g++) page.push(new Array<number>(width).fill(250));
  }
  for (let i = 0; i < margin; i++) page.push(new Array<number>(width).fill(250));
  return page;
}
