/**
 * 等价表述挖掘单测。
 *
 * 要证明的三件事（都对着 430 份实测里的真实翻车）：
 *   1. 频次坍缩能把长尾写法压到少数几类，且按覆盖人数排序
 *   2. 反义硬锁真的拦得住「免疫自稳/免疫防御」「正/负」这类高相似度陷阱
 *   3. 未人工确认的候选不得进入判分
 */
import { describe, it, expect } from 'vitest';
import {
  approvedAcceptable,
  collapseWritings,
  coverageOf,
  hasPolarityConflict,
  mineCandidates,
  polarityConflictLabel,
  relationToAnswer,
} from '@shared/rubric-mining';

describe('频次坍缩', () => {
  it('归一化去重 + 按人数降序', () => {
    const writings = collapseWritings([
      { text: '免疫防御', paperKey: 'p1' },
      { text: ' 免疫防御 ', paperKey: 'p2' },
      { text: '免疫防御。', paperKey: 'p3' },
      { text: '免疫自稳，防御', paperKey: 'p4' },
      { text: '未作答', paperKey: 'p5' },
    ]);
    expect(writings[0]!.normalized).toBe('免疫防御');
    expect(writings[0]!.studentCount).toBe(3);
    expect(writings.map((w) => w.normalized)).not.toContain('未作答');
  });

  it('同一学生重复作答只算一次（按 paperKey 去重）', () => {
    const wills = collapseWritings([
      { text: '正', paperKey: 'p1' },
      { text: '正', paperKey: 'p1' },
    ]);
    expect(wills[0]!.studentCount).toBe(1);
  });

  it('保留样例与溯源，但有上限', () => {
    const answers = Array.from({ length: 10 }, (_, i) => ({ text: `正${i % 3}`, paperKey: `p${i}` }));
    const wills = collapseWritings(answers);
    expect(wills[0]!.examples.length).toBeLessThanOrEqual(3);
    expect(wills[0]!.samplePaperKeys.length).toBeLessThanOrEqual(5);
  });
});

describe('反义/互斥硬锁', () => {
  it('★ 免疫防御 vs 免疫自稳 判冲突（向量相似度 >0.9 的陷阱）', () => {
    expect(hasPolarityConflict('免疫防御', '免疫自稳')).toBe(true);
    expect(polarityConflictLabel('免疫防御', '免疫自稳')).toContain('防御');
  });

  it('★ 正相关 vs 负相关 判冲突', () => {
    expect(hasPolarityConflict('正', '负相关')).toBe(true);
  });

  it('升/降、有氧/无氧 判冲突', () => {
    expect(hasPolarityConflict('升高', '降低')).toBe(true);
    expect(hasPolarityConflict('有氧', '无氧')).toBe(true);
  });

  it('标准答案同时含两者时不冲突（如「神经-体液」）', () => {
    expect(hasPolarityConflict('神经-体液', '体液')).toBe(false);
  });

  it('同向表述不算冲突', () => {
    expect(hasPolarityConflict('免疫防御', '防御')).toBe(false);
    expect(hasPolarityConflict('正', '正相关')).toBe(false);
  });
});

describe('结构关系', () => {
  it('完全一致 / 包含 / 缺失 / 无关', () => {
    expect(relationToAnswer('免疫防御', '免疫防御')).toBe('exact');
    expect(relationToAnswer('免疫防御', '免疫自稳防御')).toBe('contains-answer');
    expect(relationToAnswer('野生型小鼠和5-HT合成缺陷型小鼠', '缺陷型小鼠')).toBe('missing-answer');
    expect(relationToAnswer('免疫防御', '肠道隐窝深度')).toBe('unrelated');
  });
});

describe('候选生成', () => {
  const writings = collapseWritings([
    { text: '免疫防御', paperKey: 'p1' },
    { text: '免疫防御', paperKey: 'p2' },
    { text: '免疫自稳', paperKey: 'p3' },
    { text: '免疫自稳，防御', paperKey: 'p4' },
    { text: '免疫防御功能下降', paperKey: 'p5' },
  ]);

  it('★ 反义候选被强制标为概念混淆，且带人话理由', () => {
    const cands = mineCandidates('1', '免疫防御', writings);
    const bad = cands.find((c) => c.normalizedText === '免疫自稳')!;
    expect(bad.polarityBlocked).toBe(true);
    expect(bad.suggestedVerdict).toBe('CONCEPT_CONFUSION');
    expect(bad.rationale).toContain('硬锁');
  });

  it('多写实义内容的候选建议判错', () => {
    const cands = mineCandidates('1', '免疫防御', writings);
    const extra = cands.find((c) => c.normalizedText === '免疫防御功能下降')!;
    expect(extra.suggestedVerdict).toBe('PARTIAL_OR_EXTRA_ERR');
  });

  it('含错误概念的多写候选优先被硬锁（进 forbidden 更保守）', () => {
    const cands = mineCandidates('1', '免疫防御', writings);
    const bad = cands.find((c) => c.normalizedText.includes('自稳'))!;
    expect(bad.polarityBlocked).toBe(true);
    expect(bad.suggestedVerdict).toBe('CONCEPT_CONFUSION');
  });

  it('★ 未人工确认前不进入判分（approvedAcceptable 为空）', () => {
    const cands = mineCandidates('1', '免疫防御', writings);
    expect(cands.every((c) => c.reviewState === 'staged')).toBe(true);
    expect(approvedAcceptable(cands)).toEqual([]);
  });

  it('人工通过后才可用，且 blocked 的即使通过也进不来', () => {
    const cands = mineCandidates('1', '免疫防御', writings).map((c) => ({ ...c, reviewState: 'approved' as const }));
    expect(approvedAcceptable(cands)).not.toContain('免疫自稳');
  });
});

describe('覆盖率', () => {
  it('前 N 条覆盖人次占比', () => {
    const cands = [{ studentCount: 10 }, { studentCount: 5 }, { studentCount: 1 }];
    expect(coverageOf(cands, 16, 2)).toBeCloseTo(15 / 16, 5);
    expect(coverageOf(cands, 0, 2)).toBe(0);
  });
});
