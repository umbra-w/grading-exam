import { describe, expect, it } from 'vitest';
import {
  applyManualScore,
  confirmDetail,
  createEmptySheet,
  formatAnswerSheetExample,
  gradeExamSheet,
  gradeObjectiveQuestion,
  groupQuestions,
  isObjectiveType,
  parseAnswerSheetCsv,
  parseChoiceAnswer,
  parseCsvLine,
  rankResults,
  roundScore,
  safeFileName,
  toExamSummary,
  validateArchive,
  validateExam,
} from '../src/shared/exam';
import {
  YONGZHOU_2024_BIO_EXAM_ID,
  buildYongzhou2024BioExam,
} from '../src/shared/biology-yongzhou2024';
import { buildMarkdown, buildWorkbookRows, lowConfidenceStudents } from '../src/main/io/export';
import { aggregatePaper } from '../src/main/io/paper';
import type {
  AnswerSheet,
  GradeResult,
  ExamArchive,
  ExamDefinition,
  ExamQuestion,
  GradingDetail,
  StudentResult,
} from '../src/shared/types';

/* ---------------------------------------------------------------- 工厂 */

function mkExam(questions: ExamQuestion[]): ExamDefinition {
  return {
    id: 'T-1',
    title: '测试试卷',
    subject: '生物学',
    fullScore: questions.reduce((s, q) => s + q.fullScore, 0),
    questions,
    createdAt: 1,
    updatedAt: 1,
  };
}


function mkGrade(p: Partial<GradeResult> = {}): GradeResult {
  return {
    score: 0,
    comment: '',
    hitPoints: [],
    missedPoints: [],
    confidence: 0,
    reviewRequested: false,
    warnings: [],
    promptVersion: 'test',
    promptHash: 'test',
    ...p,
  };
}

const Q_SINGLE: ExamQuestion = {
  questionId: '1', label: '1', index: 1, type: 'choice', fullScore: 2, referenceAnswer: 'B',
};
const Q_MULTI: ExamQuestion = {
  questionId: '13', label: '13', index: 2, type: 'choice', fullScore: 4, referenceAnswer: 'AC', partialScore: 2,
};
const Q_SHORT: ExamQuestion = {
  questionId: '17-1', label: '17(1)', parent: '17', index: 3, type: 'short', fullScore: 2,
  referenceAnswer: '叶绿体类囊体薄膜',
};
const Q_SHORT2: ExamQuestion = {
  questionId: '17-2', label: '17(2)', parent: '17', index: 4, type: 'short', fullScore: 4,
  referenceAnswer: 'ATP；H2O',
};

function mkSheet(id: string, name: string, examNo: string, answers: Record<string, string>): AnswerSheet {
  return { id, examId: 'T-1', name, examNo, answers, source: 'paste', importedAt: 1, updatedAt: 1 };
}

function mkDetail(p: Partial<GradingDetail> = {}): GradingDetail {
  return {
    questionId: 'Q1',
    index: 1,
    type: 'choice',
    score: 2,
    fullScore: 2,
    comment: '',
    hitPoints: [],
    missedPoints: [],
    confidence: 1,
    reviewRequested: false,
    ...p,
  };
}

function mkResult(p: Partial<StudentResult> = {}): StudentResult {
  return {
    submissionId: 'S1',
    name: '学生',
    examNo: '001',
    details: [],
    total: 0,
    fullTotal: 100,
    comment: '',
    gradedAt: 1,
    ...p,
  };
}

/* ------------------------------------------------------- 预置生物试卷 */

describe('预置试卷：2024 届永州市二模生物学', () => {
  const exam = buildYongzhou2024BioExam(123);

  it('通过 validateExam 校验（无错误、无警告）', () => {
    const v = validateExam(exam);
    expect(v.errors).toEqual([]);
    expect(v.warnings).toEqual([]);
  });

  it('总分 100，各评分单元满分之和为 100', () => {
    expect(exam.id).toBe(YONGZHOU_2024_BIO_EXAM_ID);
    expect(exam.fullScore).toBe(100);
    const sum = exam.questions.reduce((s, q) => s + q.fullScore, 0);
    expect(sum).toBe(100);
  });

  it('共 38 个评分单元：客观题 16 个（12 单选 + 4 多选），非选择题 22 个小问', () => {
    expect(exam.questions).toHaveLength(38);
    const obj = exam.questions.filter((q) => isObjectiveType(q.type));
    expect(obj).toHaveLength(16);
    expect(exam.questions.filter((q) => q.index >= 1 && q.index <= 12).every((q) => q.fullScore === 2)).toBe(true);
    expect(exam.questions.filter((q) => q.index >= 13 && q.index <= 16).every((q) => q.fullScore === 4 && q.partialScore === 2)).toBe(true);
    expect(exam.questions.filter((q) => !isObjectiveType(q.type))).toHaveLength(22);
  });

  it('选择题答案与原卷一致', () => {
    const ans = (id: string): string => exam.questions.find((q) => q.questionId === id)?.referenceAnswer ?? '';
    expect(['1', '2', '3', '4', '5', '6', '7', '8', '9', '10', '11', '12'].map(ans))
      .toEqual(['B', 'D', 'D', 'C', 'C', 'A', 'D', 'D', 'A', 'C', 'B', 'B']);
    expect(['13', '14', '15', '16'].map(ans)).toEqual(['AC', 'C', 'ACD', 'BD']);
  });

  it('客观题按原卷答案作答得 40 分；非选择题 22 个小问全部待人工评分（不是 0 分）', () => {
    const answers: Record<string, string> = {};
    for (const q of exam.questions) answers[q.questionId] = q.referenceAnswer ?? '';
    const sheet = mkSheet('S1', '满分学生', '001', answers);
    const out = gradeExamSheet(sheet, exam);
    expect(out.pending).toHaveLength(22);
    expect(out.result.total).toBe(40);
    expect(out.result.fullTotal).toBe(100);
    const obj = out.result.details.filter((d) => isObjectiveType(d.type));
    expect(obj.every((d) => !d.pending && !d.reviewRequested && d.score === d.fullScore)).toBe(true);
    const subDetails = out.result.details.filter((d) => !isObjectiveType(d.type));
    expect(subDetails.every((d) => d.pending === true && d.reviewRequested === true)).toBe(true);
  });
});

/* ------------------------------------------------------- 客观题判分 */

describe('选择题解析 parseChoiceAnswer', () => {
  it('去分隔符、全角、括号并排序去重', () => {
    expect(parseChoiceAnswer(' C、A ')).toEqual({ letters: ['A', 'C'], blank: false, invalid: false });
    expect(parseChoiceAnswer('（AC）')).toEqual({ letters: ['A', 'C'], blank: false, invalid: false });
    expect(parseChoiceAnswer('a c d')).toEqual({ letters: ['A', 'C', 'D'], blank: false, invalid: false });
  });
  it('空串/空白 → blank；含非字母 → invalid', () => {
    expect(parseChoiceAnswer('   ').blank).toBe(true);
    expect(parseChoiceAnswer('A1')).toEqual({ letters: [], blank: false, invalid: true });
  });
});

describe('gradeObjectiveQuestion：单选/多选规则', () => {
  it('单选答对得满分，判分为本地判定', () => {
    const r = gradeObjectiveQuestion(Q_SINGLE, 'b')!;
    expect(r.score).toBe(2);
    expect(r.local).toBe(true);
    expect(r.confidence).toBe(1);
    expect(r.reviewRequested).toBe(false);
  });

  it('单选答错得 0 分，不需要复核', () => {
    const r = gradeObjectiveQuestion(Q_SINGLE, 'A')!;
    expect(r.score).toBe(0);
    expect(r.reviewRequested).toBe(false);
  });

  it('未作答得 0 分且注明未作答（不算错）', () => {
    const r = gradeObjectiveQuestion(Q_SINGLE, '')!;
    expect(r.score).toBe(0);
    expect(r.comment).toContain('未作答');
    expect(r.reviewRequested).toBe(false);
  });

  it('多选题全部选对得 4 分（顺序无关、忽略分隔）', () => {
    expect(gradeObjectiveQuestion(Q_MULTI, 'CA')!.score).toBe(4);
    expect(gradeObjectiveQuestion(Q_MULTI, 'A,C')!.score).toBe(4);
  });

  it('多选题选对但不全得部分分 2 分', () => {
    const r = gradeObjectiveQuestion(Q_MULTI, 'A')!;
    expect(r.score).toBe(2);
    expect(r.reviewRequested).toBe(false);
    expect(r.missedPoints.join()).toContain('漏选 C');
  });

  it('多选题有错选得 0 分（即使含正确选项）', () => {
    expect(gradeObjectiveQuestion(Q_MULTI, 'AD')!.score).toBe(0);
    expect(gradeObjectiveQuestion(Q_MULTI, 'ACD')!.score).toBe(0);
    expect(gradeObjectiveQuestion(Q_MULTI, 'B')!.score).toBe(0);
  });

  it('多选题未作答得 0 分且无需复核；非法字符判 0 并要求复核', () => {
    const blank = gradeObjectiveQuestion(Q_MULTI, '')!;
    expect(blank.score).toBe(0);
    expect(blank.reviewRequested).toBe(false);
    const bad = gradeObjectiveQuestion(Q_MULTI, 'A?')!;
    expect(bad.score).toBe(0);
    expect(bad.reviewRequested).toBe(true);
  });

  it('缺参考答案时不猜：得 0 分并强制复核', () => {
    const r = gradeObjectiveQuestion({ ...Q_SINGLE, referenceAnswer: '' }, 'B')!;
    expect(r.score).toBe(0);
    expect(r.reviewRequested).toBe(true);
    expect(r.comment).toContain('参考答案');
  });

  it('主观题返回 null（由上层决定 AI 或待评）', () => {
    expect(gradeObjectiveQuestion(Q_SHORT, '叶绿体类囊体薄膜')).toBeNull();
  });

  it('填空题（fill）走本地比对，支持备选答案', () => {
    const q: ExamQuestion = { ...Q_SHORT, type: 'fill', acceptableAnswers: ['类囊体薄膜'] };
    expect(gradeObjectiveQuestion(q, '叶绿体类囊体薄膜')!.score).toBe(2);
    expect(gradeObjectiveQuestion({ ...q, acceptableAnswers: ['类囊体薄膜'] }, '类囊体薄膜')!.score).toBe(2);
    expect(gradeObjectiveQuestion(q, '线粒体基质')!.score).toBe(0);
  });
});

/* ------------------------------------------------------- 整卷判分 */

describe('gradeExamSheet：客观判分 + 主观待评', () => {
  const exam = mkExam([Q_SINGLE, Q_MULTI, Q_SHORT, Q_SHORT2]);

  it('客观题本地判分，主观题记 0 分但标记待评（不是 0 分）', () => {
    const sheet = mkSheet('S1', '张三', '001', { '1': 'B', '13': 'A' });
    const out = gradeExamSheet(sheet, exam, { now: 111 });
    expect(out.pending).toEqual(['17-1', '17-2']);
    expect(out.result.total).toBe(4); // 2 + 2
    expect(out.result.fullTotal).toBe(12);
    const d1 = out.result.details.find((d) => d.questionId === '17-1')!;
    expect(d1.pending).toBe(true);
    expect(d1.score).toBe(0);
    expect(d1.reviewRequested).toBe(true);
    expect(d1.comment).toContain('未评分');
    expect(out.result.comment).toContain('2 题待评');
    expect(out.result.gradedAt).toBe(111);
  });

  it('AI 分夹取到满分、低置信度强制复核', () => {
    const sheet = mkSheet('S1', '张三', '001', { '1': 'A', '13': 'AC', '17-1': 'x', '17-2': 'y' });
    const ai = new Map([
      ['17-1', mkGrade({ score: 99, comment: '好', confidence: 0.9 })],
      ['17-2', mkGrade({ score: 2, comment: '一般', confidence: 0.5 })],
    ]);
    const out = gradeExamSheet(sheet, exam, { aiGrades: ai });
    const d1 = out.result.details.find((d) => d.questionId === '17-1')!;
    const d2 = out.result.details.find((d) => d.questionId === '17-2')!;
    expect(d1.score).toBe(2); // 夹取到满分
    expect(d1.pending).toBeUndefined();
    expect(d1.reviewRequested).toBe(false);
    expect(d2.score).toBe(2);
    expect(d2.reviewRequested).toBe(true); // confidence < 0.75
    expect(out.pending).toEqual([]);
    expect(out.result.total).toBe(0 + 4 + 2 + 2); // 第 1 题答 A 错得 0
  });

  it('AI 返回 ungradable 时退回待评（不把失败当 0 分结论）', () => {
    const sheet = mkSheet('S1', '张三', '001', { '1': 'B' });
    const ai = new Map([
      ['17-1', mkGrade({ score: 0, comment: '无法识别', confidence: 0, reviewRequested: true, ungradable: true })],
    ]);
    const out = gradeExamSheet(sheet, exam, { aiGrades: ai });
    expect(out.pending).toContain('17-1');
    expect(out.pending).toContain('17-2');
  });

  it('重算保留人工改分（不被覆盖）', () => {
    const sheet = mkSheet('S1', '张三', '001', { '1': 'B' });
    const first = gradeExamSheet(sheet, exam);
    const manual = applyManualScore(first.result, exam, '17-1', 2, { note: '答对', now: 200 });
    expect(manual.ok).toBe(true);
    if (!manual.ok) return;
    // 即使学生答案被改错、再重算，人工给分与留痕都要保留
    const second = gradeExamSheet({ ...sheet, answers: { ...sheet.answers, '17-1': '错误' } }, exam, {
      existing: manual.result,
    });
    const d = second.result.details.find((x) => x.questionId === '17-1')!;
    expect(d.score).toBe(2);
    expect(d.pending).toBe(false);
    expect(d.adjustments).toHaveLength(1);
    expect(second.pending).toEqual(['17-2']);
  });

  it('题目按 index 排序生成明细', () => {
    const shuffled = mkExam([Q_SHORT2, Q_SINGLE, Q_SHORT, Q_MULTI]);
    const out = gradeExamSheet(mkSheet('S1', '张三', '001', {}), shuffled);
    expect(out.result.details.map((d) => d.questionId)).toEqual(['1', '13', '17-1', '17-2']);
  });
});

/* ------------------------------------------------------- 人工改分/确认 */

describe('applyManualScore / confirmDetail', () => {
  const exam = mkExam([Q_SINGLE, Q_MULTI, Q_SHORT, Q_SHORT2]);
  const graded = gradeExamSheet(mkSheet('S1', '张三', '001', { '1': 'B', '13': 'AC' }), exam).result;

  it('人工给分：清除待评、记分、留痕并重算总分', () => {
    const out = applyManualScore(graded, exam, '17-1', 2, { note: '答对', by: '老师', now: 900 });
    expect(out.ok).toBe(true);
    if (!out.ok) return;
    const d = out.detail;
    expect(d.score).toBe(2);
    expect(d.pending).toBe(false);
    expect(d.confidence).toBe(1);
    expect(d.reviewRequested).toBe(false);
    expect(d.originalScore).toBe(0);
    expect(d.adjustments).toEqual([{ at: 900, from: 0, to: 2, note: '答对', by: '老师' }]);
    expect(out.result.total).toBe(8); // 2 + 4 + 2
    expect(out.result.comment).toBe('1 题待评，1 题需复核'); // 17-2 待评且 reviewRequested
  });

  it('多次改分 append-only，originalScore 保持首次值', () => {
    const a = applyManualScore(graded, exam, '17-2', 4, { note: '第一次', now: 901 });
    expect(a.ok).toBe(true);
    if (!a.ok) return;
    const b = applyManualScore(a.result, exam, '17-2', 1, { note: '第二次', now: 902 });
    expect(b.ok).toBe(true);
    if (!b.ok) return;
    expect(b.result.details.find((d) => d.questionId === '17-2')!.adjustments!.map((x) => x.to)).toEqual([4, 1]);
    expect(b.detail.originalScore).toBe(0);
  });

  it('拒绝超出 [0, 满分] 的分数与非数字', () => {
    expect(applyManualScore(graded, exam, '17-1', 3, {}).ok).toBe(false);
    expect(applyManualScore(graded, exam, '17-1', -1, {}).ok).toBe(false);
    expect(applyManualScore(graded, exam, '17-1', Number.NaN, {}).ok).toBe(false);
    const r = applyManualScore(graded, exam, '不存在的题', 1, {});
    expect(r.ok).toBe(false);
    if (!r.ok) expect(r.error).toContain('找不到');
  });

  it('人工确认：不改分只清复核；待评题不能直接确认', () => {
    const pending = confirmDetail(graded, exam, '17-1', {});
    expect(pending.ok).toBe(false);
    if (!pending.ok) expect(pending.error).toContain('尚未评分');

    const needsReview = mkResult({
      details: [mkDetail({ questionId: '1', confidence: 0.4, reviewRequested: true })],
      total: 2,
    });
    const ok = confirmDetail(needsReview, exam, '1', { note: '核对无误', now: 950 });
    expect(ok.ok).toBe(true);
    if (!ok.ok) return;
    expect(ok.detail.score).toBe(2);
    expect(ok.detail.reviewRequested).toBe(false);
    expect(ok.detail.confidence).toBeGreaterThanOrEqual(0.75);
    expect(ok.detail.adjustments![0]).toMatchObject({ from: 2, to: 2, note: '核对无误', at: 950 });
  });
});

/* ------------------------------------------------------------ 排名 */

describe('rankResults：同分同名次、下一名跳号', () => {
  const rs = [
    mkResult({ submissionId: 'a', name: 'A', examNo: '003', total: 90 }),
    mkResult({ submissionId: 'b', name: 'B', examNo: '001', total: 100 }),
    mkResult({ submissionId: 'c', name: 'C', examNo: '002', total: 90 }),
    mkResult({ submissionId: 'd', name: 'D', examNo: '004', total: 80 }),
  ];
  const ranked = rankResults(rs);

  it('降序排列且同分同名次跳号 (1,2,2,4)', () => {
    expect(ranked.map((r) => r.rank)).toEqual([1, 2, 2, 4]);
    // b(100) 第 1；c(002,90) 与 a(003,90) 并列第 2；d(80) 第 4
    expect(ranked.map((r) => r.result.submissionId)).toEqual(['b', 'c', 'a', 'd']);
  });

  it('同分按考号稳定排序', () => {
    const ties = rankResults([
      mkResult({ submissionId: 'x', examNo: '002', total: 50 }),
      mkResult({ submissionId: 'y', examNo: '001', total: 50 }),
    ]);
    expect(ties.map((t) => t.result.examNo)).toEqual(['001', '002']);
    expect(ties.map((t) => t.rank)).toEqual([1, 1]);
  });
});

/* ------------------------------------------------------- 答卷 CSV 导入 */

describe('parseAnswerSheetCsv / 示例', () => {
  const exam = mkExam([Q_SINGLE, Q_MULTI, Q_SHORT, Q_SHORT2]);

  it('parseCsvLine 支持引号与逗号转义', () => {
    expect(parseCsvLine('a,"b,c","d""e"')).toEqual(['a', 'b,c', 'd"e']);
    expect(parseCsvLine('a\tb\t c ')).toEqual(['a', 'b', 'c']);
  });

  it('按 questionId 与 label 映射列，未知列只警告', () => {
    const text = ['姓名,考号,1,13,17(1),不存在的列', '张三,001,B,A,叶绿体类囊体薄膜,x', '李四,002,D,AC,,'].join('\n');
    const out = parseAnswerSheetCsv(text, exam, { now: 777 });
    expect(out.errors).toEqual([]);
    expect(out.warnings).toHaveLength(1);
    expect(out.warnings[0]).toContain('不存在的列');
    expect(out.sheets).toHaveLength(2);
    expect(out.sheets[0]!.answers).toEqual({ '1': 'B', '13': 'A', '17-1': '叶绿体类囊体薄膜' });
    expect(out.sheets[1]!.answers).toEqual({ '1': 'D', '13': 'AC' });
    expect(out.sheets[0]!.examId).toBe('T-1');
    expect(out.sheets[0]!.importedAt).toBe(777);
    expect(out.sheets[0]!.id).not.toBe(out.sheets[1]!.id);
  });

  it('缺姓名、缺考号、考号重复按行报错但不连累其他行', () => {
    const text = [
      '姓名,考号,1',
      ',001,B',
      '张三,,B',
      '李四,002,A',
      '王五,002,B',
      '赵六,003,',
    ].join('\n');
    const out = parseAnswerSheetCsv(text, exam);
    expect(out.sheets.map((s) => s.name)).toEqual(['李四', '赵六']);
    expect(out.errors).toHaveLength(3);
    expect(out.errors.join('\n')).toContain('缺少姓名');
    expect(out.errors.join('\n')).toContain('缺少考号');
    expect(out.errors.join('\n')).toContain('重复');
    expect(out.warnings.join('\n')).toContain('没有任何作答内容');
  });

  it('表头缺姓名/考号、没有题目列、没有数据行都明确报错', () => {
    expect(parseAnswerSheetCsv('', exam).errors[0]).toContain('没有可解析的内容');
    expect(parseAnswerSheetCsv('名字,学号,1\n张三,001,B', exam).errors[0]).toContain('姓名');
    expect(parseAnswerSheetCsv('姓名,考号,zzz\n张三,001,B', exam).errors[0]).toContain('题号');
    expect(parseAnswerSheetCsv('姓名,考号,1', exam).errors[0]).toContain('没有任何数据行');
  });

  it('BOM 与 CRLF 不影响解析', () => {
    const text = '\ufeff姓名,考号,1\r\n张三,001,B\r\n';
    const out = parseAnswerSheetCsv(text, exam);
    expect(out.errors).toEqual([]);
    expect(out.sheets).toHaveLength(1);
  });

  it('formatAnswerSheetExample 能原样导回', () => {
    const text = formatAnswerSheetExample(exam);
    expect(text.split('\n')[0]).toBe('姓名,考号,1,13,17-1,17-2');
    const out = parseAnswerSheetCsv(text, exam);
    expect(out.errors).toEqual([]);
    expect(out.sheets).toHaveLength(1);
    expect(out.sheets[0]!.name).toBe('示例学生');
  });

  it('createEmptySheet 去掉首尾空白并归属当前试卷', () => {
    const s = createEmptySheet(exam, { name: '  张三 ', examNo: ' 001 ', answers: { '1': 'B' } }, 42);
    expect(s.name).toBe('张三');
    expect(s.examNo).toBe('001');
    expect(s.source).toBe('manual');
    expect(s.examId).toBe('T-1');
    expect(s.importedAt).toBe(42);
  });
});

/* ------------------------------------------------------- 校验与档案 */

describe('validateExam / validateArchive / toExamSummary', () => {
  it('重复题号、未知题型、满分非正、部分分超满分、总分不一致均报错', () => {
    const bad = mkExam([
      { questionId: '1', index: 1, type: 'choice', fullScore: 2, referenceAnswer: 'A' },
      { questionId: '1', index: 2, type: 'unknown' as never, fullScore: 0 },
      { questionId: '3', index: 0, type: 'choice', fullScore: 2, referenceAnswer: 'B', partialScore: 3 },
    ]);
    bad.fullScore = 99;
    const v = validateExam(bad);
    const text = v.errors.join('\n');
    expect(text).toContain('题号重复');
    expect(text).toContain('题型未知');
    expect(text).toContain('满分必须为正数');
    expect(text).toContain('index 不是正整数');
    expect(text).toContain('部分得分');
    expect(text).toContain('不一致');
  });

  it('缺参考答案只给警告，不阻止保存', () => {
    const exam = mkExam([{ questionId: '1', index: 1, type: 'choice', fullScore: 2 }]);
    const v = validateExam(exam);
    expect(v.errors).toEqual([]);
    expect(v.warnings[0]).toContain('未填写参考答案');
  });

  it('validateArchive 校验版本、答卷归属与重复 id', () => {
    const exam = mkExam([Q_SINGLE]);
    const archive: ExamArchive = {
      version: 1,
      exam,
      sheets: [mkSheet('S1', '张三', '001', {}), mkSheet('S1', '李四', '002', {})],
      results: [mkResult({ submissionId: 'S1' })],
      updatedAt: 1,
    };
    const errs = validateArchive(archive);
    expect(errs.join('\n')).toContain('答卷 id 重复');
    expect(validateArchive({ ...archive, version: 2 as never }).join('\n')).toContain('档案版本');

    const wrongOwner = validateArchive({ ...archive, sheets: [{ ...mkSheet('S9', 'a', 'b', {}), examId: 'OTHER' }], results: [] });
    expect(wrongOwner.join('\n')).toContain('归属的试卷');
  });

  it('toExamSummary 统计待评题次', () => {
    const exam = buildYongzhou2024BioExam(1);
    const archive: ExamArchive = {
      version: 1,
      exam,
      sheets: [mkSheet('S1', '张三', '001', { '1': 'B' })],
      results: [
        mkResult({
          submissionId: 'S1',
          details: [mkDetail({ pending: true }), mkDetail({ questionId: 'Q2', pending: true }), mkDetail({ questionId: 'Q3' })],
        }),
      ],
      updatedAt: 12345,
    };
    const s = toExamSummary(archive);
    expect(s).toMatchObject({
      id: exam.id,
      title: exam.title,
      questionCount: exam.questions.length,
      fullScore: 100,
      sheetCount: 1,
      resultCount: 1,
      pendingCount: 2,
      updatedAt: 12345,
    });
  });
});

/* ------------------------------------------------------- 导出待评适配 */

describe('导出：待评不写成 0 分', () => {
  const report = aggregatePaper({
    paperId: 'E1',
    paperTitle: '测试卷',
    results: [
      mkResult({
        submissionId: 'S1',
        name: '张三',
        examNo: '001',
        total: 2,
        fullTotal: 12,
        details: [
          mkDetail({ questionId: '1', score: 2, fullScore: 2, confidence: 1 }),
          mkDetail({ questionId: '17-1', type: 'short', score: 0, fullScore: 2, pending: true, confidence: 0, reviewRequested: true }),
        ],
      }),
    ],
  });

  it('Excel 明细行：得分列为「待评」，需复核列为「是」', () => {
    const rows = buildWorkbookRows(report);
    const pendingRow = rows.find((r) => r.题号 === '17-1')!;
    expect(pendingRow.得分).toBe('待评');
    expect(pendingRow.需复核).toBe('是');
    const normal = rows.find((r) => r.题号 === '1')!;
    expect(normal.得分).toBe('2');
    expect(normal.需复核).toBe('');
  });

  it('Markdown 明细：待评题显示「待评」而非 0', () => {
    const md = buildMarkdown(report);
    expect(md).toContain('| 17-1 | 简答 | 待评 | 2 |');
    expect(md).not.toContain('| 17-1 | 简答 | 0 |');
  });

  it('lowConfidenceStudents 包含待评学生', () => {
    expect(lowConfidenceStudents(report).map((s) => s.name)).toEqual(['张三']);
  });
});

/* ------------------------------------------------------- 杂项纯函数 */

describe('工具函数', () => {
  it('safeFileName 替换非法字符并去尾部点/空格', () => {
    expect(safeFileName('a/b:c*d?"e<f>g|h')).toBe('a_b_c_d__e_f_g_h');
    expect(safeFileName('  期末  ')).toBe('期末');
    expect(safeFileName('   ')).toBe('未命名试卷');
  });
  it('roundScore 舍入到两位小数', () => {
    expect(roundScore(1.005)).toBeCloseTo(1.01, 5);
    expect(roundScore(2.675)).toBeCloseTo(2.68, 5);
  });
  it('groupQuestions 按 parent 分组并按 index 排序', () => {
    const shuffled = mkExam([Q_SHORT2, Q_SINGLE, Q_SHORT, Q_MULTI]);
    const groups = groupQuestions(shuffled.questions);
    const map = new Map(groups.map((g) => [g.key, g.items.map((q) => q.questionId)]));
    expect(map.get('17')).toEqual(['17-1', '17-2']);
    expect(map.get('1')).toEqual(['1']);
  });
});
