/**
 * rubric 生成与歧义探针单测。
 *
 * 重点证明"能抓出会让人按错误口径判整题的歧义"，而不是"能生成 rubric"。
 */
import { describe, it, expect } from 'vitest';
import type { Rubric } from '@shared/grading-rubric';
import {
  applyAmbiguityPatch,
  auditGeneratedRubric,
  blankScoreOf,
  checkSlotConservation,
  parseBlankSlots,
} from '@shared/rubric-generator';

const base: Rubric = {
  questionId: 'q20',
  version: 1,
  blankFullScore: 2,
  blanks: {
    '1': { type: 'fill', answer: '免疫防御' },
    '3b': { type: 'fill', answer: '野生型小鼠和5-HT合成缺陷型小鼠' },
    '4': { type: 'fill', answer: '神经-体液' },
  },
};

describe('槽位解析', () => {
  it('下划线 / 子问 / 圈号都能数', () => {
    expect(parseBlankSlots('(1)____ (2)____')).toBe(2);
    expect(parseBlankSlots('（1）（2）（3）')).toBe(3);
    expect(parseBlankSlots('①②③④')).toBe(4);
  });

  it('同一空被两种写法重复计数时取最大值（不是相加）', () => {
    expect(parseBlankSlots('(1)____')).toBe(1);
  });
});

describe('槽位守恒', () => {
  it('空数量不一致必须报错（否则整题判分错位）', () => {
    const issues = checkSlotConservation(base, 5);
    expect(issues.join('|')).toContain('数量不一致');
  });

  it('分值合计不符必须报错', () => {
    const r = { ...base, declaredTotalScore: 12 };
    expect(checkSlotConservation(r, 3).join('|')).toContain('各空合计 6 分');
  });

  it('blankScores 覆盖生效', () => {
    const r: Rubric = { ...base, blankScores: { '3b': 4 } };
    expect(blankScoreOf(r, '3b')).toBe(4);
    expect(blankScoreOf(r, '1')).toBe(2);
  });
});

describe('五类歧义探针', () => {
  it('★ 多关系点空：漏一点给不给分没写死', () => {
    const r: Rubric = {
      ...base,
      blanks: {
        '2': {
          type: 'explain',
          points: ['②<①', '③>②'],
          patterns: [['减小'], ['高于']],
        },
      },
    };
    const out = auditGeneratedRubric({ rubric: r });
    expect(out.map((a) => a.kind)).toContain('MULTI_POINT_PARTIAL_CREDIT');
    expect(out[0]!.quickOptions.length).toBe(2);
  });

  it('★ 并列连词：缺一不可还是任答其一', () => {
    const out = auditGeneratedRubric({ rubric: base });
    const conj = out.find((a) => a.kind === 'CONJUNCTION_AND_OR');
    expect(conj).toBeTruthy();
    expect(conj!.blankId).toBe('3b');
  });

  it('开放表述必须转 essay（确定性规则判不了）', () => {
    const r: Rubric = { ...base, blanks: { a: { type: 'fill', answer: '合理即可' } } };
    const out = auditGeneratedRubric({ rubric: r });
    expect(out.map((a) => a.kind)).toContain('OPEN_ENDED_PHRASE');
  });

  it('方向词无主语要提醒（实测写反方向的来源）', () => {
    const r: Rubric = { ...base, blanks: { a: { type: 'fill', answer: '减小' } } };
    const out = auditGeneratedRubric({ rubric: r });
    expect(out.map((a) => a.kind)).toContain('PRONOUN_DIRECTION_VAGUE');
  });

  it('分值不确定', () => {
    const out = auditGeneratedRubric({ rubric: base, declaredTotalScore: 12 });
    expect(out.map((a) => a.kind)).toContain('SCORE_ALLOCATION_UNCERTAIN');
  });

  it('干净的 rubric 不产生任何提示', () => {
    const r: Rubric = {
      questionId: 'q',
      version: 1,
      blankFullScore: 2,
      blanks: { a: { type: 'fill', answer: '正' }, b: { type: 'fill', answer: '免疫防御' } },
    };
    expect(auditGeneratedRubric({ rubric: r })).toEqual([]);
  });
});

describe('一键修正', () => {
  it('★ 修改 rubric 必须递增版本（否则审计指向旧口径）', () => {
    const out = auditGeneratedRubric({ rubric: base });
    const conj = out.find((a) => a.kind === 'CONJUNCTION_AND_OR')!;
    const patched = applyAmbiguityPatch(base, conj.blankId, conj.quickOptions[1]!.patch);
    expect(patched.version).toBe(base.version + 1);
    expect((patched.blanks['3b'] as { acceptable?: string[] }).acceptable).toEqual(
      expect.arrayContaining(['野生型小鼠']),
    );
  });

  it('未知 blankId 不改动', () => {
    expect(applyAmbiguityPatch(base, 'nope', {})).toBe(base);
  });
});
