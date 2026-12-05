/**
 * 场景 S2：整卷流水线仿真（30 份答卷 × 12 题）。
 *
 * 覆盖：分流计划 → 客观题本地比对 → 主观题取模型结果 → 成绩行 →
 * 粘贴录入校验 → 整卷汇总 → Markdown 导出。
 *
 * 断言的口径是"**误差可归因**"：客观题逐题必须等于独立记账值，
 * 主观题必须等于 mock 模型给的分，任何一处对不上都说明流水线自己改了分数。
 */
import { describe, expect, it } from 'vitest';
import { aggregatePaper } from '../../src/main/io/paper';
import { buildMarkdown } from '../../src/main/io/export';
import { buildScoreLine, gradeSubmissionPure, planGrading } from '../../src/renderer/grade-pipeline';
import { parseScoresText } from '../../src/renderer/paper-entry';
import type { ScoreSheet } from '../../src/renderer/paper-entry';
import { makeStudents, mathPaper, mockAiResults } from '../../sim/lib/papers';

const PAPER = mathPaper();
const STUDENTS = makeStudents(PAPER, 30, { seed: 7, correctRate: 0.72, injectHostile: true });
const NOW = 1_800_000_000_000;

describe('S2 整卷流水线仿真', () => {
  it('分流通路：客观题走本地、主观题走 AI、缺答案走"无法判分"', () => {
    const s = STUDENTS[0]!;
    const plan = planGrading(s.submission, PAPER.questions);
    const byMethod = plan.items.reduce<Record<string, number>>((acc, it) => {
      acc[it.method] = (acc[it.method] ?? 0) + 1;
      return acc;
    }, {});
    console.log('[S2] 分流统计：', JSON.stringify(byMethod));
    expect(plan.items).toHaveLength(PAPER.questions.length);
    expect(byMethod.objective).toBe(10); // 8 选择 + 2 填空
    expect(byMethod.ai).toBe(2); // 2 道主观题

    const missing = STUDENTS.find((x) => x.flags.includes('missing_answer'));
    if (!missing) throw new Error('仿真数据缺少 missing_answer 样本');
    const mplan = planGrading(missing.submission, PAPER.questions);
    expect(mplan.items.find((i) => i.questionId === 'q3')?.method).toBe('ungradeable');
  });

  it('客观题逐题对账：除"带单位"外不允许任何差异', () => {
    interface Diff {
      name: string;
      qid: string;
      got: number;
      want: number;
      text: string;
    }
    const diffs: Diff[] = [];
    for (const s of STUDENTS) {
      const ai = mockAiResults(PAPER, s);
      const outcome = gradeSubmissionPure(s.submission, PAPER.questions, ai, NOW);
      for (const q of PAPER.questions) {
        if (q.type !== 'choice' && q.type !== 'fill') continue;
        const text = s.submission.answers.find((a) => a.questionId === q.questionId)?.text ?? '';
        const rough =
          q.type === 'choice'
            ? text.trim().toUpperCase()
            : text
                .replace(/[０-９．]/g, (c) => String.fromCharCode(c.codePointAt(0)! - 0xfee0))
                .replace(/\s*(cm|kg|元|分)\s*$/i, '')
                .replace(/\s+/g, '');
        const want = rough === (q.referenceAnswer ?? '') ? q.fullScore : 0;
        const got = outcome.result.details.find((d) => d.questionId === q.questionId)!.score;
        if (got !== want) diffs.push({ name: s.name, qid: q.questionId, got, want, text });
      }
    }
    console.log(`[S2] 逐题对账：差异 ${diffs.length} 处（共 ${STUDENTS.length * 10} 题次）`);
    for (const d of diffs.slice(0, 6)) {
      console.log(`   ${d.name} ${d.qid} 答「${d.text}」得到 ${d.got}，应得 ${d.want}`);
    }
    const unexpected = diffs.filter((d) => !/\d\s*(cm|kg|元|分)\s*$/i.test(d.text));
    expect(unexpected).toHaveLength(0);
  });

  it('主观题分数必须原样来自模型结果，流水线不得二次加工', () => {
    for (const s of STUDENTS.slice(0, 10)) {
      const ai = mockAiResults(PAPER, s);
      const outcome = gradeSubmissionPure(s.submission, PAPER.questions, ai, NOW);
      for (const [qid, grade] of ai) {
        const d = outcome.result.details.find((x) => x.questionId === qid);
        expect(d, `缺少 ${qid}`).toBeDefined();
        expect(d!.score).toBe(grade.score);
        expect(d!.local).toBe(false);
      }
      const total = outcome.result.details.reduce((sum, d) => sum + d.score, 0);
      expect(outcome.result.total).toBeCloseTo(total, 10);
      expect(outcome.result.fullTotal).toBe(PAPER.fullTotal);
    }
  });

  it('AI 调用失败：不得静默记 0 分，必须标"未评分"且在成绩行留空', () => {
    const s = STUDENTS[0]!;
    const ai = mockAiResults(PAPER, s, { omitFor: new Set([s.id]) });
    const outcome = gradeSubmissionPure(s.submission, PAPER.questions, ai, NOW);
    expect(outcome.missingAi).toHaveLength(2);

    for (const qid of outcome.missingAi) {
      const d = outcome.result.details.find((x) => x.questionId === qid)!;
      expect(d.score).toBe(0);
      expect(d.confidence).toBe(0);
      expect(d.reviewRequested).toBe(true);
    }

    const cells = buildScoreLine(outcome.result, PAPER.questions).split(',');
    expect(cells).toHaveLength(2 + PAPER.questions.length);
    expect(cells[2 + 10]).toBe('');
    expect(cells[2 + 11]).toBe('');
  });

  it('成绩行能被粘贴录入器原样解析回来（回填不制造新错误）', () => {
    const lines: string[] = [];
    for (const s of STUDENTS) {
      const ai = mockAiResults(PAPER, s);
      const outcome = gradeSubmissionPure(s.submission, PAPER.questions, ai, NOW);
      lines.push(buildScoreLine(outcome.result, PAPER.questions));
    }
    const sheet: ScoreSheet = { questions: PAPER.questions };
    const parsed = parseScoresText(lines.join('\n'), sheet);
    console.log(
      `[S2] 回填解析：接受 ${parsed.students.length}/${STUDENTS.length}，错误 ${parsed.errors.length}，警告 ${parsed.warnings.length}`,
    );
    if (parsed.errors.length) console.log('  前 3 条错误：', parsed.errors.slice(0, 3));
    expect(parsed.students.length).toBe(STUDENTS.length);
    expect(parsed.errors).toHaveLength(0);
  });

  it('整卷汇总：人数、及格率、分箱、题型分层都必须与输入一致', () => {
    const results = STUDENTS.map((s) => {
      const ai = mockAiResults(PAPER, s);
      return gradeSubmissionPure(s.submission, PAPER.questions, ai, NOW).result;
    });
    const report = aggregatePaper({
      paperId: PAPER.paperId,
      paperTitle: PAPER.title,
      results,
      questionsMeta: PAPER.questions.map((q) => ({
        questionId: q.questionId,
        type: q.type,
        fullScore: q.fullScore,
      })),
      now: () => NOW,
    });

    console.log(
      `[S2] 汇总：n=${report.stats.count} 均分=${report.stats.average?.toFixed(2)} 及格率=${report.stats.passRate?.toFixed(3)} 分箱=${JSON.stringify(report.stats.distribution)}`,
    );
    expect(report.stats.count).toBe(STUDENTS.length);
    const bucketSum = report.stats.distribution.reduce((s, b) => s + b.count, 0);
    expect(bucketSum).toBe(STUDENTS.length);

    const md = buildMarkdown(report);
    expect(md).toContain(PAPER.title);
    expect(md.length).toBeGreaterThan(500);
  });

  it('已知盲区：越界分数（99/15）不被截断，会直接把总分顶穿满分', () => {
    const s = STUDENTS[1]!;
    const ai = mockAiResults(PAPER, s, { outOfRangeFor: new Set([s.id]), outOfRangeScore: 99 });
    const outcome = gradeSubmissionPure(s.submission, PAPER.questions, ai, NOW);
    const overflow = outcome.result.total - outcome.result.fullTotal;
    console.log(
      `[S2] 越界：total=${outcome.result.total} fullTotal=${outcome.result.fullTotal} 超出=${overflow}`,
    );
    // 现状：gradeSubmissionPure 直接采用 grade.score，不做 [0, fullScore] 夹取
    expect(overflow).toBeGreaterThan(0);
  });

  it('已知盲区：填空答案带单位（"3.5 cm"）被判 0 分，答对却失分', () => {
    // normalizeAnswer 只做全角/空白/标点/大小写归一，**不去单位**；
    // "3.5 cm" 与标准答案 "3.5" 被判为不一致，且 verdict 是 wrong 而不是 suspect ——
    // 不进复核队列，教师从成绩单上看不出这是误判。
    const sub = {
      id: 'sim-unit',
      name: '单位样本',
      examNo: 'U001',
      answers: [
        { questionId: 'q9', text: '3.5 cm' },
        { questionId: 'q10', text: '４２' }, // 全角数字：归一化层应吃掉
      ],
    };
    const outcome = gradeSubmissionPure(sub, PAPER.questions, new Map(), NOW);
    const q9 = outcome.result.details.find((d) => d.questionId === 'q9')!;
    const q10 = outcome.result.details.find((d) => d.questionId === 'q10')!;
    console.log(`[S2] 单位/全角：q9「3.5 cm」=${q9.score} 分，q10「４２」=${q10.score} 分`);
    expect(q9.score).toBe(0); // 现状：带单位被判错
    expect(q10.score).toBe(5); // 全角数字已被正确处理
  });
});
