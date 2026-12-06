/**
 * rubric 边界样本回归集 —— 用"自动生成的极端作答"逼出判定器的问题。
 *
 * 为什么单独成一套：真实 430 份只覆盖了常规写法。判分器真正翻车的地方是
 * 长尾：空白、全角、错别字、方向写反、只答一半、多写错误项、乱码。
 * 这些样本由规则生成（见 README 的样本表），每条都写明"期望对/期望错 + 理由"。
 *
 * 纪律：**期望值是人工按题干问法定的，不是从模型输出反推的**。
 * 从输出反推会让测试变成"记录当前行为"，失去回归意义。
 */
import { describe, it, expect } from 'vitest';
import { judgeBlank, judgeQuestion, type Rubric } from '@shared/grading-rubric';

const rubric: Rubric = {
  questionId: 'q20',
  version: 1,
  blankFullScore: 2,
  blanks: {
    '1': { type: 'fill', answer: '免疫防御' },
    '2': {
      type: 'explain',
      points: ['②<①', '③>②'],
      // 标准表述「比①组低」「比②组高」必须覆盖：
      // 上一版只收了"降低/高于②"，结果连官方标准答案的写法都判不出来。
      patterns: [
        ['比①组低', '比①低', '低于①', '减小', '降低', '变浅', '下降'],
        ['比②组高', '比②高', '高于②', '增大', '恢复', '接近正常', '无明显差异', '减小较少', '减小得少'],
      ],
      partialCredit: false,
    },
    '3a': { type: 'fill', answer: '正', acceptable: ['正相关'] },
    '3b': {
      type: 'fill',
      answer: '野生型小鼠和5-HT合成缺陷型小鼠',
      // 「和/与」两种连词都收：学生写法不做连词区分（实测 430 份里两种都有）
      acceptable: ['野生型与缺陷型小鼠', '野生型和缺陷型小鼠', '野生型小鼠和缺陷型小鼠', '野生型小鼠与缺陷型小鼠'],
      optionalModifiers: ['若干只', '等量', '标记过的', '各三只', '生理状态一致的'],
      forbidden: ['注射5-HT的缺陷型小鼠', '注射了生理盐水的野生型小鼠'],
    },
    '3c': { type: 'fill', answer: '肠道隐窝深度', forbidden: ['5-HT含量', '5-HT的含量'] },
    '4': { type: 'fill', answer: '神经-体液', acceptable: ['神经体液', '神经—体液'] },
  },
};

interface Case {
  blank: string;
  text: string;
  hit: boolean;
  why: string;
}

/* ---------------------------------------------------------------- 样本表 */

const CASES: Case[] = [
  // ── 空白类：不能判对，也不能崩
  { blank: '1', text: '', hit: false, why: '空白' },
  { blank: '1', text: '[未作答]', hit: false, why: '标记未作答' },
  { blank: '1', text: '[无法辨认]', hit: false, why: '无法辨认' },
  { blank: '1', text: '   ', hit: false, why: '纯空格' },
  { blank: '1', text: '　', hit: false, why: '全角空格' },

  // ── 全角/标点/空格：不影响语义
  { blank: '1', text: '免疫防御。', hit: true, why: '尾部句号' },
  { blank: '1', text: ' 免疫 防御 ', hit: true, why: '中间空格' },
  { blank: '1', text: '免疫防御，', hit: true, why: '尾部逗号' },
  { blank: '3a', text: '正。', hit: true, why: '答案带句号' },
  { blank: '4', text: '神经—体液', hit: true, why: '破折号等价' },
  { blank: '4', text: '神经体液', hit: true, why: '无连字符' },

  // ── 错别字：判错（不能替学生改对）
  { blank: '1', text: '免疫防卸', hit: false, why: '错别字（卸/御）' },
  { blank: '1', text: '免疫自御', hit: false, why: '错别字（自/防）' },
  { blank: '4', text: '休液', hit: false, why: '错别字（休/体）' },
  { blank: '3c', text: '肠道隐窝深渡', hit: false, why: '错别字（渡/度）' },

  // ── 同义表述：算对
  { blank: '3b', text: '野生型和缺陷型小鼠', hit: true, why: '省略 5-HT 合成' },
  { blank: '3b', text: '野生型小鼠和缺陷型小鼠', hit: true, why: 'acceptable 表' },
  { blank: '4', text: '神经调节和体液调节', hit: false, why: '改写但不是标准表述' },

  // ── 修饰词：不扣分
  { blank: '3b', text: '若干只野生型小鼠和5-HT合成缺陷型小鼠', hit: true, why: '修饰词白名单' },
  { blank: '3b', text: '等量野生型小鼠和5-HT合成缺陷型小鼠', hit: true, why: '等量' },
  { blank: '3b', text: '各三只野生型小鼠和5-HT合成缺陷型小鼠', hit: true, why: '各三只' },
  { blank: '3b', text: '标记过的野生型小鼠和5-HT合成缺陷型小鼠', hit: true, why: '标记过的' },

  // ── 多写错误项：判错（老师确认的口径）
  { blank: '1', text: '免疫自稳，防御', hit: false, why: '含错误项自稳' },
  { blank: '1', text: '免疫自稳、防御', hit: false, why: '含错误项自稳' },
  { blank: '3c', text: '5-HT含量、肠道隐窝深度', hit: false, why: '含错误项 5-HT 含量' },
  { blank: '3c', text: '肠道隐窝深度和5-HT含量', hit: false, why: '错误项在后' },
  { blank: '4', text: '体液', hit: false, why: '缺神经调节' },
  { blank: '4', text: '神经', hit: false, why: '缺体液调节' },
  { blank: '4', text: '神经-体液-免疫', hit: false, why: '多写免疫' },
  { blank: '4', text: '体液-神经-体液', hit: false, why: '多写且重复' },
  { blank: '3b', text: '注射5-HT的缺陷型小鼠', hit: false, why: 'forbidden 命中' },
  { blank: '3b', text: '注射了生理盐水的野生型小鼠', hit: false, why: '材料错' },

  // ── 方向写反：判错（本次实测高频错）
  { blank: '3a', text: '负', hit: false, why: '方向写反' },
  { blank: '3a', text: '负相关', hit: false, why: '方向写反（带无关词）' },
  { blank: '3a', text: '正相关', hit: true, why: '带无关词但方向对' },
  { blank: '3a', text: '负正', hit: false, why: '两个方向都写' },

  // ── 依据题：必须两个关系点
  { blank: '2', text: '②组比①组低，③组比②组高', hit: true, why: '标准表述' },
  { blank: '2', text: '②组深度减小，③组与①无明显差异', hit: true, why: '等价表述（恢复）' },
  { blank: '2', text: '未切断时减小，切断后减小得少', hit: true, why: '口语化等价' },
  { blank: '2', text: '③组接近正常，②组降低', hit: true, why: '词序不同' },
  { blank: '2', text: '②组深度减小', hit: false, why: '只答一个关系点' },
  { blank: '2', text: '③组比②组高', hit: false, why: '只答另一个关系点' },
  { blank: '2', text: 'SD 会损伤 ISC 并通过迷走神经发挥作用', hit: false, why: '复述题干结论，没给依据' },
  { blank: '2', text: '', hit: false, why: '空白' },

  // ── 乱码/符号/英文：判错且不崩
  { blank: '1', text: '???', hit: false, why: '乱码' },
  { blank: '1', text: '...', hit: false, why: '只有标点' },
  { blank: '1', text: 'abc', hit: false, why: '英文' },
  { blank: '1', text: '①②③', hit: false, why: '圈号' },
  { blank: '1', text: '免疫防御免疫防御免疫防御免疫防御', hit: false, why: '重复多写' },
  { blank: '1', text: '我不知道', hit: false, why: '明确不知道' },

  // ── 涂改/混合：判错或按最后写法
  { blank: '1', text: '免疫防御（划掉免疫自稳）', hit: false, why: '含涂改说明的混合文本' },
  { blank: '3c', text: '隐窝深度', hit: false, why: '缺"肠道"' },
  { blank: '3c', text: '肠道隐窝深度', hit: true, why: '标准答案' },
];

describe('rubric 边界样本（自动生成 + 人工定期望）', () => {
  it.each(CASES)('$blank 空：$why → $hit', ({ blank, text, hit, why }) => {
    const j = judgeBlank(blank, rubric.blanks[blank]!, text);
    expect({ hit: j.hit, why }).toEqual({ hit, why });
    // 判对必须有可追溯依据；判错必须给出人话理由
    if (j.hit) expect(j.matchedBy).not.toBe('');
    else expect(j.reason).not.toBe('');
  });
});

describe('边界样本的整题聚合', () => {
  it('全错卷得 0 分，且每个空都有理由', () => {
    const r = judgeQuestion(rubric, {
      '1': '免疫自稳，防御',
      '2': '②组深度减小',
      '3a': '负',
      '3b': '注射5-HT的缺陷型小鼠',
      '3c': '5-HT含量',
      '4': '体液',
    });
    expect(r.score).toBe(0);
    expect(r.judgments.every((j) => j.hit === false && j.reason.length > 0)).toBe(true);
  });

  it('满分卷得 12 分', () => {
    const r = judgeQuestion(rubric, {
      '1': '免疫防御',
      '2': '②组比①组低，③组比②组高',
      '3a': '正',
      '3b': '若干只野生型小鼠和5-HT合成缺陷型小鼠',
      '3c': '肠道隐窝深度',
      '4': '神经-体液',
    });
    expect(r.score).toBe(12);
  });

  it('样本表规模足够（防止有人把表删空后测试空转）', () => {
    expect(CASES.length).toBeGreaterThanOrEqual(50);
    // 对/错两类都要有，否则判定器只测了一个方向
    expect(CASES.some((c) => c.hit)).toBe(true);
    expect(CASES.filter((c) => !c.hit).length).toBeGreaterThanOrEqual(20);
  });
});
