/**
 * 双通道转写融合（Q1）—— 用本机判别式 OCR 给 VLM 的"替学生改对"踩刹车。
 *
 * 问题：生成式 VLM 的文本解码器会用学科先验覆盖视觉证据。学生写「防卸」「休液」，
 * VLM 顺手输出「防御」「体液」——分数变高、错字消失，且**看起来完全正常**。
 * 判别式 OCR（CTC/SVTR）按视觉帧独立解码，没有跨词先验：学生写错字它就输出错字
 * 或低置信度，绝不脑补；但它不擅长处理涂改线与二维公式。
 *
 * 本模块只做**可确定的仲裁**，不引入新模型：
 *   · 字符级对齐（Needleman-Wunsch）
 *   · 关键术语字集冲突检测 → 疑似自动纠正（SUSPECTED_AUTOCORRECT）
 *   · 涂改块识别 → 保留 VLM 文本（涂改线本就该被过滤）
 *   · 关键字符低置信 → 强制人工看
 *
 * 纪律：一旦疑似"替学生改对"，**回退到 OCR 原字**进入判定（必判错或触发复核），
 * 绝不放行假满分。
 *
 * 边界：VLM 调用与 OCR 推理都是薄绑定（一个走网络、一个走 onnxruntime），
 * 本模块只吃它们输出的文本/令牌。
 */

export interface OcrToken {
  char: string;
  /** 0..1，CTC 帧峰值概率 */
  prob: number;
  /** 可选：包围盒，供调试与可视化 */
  box?: [number, number, number, number];
}

export type TranscriptFlag =
  | 'SUSPECTED_AUTOCORRECT'
  | 'STRIKEOUT_FILTERED'
  | 'LOW_VISUAL_CLARITY'
  | 'EMPTY_BOTH_CHANNELS';

export interface FusedBlankTranscript {
  blankId: string;
  /** 送下游 rubric 判定的保守文本 */
  text: string;
  vlmRaw: string;
  ocrRaw: string;
  confidence: number;
  flags: TranscriptFlag[];
  requiresHumanCheck: boolean;
  /** 人话说明，进审计记录 */
  note: string;
}

type AlignOp =
  | { kind: 'match'; vlmChar: string; ocrToken: OcrToken }
  | { kind: 'sub'; vlmChar: string; ocrToken: OcrToken }
  | { kind: 'vlm_only'; vlmChar: string }
  | { kind: 'ocr_only'; ocrToken: OcrToken };

/** 形近字表（常见手写混淆）——只收录会影响判分方向的字 */
const GLYPH_CONFUSIONS: ReadonlyArray<readonly [string, string]> = [
  ['卸', '御'],
  ['休', '体'],
  ['己', '已'],
  ['未', '末'],
  ['子', '孑'],
  ['土', '士'],
  ['天', '夭'],
  ['日', '曰'],
  ['自', '白'],
  ['防', '房'],
];

/** 两字是否形近（双向） */
export function glyphSimilarity(a: string, b: string): number {
  if (a === b) return 1;
  for (const [x, y] of GLYPH_CONFUSIONS) {
    if ((a === x && b === y) || (a === y && b === x)) return 0.7;
  }
  // 同部首/同结构无法在纯逻辑里可靠判断，保守返回 0
  return 0;
}

/**
 * 字符级对齐（Needleman-Wunsch，简单打分：match=2, sub=0, gap=-1）。
 *
 * 为什么不用最长公共子序列：替换（学生写错字）是我们最关心的信号，
 * LCS 会把替换拆成"删+增"，丢失"同一个位置上的两个不同字"这个事实。
 */
export function alignTranscripts(vlmText: string, ocrTokens: readonly OcrToken[]): AlignOp[] {
  const a = [...vlmText];
  const b = ocrTokens;
  const n = a.length;
  const m = b.length;
  const score: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = 1; i <= n; i++) score[i]![0] = -i;
  for (let j = 1; j <= m; j++) score[0]![j] = -j;

  for (let i = 1; i <= n; i++) {
    for (let j = 1; j <= m; j++) {
      const diag = score[i - 1]![j - 1]! + (a[i - 1] === b[j - 1]!.char ? 2 : 0);
      const up = score[i - 1]![j]! - 1;
      const left = score[i]![j - 1]! - 1;
      score[i]![j] = Math.max(diag, up, left);
    }
  }

  const ops: AlignOp[] = [];
  let i = n;
  let j = m;
  while (i > 0 || j > 0) {
    if (i > 0 && j > 0 && score[i]![j] === score[i - 1]![j - 1]! + (a[i - 1] === b[j - 1]!.char ? 2 : 0)) {
      const vlmChar = a[i - 1]!;
      const ocrToken = b[j - 1]!;
      ops.push(vlmChar === ocrToken.char ? { kind: 'match', vlmChar, ocrToken } : { kind: 'sub', vlmChar, ocrToken });
      i -= 1;
      j -= 1;
    } else if (i > 0 && score[i]![j] === score[i - 1]![j]! - 1) {
      ops.push({ kind: 'vlm_only', vlmChar: a[i - 1]! });
      i -= 1;
    } else {
      ops.push({ kind: 'ocr_only', ocrToken: b[j - 1]! });
      j -= 1;
    }
  }
  return ops.reverse();
}

/**
 * 融合一个空的转写。
 *
 * @param rubricKeyChars 该空标准答案（含 acceptable）里的核心字集。
 *   只有这些字上的冲突才算"替学生改对"——普通虚词冲突不算。
 */
export function fuseBlankTranscript(
  blankId: string,
  vlmText: string,
  ocrTokens: readonly OcrToken[],
  rubricKeyChars: ReadonlySet<string>,
): FusedBlankTranscript {
  const ocrText = ocrTokens.map((t) => t.char).join('');
  const flags: TranscriptFlag[] = [];

  if (!vlmText.trim() && !ocrText.trim()) {
    return {
      blankId,
      text: '',
      vlmRaw: vlmText,
      ocrRaw: ocrText,
      confidence: 0,
      flags: ['EMPTY_BOTH_CHANNELS'],
      requiresHumanCheck: true,
      note: '两个通道都没读出内容',
    };
  }

  const ops = alignTranscripts(vlmText, ocrTokens);
  let minKeyCharProb = 1;
  let suspectedFix = false;

  // 连续 OCR 独有字 >=2 视为涂改/划掉的废字（VLM 已过滤，保留 VLM 文本）
  let ocrOnlyRun = 0;
  for (const op of ops) {
    if (op.kind === 'ocr_only') {
      ocrOnlyRun += 1;
      if (ocrOnlyRun >= 2 && !flags.includes('STRIKEOUT_FILTERED')) flags.push('STRIKEOUT_FILTERED');
    } else {
      ocrOnlyRun = 0;
    }

    if (op.kind === 'sub' && rubricKeyChars.has(op.vlmChar)) {
      // VLM 给出了标准答案里的关键汉字，而 OCR 看到了别的字：
      // OCR 有一定把握（>=0.6）或两字形近 → 判定为"替学生改对"
      if (op.ocrToken.prob >= 0.6 || glyphSimilarity(op.vlmChar, op.ocrToken.char) >= 0.5) {
        suspectedFix = true;
        flags.push('SUSPECTED_AUTOCORRECT');
      }
    }
    if (op.kind === 'match' && rubricKeyChars.has(op.vlmChar)) {
      minKeyCharProb = Math.min(minKeyCharProb, op.ocrToken.prob);
    }
  }

  if (minKeyCharProb < 0.65) flags.push('LOW_VISUAL_CLARITY');

  const requiresHumanCheck =
    suspectedFix || flags.includes('LOW_VISUAL_CLARITY') || flags.includes('EMPTY_BOTH_CHANNELS');

  return {
    blankId,
    // ★ 核心纪律：疑似改对时回退 OCR 原字（必判错或触发复核），绝不放过假满分。
    //   VLM 没读出内容时也采用 OCR —— 两个通道都不用时等于把学生的字丢了。
    text: suspectedFix || !vlmText.trim() ? ocrText : vlmText,
    vlmRaw: vlmText,
    ocrRaw: ocrText,
    confidence: suspectedFix ? 0.35 : Number(Math.min(0.98, minKeyCharProb).toFixed(2)),
    flags: [...new Set(flags)],
    requiresHumanCheck,
    note: suspectedFix
      ? `VLM 输出「${vlmText}」与 OCR「${ocrText}」在关键术语上冲突，疑似替学生改对，已回退 OCR 原文`
      : '两通道无关键冲突',
  };
}

/** 从标准答案里抽核心字集（去重、去标点） */
export function keyCharsOf(...answers: readonly string[]): Set<string> {
  const set = new Set<string>();
  for (const a of answers) {
    for (const ch of a) {
      if (/[\u4e00-\u9fa5A-Za-z0-9]/.test(ch)) set.add(ch);
    }
  }
  return set;
}
