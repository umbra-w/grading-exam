/**
 * 双通道融合单测。
 *
 * 每条对应一种"看起来完全正常"的假分：
 *   1. 学生写「防卸」，VLM 输出「防御」→ 分数变高且无人察觉
 *   2. 涂改废字被 VLM 过滤掉 → 正常，不该误报
 *   3. 关键字符 OCR 低置信 → 必须人工看，不能自动填分
 */
import { describe, it, expect } from 'vitest';
import {
  alignTranscripts,
  fuseBlankTranscript,
  glyphSimilarity,
  keyCharsOf,
  type OcrToken,
} from '@shared/transcribe-fusion';

function tokens(text: string, prob = 0.9): OcrToken[] {
  return [...text].map((ch) => ({ char: ch, prob }));
}

const KEY = keyCharsOf('免疫防御');

describe('形近字', () => {
  it('已知混淆对返回高相似度', () => {
    expect(glyphSimilarity('卸', '御')).toBeGreaterThan(0);
    expect(glyphSimilarity('休', '体')).toBeGreaterThan(0);
    expect(glyphSimilarity('防', '防')).toBe(1);
    expect(glyphSimilarity('防', '肠')).toBe(0);
  });
});

describe('对齐', () => {
  it('相同文本全 match', () => {
    const ops = alignTranscripts('免疫防御', tokens('免疫防御'));
    expect(ops.every((o) => o.kind === 'match')).toBe(true);
  });

  it('替换保留为 sub（不是删+增）', () => {
    const ops = alignTranscripts('免疫防御', tokens('免疫防卸'));
    const subs = ops.filter((o) => o.kind === 'sub');
    expect(subs.length).toBe(1);
  });

  it('OCR 多出连续字 → ocr_only', () => {
    const ops = alignTranscripts('免疫防御', tokens('免疫防御若干只'));
    expect(ops.filter((o) => o.kind === 'ocr_only').length).toBeGreaterThanOrEqual(2);
  });
});

describe('融合判定', () => {
  it('★ VLM 把「防卸」改对成「防御」→ 回退 OCR 原文并标复核', () => {
    const fused = fuseBlankTranscript('1', '免疫防御', tokens('免疫防卸', 0.81), KEY);
    expect(fused.flags).toContain('SUSPECTED_AUTOCORRECT');
    expect(fused.text).toBe('免疫防卸'); // 回退 OCR，不许用被改对的文本
    expect(fused.confidence).toBeLessThan(0.5);
    expect(fused.requiresHumanCheck).toBe(true);
    expect(fused.note).toContain('疑似替学生改对');
  });

  it('两通道一致时采用 VLM 文本且不标复核', () => {
    const fused = fuseBlankTranscript('1', '免疫防御', tokens('免疫防御', 0.95), KEY);
    expect(fused.flags).not.toContain('SUSPECTED_AUTOCORRECT');
    expect(fused.text).toBe('免疫防御');
    expect(fused.requiresHumanCheck).toBe(false);
  });

  it('OCR 多出连续字（涂改废字）→ 保留 VLM 文本，只标 STRIKEOUT_FILTERED', () => {
    const fused = fuseBlankTranscript('1', '免疫防御', tokens('免疫防御若干只', 0.9), KEY);
    expect(fused.flags).toContain('STRIKEOUT_FILTERED');
    expect(fused.text).toBe('免疫防御');
    expect(fused.requiresHumanCheck).toBe(false);
  });

  it('关键字符 OCR 低置信 → LOW_VISUAL_CLARITY + 必须人工看', () => {
    const fused = fuseBlankTranscript('1', '免疫防御', tokens('免疫防御', 0.5), KEY);
    expect(fused.flags).toContain('LOW_VISUAL_CLARITY');
    expect(fused.requiresHumanCheck).toBe(true);
  });

  it('非关键字的冲突不判为改对（虚词误报不算）', () => {
    const key = keyCharsOf('正');
    const fused = fuseBlankTranscript('3a', '正相关', tokens('正相矣', 0.9), key);
    expect(fused.flags).not.toContain('SUSPECTED_AUTOCORRECT');
    expect(fused.text).toBe('正相关');
  });

  it('两通道全空 → 空转写 + 强制复核', () => {
    const fused = fuseBlankTranscript('1', '', [], KEY);
    expect(fused.flags).toContain('EMPTY_BOTH_CHANNELS');
    expect(fused.requiresHumanCheck).toBe(true);
    expect(fused.text).toBe('');
  });

  it('VLM 为空但 OCR 有字 → 采用 OCR（不丢信息）', () => {
    const fused = fuseBlankTranscript('1', '', tokens('免疫防御', 0.9), KEY);
    expect(fused.text).toBe('免疫防御');
  });
});
