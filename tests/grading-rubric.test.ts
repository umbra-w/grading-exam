/**
 * rubric 与审计记录单测 —— 把"什么算对"和"凭什么给分"钉成可回归的规则。
 *
 * 覆盖本次真实遇到的：
 *  1. 多写错误项判错、只多修饰词判对
 *  2. 依据题必须两个关系点都命中，不给部分分
 *  3. 转写里判对却找不到依据 → 审计报错（不可追溯）
 *  4. 提交值与回读值不一致 → 审计报错
 */
import { describe, it, expect } from 'vitest';
import {
  judgeBlank,
  judgeQuestion,
  normalizeText,
  rubricHash,
  stripModifiers,
  validateRubric,
  type Rubric,
} from '@shared/grading-rubric';
import {
  filterRecords,
  isTrustworthy,
  toJsonl,
  validateAuditRecord,
  type GradeAuditRecord,
} from '@shared/grading-audit';

const rubric: Rubric = {
  questionId: 'q20',
  version: 1,
  blankFullScore: 2,
  blanks: {
    '1': { type: 'fill', answer: '免疫防御' },
    '2': {
      type: 'explain',
      points: ['②<①', '③>②'],
      patterns: [['减小', '降低', '变浅'], ['与①无明显差异', '接近正常', '减小较少', '高于②']],
      partialCredit: false,
    },
    '3a': { type: 'fill', answer: '正', acceptable: ['正相关'] },
    '3b': {
      type: 'fill',
      answer: '野生型小鼠和5-HT合成缺陷型小鼠',
      acceptable: ['野生型与缺陷型小鼠'],
      optionalModifiers: ['若干只', '等量', '标记过的', '各三只'],
      forbidden: ['注射5-HT的缺陷型小鼠'],
    },
    '3c': { type: 'fill', answer: '肠道隐窝深度', forbidden: ['5-HT含量'] },
    '4': { type: 'fill', answer: '神经-体液', acceptable: [] },
  },
};

describe('归一化与修饰词', () => {
  it('全角/空白/破折号归一', () => {
    expect(normalizeText(' 神 经—体 液 ')).toBe('神经-体液');
    expect(normalizeText('正。')).toBe('正');
  });
  it('去修饰词', () => {
    expect(stripModifiers('若干只野生型小鼠和5-HT合成缺陷型小鼠', ['若干只'])).toBe('野生型小鼠和5-HT合成缺陷型小鼠');
  });
});

describe('fill 判定', () => {
  it('标准答案 / 等价表述 / 修饰词都算对', () => {
    expect(judgeBlank('1', rubric.blanks['1']!, '免疫防御').hit).toBe(true);
    expect(judgeBlank('3a', rubric.blanks['3a']!, '正相关').matchedBy).toContain('acceptable');
    expect(judgeBlank('3b', rubric.blanks['3b']!, '若干只野生型小鼠和5-HT合成缺陷型小鼠').matchedBy).toBe('modifier');
  });

  it('多写错误项算错（老师确认的口径）', () => {
    const j = judgeBlank('1', rubric.blanks['1']!, '免疫自稳，防御');
    expect(j.hit).toBe(false);
    expect(j.reason).toContain('多写');
  });

  it('forbidden 出现即错', () => {
    expect(judgeBlank('3c', rubric.blanks['3c']!, '5-HT含量、肠道隐窝深度').hit).toBe(false);
    expect(judgeBlank('3b', rubric.blanks['3b']!, '注射5-HT的缺陷型小鼠').hit).toBe(false);
  });

  it('空白算错', () => {
    expect(judgeBlank('1', rubric.blanks['1']!, '').hit).toBe(false);
    expect(judgeBlank('1', rubric.blanks['1']!, '[未作答]').hit).toBe(false);
  });
});

describe('explain 判定', () => {
  it('两个关系点都命中才算对', () => {
    const j = judgeBlank('2', rubric.blanks['2']!, '②组深度减小，③组与①无明显差异');
    expect(j.hit).toBe(true);
    expect(j.matchedBy).toContain('points');
  });

  it('只命中一个关系点 → 0 分（不给部分分）', () => {
    const j = judgeBlank('2', rubric.blanks['2']!, '②组深度减小，仅此而已');
    expect(j.hit).toBe(false);
    expect(j.reason).toContain('未同时命中');
  });

  it('rubric 配置错（points 与 patterns 数不一致）必须显式报错', () => {
    const bad = { type: 'explain' as const, points: ['a', 'b'], patterns: [['x']] };
    expect(judgeBlank('2', bad, 'x').reason).toContain('配置错误');
  });
});

describe('整题与校验', () => {
  it('逐空累计，论述题不在此判', () => {
    const r = judgeQuestion(rubric, {
      '1': '免疫防御', '2': '②组减小，③组与①无明显差异', '3a': '正', '3b': '若干只野生型小鼠和5-HT合成缺陷型小鼠', '3c': '肠道隐窝深度', '4': '神经-体液',
    });
    expect(r.judgments).toHaveLength(6);
    expect(r.score).toBe(12);
  });

  it('空标准答案必须报错（否则整题全错）', () => {
    const bad: Rubric = { questionId: 'q', version: 1, blankFullScore: 2, blanks: { a: { type: 'fill', answer: '' } } };
    expect(validateRubric(bad).some((i) => i.level === 'error' && i.message.includes('标准答案'))).toBe(true);
  });

  it('version 必须递增的整数', () => {
    const bad: Rubric = { ...rubric, version: 0 };
    expect(validateRubric(bad).some((i) => i.blankId === '' && i.message.includes('version'))).toBe(true);
  });

  it('哈希对内容敏感，版本变化即变', () => {
    const h1 = rubricHash(rubric);
    const h2 = rubricHash({ ...rubric, version: 2 });
    const h3 = rubricHash({ ...rubric, blanks: { ...rubric.blanks, '1': { type: 'fill', answer: '免疫自稳' } } });
    expect(h1).not.toBe(h2);
    expect(h1).not.toBe(h3);
  });
});

function baseRecord(over: Partial<GradeAuditRecord> = {}): GradeAuditRecord {
  return {
    id: 'q20|p1|2026-12-06T13:00:00Z',
    questionId: 'q20',
    paperKey: 'p1',
    rubricVersion: 1,
    rubricHash: rubricHash(rubric),
    promptVersion: '2.0.0',
    model: 'deepseek-flash',
    imageHash: 'abc',
    transcripts: { '1': '免疫防御' },
    judgments: [{ blankId: '1', hit: true, matchedBy: 'answer', reason: '' }],
    modelScore: 2,
    ruleScore: 2,
    finalScore: 2,
    mode: 'auto-prefill',
    humanOverride: null,
    submittedValue: 2,
    readbackValue: 2,
    createdAt: '2026-12-06T13:00:00Z',
    ...over,
  };
}

describe('审计记录', () => {
  it('正常记录可采信', () => {
    expect(validateAuditRecord(baseRecord())).toEqual([]);
    expect(isTrustworthy(baseRecord())).toBe(true);
  });

  it('判对但没有依据 → 不可追溯', () => {
    const r = baseRecord({ judgments: [{ blankId: '1', hit: true, matchedBy: '', reason: '' }] });
    expect(validateAuditRecord(r).some((i) => i.message.includes('不可追溯'))).toBe(true);
    expect(isTrustworthy(r)).toBe(false);
  });

  it('判定对应的空没有转写字 → 报错', () => {
    const r = baseRecord({ judgments: [{ blankId: '9', hit: false, matchedBy: '', reason: '' }] });
    expect(validateAuditRecord(r).some((i) => i.message.includes('没有转写'))).toBe(true);
  });

  it('提交值与回读值不一致 → 报错', () => {
    const r = baseRecord({ submittedValue: 2, readbackValue: 3 });
    expect(validateAuditRecord(r).some((i) => i.message.includes('回读值'))).toBe(true);
    expect(isTrustworthy(r)).toBe(false);
  });

  it('人工改分必须写理由', () => {
    const r = baseRecord({ humanOverride: { score: 4, reason: '', operator: 't', at: '2026-12-06T14:00:00Z' }, finalScore: 4 });
    expect(validateAuditRecord(r).some((i) => i.message.includes('理由'))).toBe(true);
  });

  it('assist-only 或有人工修正的记录不自动采信', () => {
    expect(isTrustworthy(baseRecord({ mode: 'assist-only' }))).toBe(false);
    expect(isTrustworthy(baseRecord({ humanOverride: { score: 4, reason: '学生答对', operator: 't', at: 'x' }, finalScore: 4 }))).toBe(false);
  });

  it('JSONL 一键导出，可按题过滤', () => {
    const records = [baseRecord(), baseRecord({ id: 'q21|p2|x', questionId: 'q21' }), baseRecord({ humanOverride: { score: 4, reason: 'x', operator: 't', at: 'x' }, finalScore: 4 })];
    expect(toJsonl(records).trim().split('\n')).toHaveLength(3);
    expect(filterRecords(records, { questionId: 'q20' })).toHaveLength(2);
    expect(filterRecords(records, { overriddenOnly: true })).toHaveLength(1);
  });
});
