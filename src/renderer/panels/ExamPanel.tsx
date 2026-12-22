import type { JSX } from 'react';
import { useEffect, useMemo, useState } from 'react';
import type {
  AnswerSheet,
  ExamArchive,
  ExamDefinition,
  ExamQuestion,
  ExamSummary,
  GradingDetail,
  PaperReport,
  QuestionType,
  StudentResult,
} from '@shared/types';
import {
  applyManualScore,
  confirmDetail,
  createEmptySheet,
  formatAnswerSheetExample,
  gradeExamSheet,
  groupQuestions,
  isObjectiveType,
  parseAnswerSheetCsv,
  rankResults,
  safeFileName,
  validateExam,
} from '@shared/exam';
import { buildYongzhou2024BioExam } from '@shared/biology-yongzhou2024';

/*
 * 阅卷任务 —— 覆盖一场考试阅卷的完整闭环：
 *   答卷管理（建档 / 导入 / 手工新增）→ 评分处理（客观题本地判分，
 *   主观题待评）→ 成绩记录（排名 + 逐题人工给分/确认 + 改分留痕）
 *   → 结果查看与导出（Excel / Markdown）。
 *
 * 设计纪律：
 *   · 所有评分口径都在 `shared/exam.ts`（有 vitest 钉死），这里只画结果，
 *     不在组件里另算一遍总分/名次/待评数。
 *   · 待评 ≠ 0 分：待评题的分数位置显示「待评」，导出为「待评」。
 *   · 每次改动立即落盘（exam:save）；保存失败必须显示出来，不假装成功。
 *   · 主观题在本面板不调用 AI —— 没有配置 AI Key 时也能把整场阅卷做完；
 *     AI 评分仍可在「智能阅卷」面板使用。
 */

const TYPE_OPTIONS: Array<{ value: QuestionType; label: string }> = [
  { value: 'choice', label: '选择' },
  { value: 'judge', label: '判断' },
  { value: 'fill', label: '填空' },
  { value: 'short', label: '简答' },
  { value: 'calc', label: '计算' },
  { value: 'essay', label: '论述' },
];

const TYPE_CN: Record<string, string> = {
  choice: '选择',
  judge: '判断',
  fill: '填空',
  short: '简答',
  calc: '计算',
  essay: '论述',
};

function typeLabel(t: string): string {
  return TYPE_CN[t] ?? t;
}

function errText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function fmtTime(ts: number): string {
  try {
    return new Date(ts).toLocaleString('zh-CN', { hour12: false });
  } catch {
    return String(ts);
  }
}

function joinPath(dir: string, file: string): string {
  const d = dir.trim();
  if (!d) return file;
  const sep = d.includes('\\') && !d.includes('/') ? '\\' : '/';
  return d.replace(/[\\/]+$/, '') + sep + file;
}

interface CustomQuestionRow {
  questionId: string;
  type: QuestionType;
  fullScore: string;
  referenceAnswer: string;
  partialScore: string;
}

function emptyCustomRow(n: number): CustomQuestionRow {
  return { questionId: `Q${n}`, type: 'short', fullScore: '10', referenceAnswer: '', partialScore: '' };
}

/* ------------------------------------------------------------ 逐题给分单元 */

function GradeRow(props: {
  result: StudentResult;
  exam: ExamDefinition;
  detail: GradingDetail;
  sheet: AnswerSheet | undefined;
  onChanged: (next: StudentResult, okNote: string) => void;
  onError: (msg: string) => void;
}): JSX.Element {
  const { result, exam, detail, sheet, onChanged, onError } = props;
  const [scoreText, setScoreText] = useState(detail.pending ? '' : String(detail.score));
  const [note, setNote] = useState('');

  const q = exam.questions.find((x) => x.questionId === detail.questionId);
  const studentAnswer = sheet?.answers[detail.questionId] ?? '';
  const adj = detail.adjustments ?? [];

  function submitScore(): void {
    const raw = scoreText.trim();
    if (raw === '') {
      onError('请先填写分数（待评题不能留空直接提交）。');
      return;
    }
    const score = Number(raw);
    const out = applyManualScore(result, exam, detail.questionId, score, { note });
    if (!out.ok) {
      onError(out.error);
      return;
    }
    setNote('');
    onChanged(out.result, `已给 ${result.name} 的 ${q?.label ?? detail.questionId} 记 ${out.detail.score}/${detail.fullScore} 分。`);
  }

  function submitConfirm(): void {
    const out = confirmDetail(result, exam, detail.questionId, { note });
    if (!out.ok) {
      onError(out.error);
      return;
    }
    setNote('');
    onChanged(out.result, `已确认 ${result.name} 的 ${q?.label ?? detail.questionId} 得 ${detail.score} 分无误。`);
  }

  const statusBadge = detail.pending ? (
    <span className="badge amber">待评</span>
  ) : detail.reviewRequested ? (
    <span className="badge pink">需复核</span>
  ) : adj.length > 0 ? (
    <span className="badge blue">人工已处理</span>
  ) : detail.local ? (
    <span className="badge green">本地判分</span>
  ) : (
    <span className="badge gray">已评</span>
  );

  return (
    <tr>
      <td className="mono">{q?.label ?? detail.questionId}</td>
      <td>{typeLabel(detail.type)}</td>
      <td className="num">
        {detail.pending ? <span className="dim">待评</span> : detail.score} / {detail.fullScore}
      </td>
      <td>{statusBadge}</td>
      <td style={{ maxWidth: 260 }}>
        {studentAnswer ? studentAnswer : <span className="dim">（未作答）</span>}
      </td>
      <td style={{ maxWidth: 240 }}>
        {detail.comment}
        {adj.length > 0 && (
          <div className="dim" style={{ fontSize: 11, marginTop: 3 }}>
            改分记录：
            {adj
              .map((a) => `${a.from}→${a.to}${a.note ? `（${a.note}）` : ''}`)
              .join('；')}
          </div>
        )}
      </td>
      <td>
        <div className="row" style={{ gap: 6 }}>
          <input
            type="number"
            className="num"
            style={{ width: 68 }}
            min={0}
            max={detail.fullScore}
            step="0.5"
            value={scoreText}
            onChange={(e) => setScoreText(e.target.value)}
            aria-label={`${result.name} ${detail.questionId} 给分`}
            placeholder={detail.pending ? '待评' : String(detail.score)}
          />
          <input
            type="text"
            style={{ width: 110 }}
            value={note}
            onChange={(e) => setNote(e.target.value)}
            placeholder="给分依据（可空）"
            aria-label={`${result.name} ${detail.questionId} 给分依据`}
          />
          <button type="button" className="btn btn-secondary" style={{ padding: '3px 8px', fontSize: 12 }} onClick={submitScore}>
            人工给分
          </button>
          {detail.reviewRequested && !detail.pending && (
            <button type="button" className="btn btn-secondary" style={{ padding: '3px 8px', fontSize: 12 }} onClick={submitConfirm}>
              确认无误
            </button>
          )}
        </div>
      </td>
    </tr>
  );
}

/* ------------------------------------------------------------------ 面板 */

export function ExamPanel(): JSX.Element {
  const [summaries, setSummaries] = useState<ExamSummary[]>([]);
  const [archive, setArchive] = useState<ExamArchive | null>(null);
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  const [msgKind, setMsgKind] = useState<'info' | 'ok' | 'err'>('info');
  const [msg, setMsg] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);

  /* 新建自定义任务 */
  const [customOpen, setCustomOpen] = useState(false);
  const [cTitle, setCTitle] = useState('');
  const [cSubject, setCSubject] = useState('生物学');
  const [cFullScore, setCFullScore] = useState('100');
  const [cRows, setCRows] = useState<CustomQuestionRow[]>(() => [
    { questionId: '1', type: 'choice', fullScore: '2', referenceAnswer: '', partialScore: '' },
    { questionId: '2', type: 'short', fullScore: '10', referenceAnswer: '', partialScore: '' },
  ]);

  /* 答卷导入 */
  const [answerText, setAnswerText] = useState('');
  const [importErrors, setImportErrors] = useState<string[]>([]);
  const [importWarnings, setImportWarnings] = useState<string[]>([]);
  const [mName, setMName] = useState('');
  const [mExamNo, setMExamNo] = useState('');
  const [mAnswers, setMAnswers] = useState('');

  /* 评分与查看 */
  const [gradeMsg, setGradeMsg] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [report, setReport] = useState<PaperReport | null>(null);
  const [exportDir, setExportDir] = useState('');
  const [exportMsg, setExportMsg] = useState<string | null>(null);

  function say(kind: 'info' | 'ok' | 'err', text: string): void {
    setMsgKind(kind);
    setMsg(text);
  }

  async function refreshList(): Promise<ExamSummary[]> {
    try {
      const list = await window.gradingExam.examList();
      setSummaries(Array.isArray(list) ? list : []);
      return Array.isArray(list) ? list : [];
    } catch (e) {
      say('err', `读取任务列表失败：${errText(e)}`);
      return [];
    }
  }

  async function openTask(id: string): Promise<void> {
    setBusy(true);
    try {
      const a = await window.gradingExam.examGet(id);
      if (!a) {
        say('err', `找不到任务：${id}`);
        return;
      }
      setArchive(a);
      setDirty(false);
      setSelectedId(a.results[0]?.submissionId ?? null);
      setReport(null);
      setImportErrors([]);
      setImportWarnings([]);
      setGradeMsg(null);
      setExportMsg(null);
      setConfirmDeleteId(null);
      setMsg(null);
    } catch (e) {
      say('err', `打开任务失败：${errText(e)}`);
    } finally {
      setBusy(false);
    }
  }

  async function commit(next: ExamArchive, okText: string): Promise<void> {
    const stamped: ExamArchive = { ...next, updatedAt: Date.now() };
    setArchive(stamped);
    try {
      const r = await window.gradingExam.examSave(stamped);
      if (r.ok) {
        setDirty(false);
        say('ok', okText);
        await refreshList();
      } else {
        setDirty(true);
        say('err', `保存失败：${r.error ?? '未知原因'}。改动仅在本页内存中，关闭前请重试保存。`);
      }
    } catch (e) {
      setDirty(true);
      say('err', `保存失败：${errText(e)}。改动仅在本页内存中，关闭前请重试保存。`);
    }
  }

  async function saveNow(): Promise<void> {
    if (!archive) return;
    await commit(archive, `已保存任务「${archive.exam.title}」。`);
  }

  useEffect(() => {
    void (async () => {
      const list = await refreshList();
      if (list.length > 0) await openTask(list[0]!.id);
    })();
    void window.gradingExam
      .getSettings()
      .then((s) => {
        if (s?.general?.exportDir) setExportDir(s.general.exportDir);
      })
      .catch(() => undefined);
    // 只在挂载时加载一次
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /* 成绩/统计随档案变化重算（口径由主进程 paper:aggregate 统一实现） */
  useEffect(() => {
    if (!archive || archive.results.length === 0) {
      setReport(null);
      return;
    }
    let alive = true;
    void window.gradingExam
      .paperAggregate({
        paperId: archive.exam.id,
        paperTitle: archive.exam.title,
        results: archive.results,
        questionsMeta: archive.exam.questions.map((q) => ({
          questionId: q.questionId,
          type: q.type,
          fullScore: q.fullScore,
        })),
      })
      .then((r) => {
        if (alive) setReport(r);
      })
      .catch(() => {
        if (alive) setReport(null);
      });
    return () => {
      alive = false;
    };
  }, [archive]);

  const ranked = useMemo(() => (archive ? rankResults(archive.results) : []), [archive]);
  const grouped = useMemo(() => (archive ? groupQuestions(archive.exam.questions) : []), [archive]);

  const pendingByQuestion = useMemo(() => {
    const m = new Map<string, number>();
    if (!archive) return m;
    for (const r of archive.results) {
      for (const d of r.details) {
        if (d.pending) m.set(d.questionId, (m.get(d.questionId) ?? 0) + 1);
      }
    }
    return m;
  }, [archive]);

  const totalPendingCells = useMemo(
    () => [...pendingByQuestion.values()].reduce((s, n) => s + n, 0),
    [pendingByQuestion],
  );

  const selected = useMemo(
    () => (archive && selectedId ? archive.results.find((r) => r.submissionId === selectedId) ?? null : null),
    [archive, selectedId],
  );

  const objectiveCount = archive
    ? archive.exam.questions.filter((q) => isObjectiveType(q.type)).length
    : 0;
  const subjectiveCount = archive ? archive.exam.questions.length - objectiveCount : 0;

  /* -------------------------------------------------------- 任务创建/删除 */

  async function createPresetTask(): Promise<void> {
    setBusy(true);
    try {
      const exam = buildYongzhou2024BioExam();
      const existing = await window.gradingExam.examGet(exam.id);
      if (existing) {
        await refreshList();
        await openTask(exam.id);
        say('info', '预置试卷任务已存在，已直接打开（不会覆盖已有答卷）。');
        return;
      }
      const next: ExamArchive = { version: 1, exam, sheets: [], results: [], updatedAt: Date.now() };
      const r = await window.gradingExam.examSave(next);
      if (!r.ok) {
        say('err', `创建任务失败：${r.error ?? '未知原因'}`);
        return;
      }
      await refreshList();
      await openTask(exam.id);
      say('ok', '已用预置试卷创建阅卷任务。下一步：在「答卷管理」粘贴导入学生答卷。');
    } catch (e) {
      say('err', `创建任务失败：${errText(e)}`);
    } finally {
      setBusy(false);
    }
  }

  async function createCustomTask(): Promise<void> {
    const title = cTitle.trim();
    if (!title) {
      say('err', '请填写任务名称（试卷名称）。');
      return;
    }
    const total = Number(cFullScore);
    const now = Date.now();
    const questions: ExamQuestion[] = cRows.map((r, i) => {
      const q: ExamQuestion = {
        questionId: r.questionId.trim(),
        label: r.questionId.trim(),
        index: i + 1,
        type: r.type,
        fullScore: Number(r.fullScore),
      };
      const ref = r.referenceAnswer.trim();
      if (ref) q.referenceAnswer = ref;
      const ps = r.partialScore.trim();
      if (ps !== '') q.partialScore = Number(ps);
      return q;
    });
    const exam: ExamDefinition = {
      id: `exam-${now}`,
      title,
      subject: cSubject.trim() || '通用',
      fullScore: total,
      questions,
      createdAt: now,
      updatedAt: now,
      source: '手工创建',
    };
    const v = validateExam(exam);
    if (v.errors.length > 0) {
      say('err', `试卷定义有 ${v.errors.length} 个问题：${v.errors.slice(0, 4).join('；')}`);
      return;
    }
    const next: ExamArchive = { version: 1, exam, sheets: [], results: [], updatedAt: now };
    const r = await window.gradingExam.examSave(next);
    if (!r.ok) {
      say('err', `创建任务失败：${r.error ?? '未知原因'}`);
      return;
    }
    setCustomOpen(false);
    setCTitle('');
    setCRows([
      { questionId: '1', type: 'choice', fullScore: '2', referenceAnswer: '', partialScore: '' },
      { questionId: '2', type: 'short', fullScore: '10', referenceAnswer: '', partialScore: '' },
    ]);
    await refreshList();
    await openTask(exam.id);
    say(
      'ok',
      `已创建任务「${title}」。${v.warnings.length > 0 ? `提示：${v.warnings[0]}` : ''}`,
    );
  }

  async function removeTask(id: string): Promise<void> {
    try {
      const r = await window.gradingExam.examDelete(id);
      if (!r.ok) {
        say('err', `删除失败：${r.error ?? '未知原因'}`);
        return;
      }
      if (archive?.exam.id === id) {
        setArchive(null);
        setSelectedId(null);
        setReport(null);
        setGradeMsg(null);
        setExportMsg(null);
      }
      setConfirmDeleteId(null);
      await refreshList();
      say('ok', '已删除阅卷任务。');
    } catch (e) {
      say('err', `删除失败：${errText(e)}`);
    }
  }

  /* -------------------------------------------------------------- 答卷管理 */

  function fillExample(): void {
    if (!archive) return;
    setAnswerText(formatAnswerSheetExample(archive.exam));
  }

  function doImport(): void {
    if (!archive) return;
    const out = parseAnswerSheetCsv(answerText, archive.exam);
    const warnings = [...out.warnings];
    const errors = [...out.errors];
    if (out.sheets.length === 0) {
      setImportErrors(errors);
      setImportWarnings(warnings);
      say('err', `没有导入任何答卷：${errors[0] ?? '请检查粘贴内容是否为「姓名,考号,题号…」表头格式'}`);
      return;
    }
    const existingNos = new Set(archive.sheets.map((s) => s.examNo));
    const dup = out.sheets.filter((s) => existingNos.has(s.examNo)).map((s) => s.examNo);
    const toAdd = out.sheets.filter((s) => !existingNos.has(s.examNo));
    if (dup.length > 0) {
      warnings.push(`以下考号在任务中已存在，本次跳过（未覆盖）：${[...new Set(dup)].join('、')}`);
    }
    setImportErrors(errors);
    setImportWarnings(warnings);
    if (toAdd.length === 0) {
      say('err', '没有新增答卷：导入的考号全部与已有答卷重复。');
      return;
    }
    setAnswerText('');
    const next: ExamArchive = { ...archive, sheets: [...archive.sheets, ...toAdd] };
    void commit(
      next,
      `已导入 ${toAdd.length} 份答卷（任务共 ${next.sheets.length} 份）。` +
        (errors.length > 0 ? `另有 ${errors.length} 行未通过校验，见下方提示。` : ''),
    );
  }

  function addManualSheet(): void {
    if (!archive) return;
    const name = mName.trim();
    const no = mExamNo.trim();
    if (!name || !no) {
      say('err', '手工新增答卷需要填写姓名与考号。');
      return;
    }
    if (archive.sheets.some((s) => s.examNo === no)) {
      say('err', `考号 ${no} 已存在，未重复添加。`);
      return;
    }
    const answers: Record<string, string> = {};
    const unknown: string[] = [];
    let badLines = 0;
    for (const line of mAnswers.split(/\r?\n/)) {
      const t = line.trim();
      if (!t) continue;
      const i = t.search(/[=:：]/);
      if (i <= 0) {
        badLines++;
        continue;
      }
      const key = t.slice(0, i).trim();
      const val = t.slice(i + 1).trim();
      const q = archive.exam.questions.find((x) => x.questionId === key || x.label === key);
      if (!q) {
        unknown.push(key);
        continue;
      }
      if (val) answers[q.questionId] = val;
    }
    if (unknown.length > 0) {
      say('err', `未知题号：${[...new Set(unknown)].join('、')}。请使用试卷中的题号（如 1、13、17-1）。`);
      return;
    }
    if (badLines > 0) {
      say('err', `有 ${badLines} 行不是「题号=答案」格式，请修正后再添加。`);
      return;
    }
    const sheet = createEmptySheet(archive.exam, { name, examNo: no, answers });
    setMName('');
    setMExamNo('');
    setMAnswers('');
    void commit(
      { ...archive, sheets: [...archive.sheets, sheet] },
      `已新增答卷：${name}（${no}），填写了 ${Object.keys(answers).length} 题作答。`,
    );
  }

  function removeSheet(sheetId: string): void {
    if (!archive) return;
    const sheet = archive.sheets.find((s) => s.id === sheetId);
    const next: ExamArchive = {
      ...archive,
      sheets: archive.sheets.filter((s) => s.id !== sheetId),
      results: archive.results.filter((r) => r.submissionId !== sheetId),
    };
    if (selectedId === sheetId) setSelectedId(null);
    void commit(next, `已删除答卷${sheet ? `：${sheet.name}（${sheet.examNo}）` : ''}及其评分记录。`);
  }

  /* -------------------------------------------------------------- 评分处理 */

  function gradeAll(): void {
    if (!archive) return;
    if (archive.sheets.length === 0) {
      setGradeMsg('还没有答卷可判分：请先在「答卷管理」导入或新增答卷。');
      return;
    }
    const existingById = new Map(archive.results.map((r) => [r.submissionId, r]));
    const results: StudentResult[] = [];
    let pendingCells = 0;
    let reviewCells = 0;
    for (const sheet of archive.sheets) {
      const existing = existingById.get(sheet.id);
      const out = gradeExamSheet(sheet, archive.exam, {
        ...(existing ? { existing } : {}),
      });
      results.push(out.result);
      pendingCells += out.pending.length;
      reviewCells += out.review.length;
    }
    const next: ExamArchive = { ...archive, results };
    setSelectedId((prev) => prev ?? results[0]?.submissionId ?? null);
    setGradeMsg(
      `判分完成：${results.length} 份答卷。客观题全部本地判分（零网络零 token）；` +
        `主观题 ${pendingCells} 题次标记为「待评」，${reviewCells} 题次建议复核。` +
        (pendingCells > 0 ? '请在下方「成绩记录」逐题人工给分。' : ''),
    );
    void commit(next, `已保存判分结果（${results.length} 份答卷，${pendingCells} 题次待评）。`);
  }

  /* -------------------------------------------------------------- 结果导出 */

  async function ensureReport(): Promise<PaperReport | null> {
    if (!archive) return null;
    if (archive.results.length === 0) {
      setExportMsg('还没有判分结果，无法导出：请先在「评分处理」执行判分。');
      return null;
    }
    if (report) return report;
    try {
      const r = await window.gradingExam.paperAggregate({
        paperId: archive.exam.id,
        paperTitle: archive.exam.title,
        results: archive.results,
        questionsMeta: archive.exam.questions.map((q) => ({
          questionId: q.questionId,
          type: q.type,
          fullScore: q.fullScore,
        })),
      });
      setReport(r);
      return r;
    } catch (e) {
      setExportMsg(`统计汇总失败：${errText(e)}`);
      return null;
    }
  }

  async function pickExportDir(): Promise<void> {
    try {
      const r = await window.gradingExam.pickDir();
      if (!r.canceled && r.path) setExportDir(r.path);
    } catch (e) {
      setExportMsg(`选择目录失败：${errText(e)}`);
    }
  }

  async function exportAs(kind: 'excel' | 'markdown'): Promise<void> {
    if (!archive) return;
    setBusy(true);
    try {
      const rep = await ensureReport();
      if (!rep) return;
      const ext = kind === 'excel' ? 'xlsx' : 'md';
      const suffix = kind === 'excel' ? '成绩明细' : '阅卷报告';
      const outPath = joinPath(exportDir, `${safeFileName(archive.exam.title)}-${suffix}.${ext}`);
      const r =
        kind === 'excel'
          ? await window.gradingExam.exportExcel({ report: rep, outPath })
          : await window.gradingExam.exportMarkdown({ report: rep, outPath });
      if (r.ok) {
        const pendingNote =
          totalPendingCells > 0
            ? `（仍有 ${totalPendingCells} 题次待评，导出文件中这些题显示为「待评」而不是 0 分）`
            : '';
        setExportMsg(`已导出：${r.path ?? outPath}${pendingNote}`);
      } else {
        setExportMsg(`导出失败：${r.error ?? '未知原因'}`);
      }
    } catch (e) {
      setExportMsg(`导出失败：${errText(e)}`);
    } finally {
      setBusy(false);
    }
  }

  /* ------------------------------------------------------------------ 渲染 */

  return (
    <div className="card">
      <h2>阅卷任务</h2>
      <div className="notice">
        本面板完成一场考试阅卷的完整流程：<strong>建档与答卷导入</strong> →
        <strong>评分处理</strong>（客观题本地比对判分，零网络；主观题标记为「待评」）→
        <strong>成绩记录</strong>（排名、逐题人工给分、改分留痕）→
        <strong>结果查看与导出</strong>（Excel / Markdown）。任务保存在本机，
        每次改动立即写入；主观题在本面板由人工给分，不调用 AI。
      </div>

      {dirty && (
        <div className="warn-line">
          有改动尚未成功保存 —— 请点击「保存任务」重试，或查看下方错误信息。
        </div>
      )}

      {msg && (
        <div className={`notice ${msgKind}`} style={{ marginTop: 8 }}>
          {msg}
        </div>
      )}

      {/* ------------------------------------------------------ 任务列表 */}
      <div className="row" style={{ marginTop: 12 }}>
        <strong>阅卷任务列表</strong>
        <span className="spacer" />
        <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void createPresetTask()}>
          预置试卷：2024届永州市二模·生物学（100 分）
        </button>
        <button type="button" className="btn btn-secondary" onClick={() => setCustomOpen((v) => !v)}>
          {customOpen ? '收起自定义任务' : '新建自定义任务'}
        </button>
      </div>

      {customOpen && (
        <div className="panel" style={{ marginTop: 10 }}>
          <div className="card-header">
            <span className="card-title">新建自定义任务</span>
          </div>
          <div className="grid3">
            <div className="field">
              <label>任务 / 试卷名称</label>
              <input type="text" value={cTitle} onChange={(e) => setCTitle(e.target.value)} placeholder="例如：高一生物第一次月考" />
            </div>
            <div className="field">
              <label>学科</label>
              <input type="text" value={cSubject} onChange={(e) => setCSubject(e.target.value)} />
            </div>
            <div className="field">
              <label>试卷总分</label>
              <input type="number" className="num" value={cFullScore} onChange={(e) => setCFullScore(e.target.value)} />
              <span className="sub">必须等于下面各评分单元满分之和</span>
            </div>
          </div>
          <div className="row">
            <strong>评分单元</strong>
            <span className="dim" style={{ fontSize: 12 }}>
              客观题（选择/判断/填空）需填参考答案；多选题填「部分得分」启用选对不全给分
            </span>
            <span className="spacer" />
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => setCRows((rs) => [...rs, emptyCustomRow(rs.length + 1)])}
            >
              加一题
            </button>
          </div>
          <table className="data" style={{ marginTop: 6 }}>
            <thead>
              <tr>
                <th>题号</th>
                <th>题型</th>
                <th>满分</th>
                <th>参考答案</th>
                <th>部分得分</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {cRows.map((r, i) => (
                <tr key={i}>
                  <td>
                    <input
                      type="text"
                      className="mono"
                      style={{ width: 70 }}
                      value={r.questionId}
                      onChange={(e) => setCRows((rs) => rs.map((x, j) => (j === i ? { ...x, questionId: e.target.value } : x)))}
                    />
                  </td>
                  <td>
                    <select
                      value={r.type}
                      onChange={(e) => setCRows((rs) => rs.map((x, j) => (j === i ? { ...x, type: e.target.value as QuestionType } : x)))}
                    >
                      {TYPE_OPTIONS.map((t) => (
                        <option key={t.value} value={t.value}>
                          {t.label}
                        </option>
                      ))}
                    </select>
                  </td>
                  <td>
                    <input
                      type="number"
                      className="num"
                      style={{ width: 70 }}
                      value={r.fullScore}
                      onChange={(e) => setCRows((rs) => rs.map((x, j) => (j === i ? { ...x, fullScore: e.target.value } : x)))}
                    />
                  </td>
                  <td>
                    <input
                      type="text"
                      value={r.referenceAnswer}
                      onChange={(e) => setCRows((rs) => rs.map((x, j) => (j === i ? { ...x, referenceAnswer: e.target.value } : x)))}
                      placeholder={isObjectiveType(r.type) ? '标准答案' : '参考答案（参考用）'}
                    />
                  </td>
                  <td>
                    <input
                      type="number"
                      className="num"
                      style={{ width: 70 }}
                      value={r.partialScore}
                      disabled={r.type !== 'choice'}
                      onChange={(e) => setCRows((rs) => rs.map((x, j) => (j === i ? { ...x, partialScore: e.target.value } : x)))}
                    />
                  </td>
                  <td>
                    <button
                      type="button"
                      className="btn btn-secondary"
                      disabled={cRows.length <= 1}
                      onClick={() => setCRows((rs) => rs.filter((_, j) => j !== i))}
                    >
                      删除
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <div className="row" style={{ marginTop: 10 }}>
            <span className="spacer" />
            <button type="button" className="btn btn-primary" onClick={() => void createCustomTask()}>
              创建任务
            </button>
          </div>
        </div>
      )}

      {summaries.length === 0 ? (
        <div className="empty-state small" style={{ marginTop: 12 }}>
          <div className="title">还没有阅卷任务</div>
          <div className="desc">
            用上方按钮创建：点「预置试卷」可一键建立 2024 届永州市二模生物学任务（选择题题库与非选择题小问已录入），
            或新建自定义任务。
          </div>
        </div>
      ) : (
        <table className="data" style={{ marginTop: 8 }}>
          <thead>
            <tr>
              <th>任务 / 试卷</th>
              <th>学科</th>
              <th>评分单元</th>
              <th>满分</th>
              <th>答卷</th>
              <th>已评</th>
              <th>待评题次</th>
              <th>更新时间</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {summaries.map((s) => (
              <tr key={s.id}>
                <td>
                  {s.title}
                  {archive?.exam.id === s.id ? <span className="badge blue" style={{ marginLeft: 6 }}>当前</span> : null}
                </td>
                <td>{s.subject}</td>
                <td className="num">{s.questionCount}</td>
                <td className="num">{s.fullScore}</td>
                <td className="num">{s.sheetCount}</td>
                <td className="num">{s.resultCount}</td>
                <td className="num">
                  {s.pendingCount > 0 ? <span className="badge amber">{s.pendingCount}</span> : s.pendingCount}
                </td>
                <td className="dim" style={{ fontSize: 11 }}>{fmtTime(s.updatedAt)}</td>
                <td>
                  <div className="row" style={{ gap: 6 }}>
                    <button type="button" className="btn btn-secondary" style={{ padding: '3px 8px', fontSize: 12 }} onClick={() => void openTask(s.id)}>
                      打开
                    </button>
                    {confirmDeleteId === s.id ? (
                      <button
                        type="button"
                        className="btn btn-primary"
                        style={{ padding: '3px 8px', fontSize: 12 }}
                        onClick={() => void removeTask(s.id)}
                      >
                        确认删除？
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-secondary"
                        style={{ padding: '3px 8px', fontSize: 12 }}
                        onClick={() => setConfirmDeleteId(s.id)}
                      >
                        删除
                      </button>
                    )}
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      {!archive ? null : (
        <>
          {/* ---------------------------------------------- 当前任务抬头 */}
          <div className="row" style={{ marginTop: 16 }}>
            <strong>当前任务：{archive.exam.title}</strong>
            <span className="badge slate">{archive.exam.subject}</span>
            <span className="badge gray">
              {archive.exam.questions.length} 个评分单元（客观 {objectiveCount} / 主观 {subjectiveCount}）
            </span>
            <span className="badge gray">满分 {archive.exam.fullScore}</span>
            {totalPendingCells > 0 && <span className="badge amber">待评 {totalPendingCells} 题次</span>}
            <span className="spacer" />
            <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => void saveNow()}>
              保存任务
            </button>
          </div>
          {archive.exam.note && (
            <div className="dim" style={{ fontSize: 12, marginTop: 4 }}>
              说明：{archive.exam.note}
            </div>
          )}

          {/* ---------------------------------------------- 一、答卷管理 */}
          <div className="panel" style={{ marginTop: 14 }}>
            <div className="card-header">
              <span className="card-title">一、答卷管理</span>
              <span className="badge gray">当前 {archive.sheets.length} 份答卷</span>
            </div>

            <div className="field">
              <label>粘贴导入答卷（CSV / 制表符表格，首行表头，必须含「姓名」「考号」列）</label>
              <textarea
                rows={4}
                value={answerText}
                onChange={(e) => setAnswerText(e.target.value)}
                placeholder={'姓名,考号,1,13,17-1,17-2\n张三,001,B,A,叶绿体类囊体薄膜,ATP；H2O'}
                style={{ fontFamily: 'var(--mono)', fontSize: 12 }}
              />
              <span className="sub">
                题目列的表头写评分单元 id（如 1、13、17-1），未作答留空即可。同一考号重复导入会被跳过，不会覆盖已有成绩。
              </span>
            </div>
            <div className="row">
              <button type="button" className="btn btn-secondary" onClick={fillExample}>
                填入示例表头
              </button>
              <button type="button" className="btn btn-primary" onClick={doImport} disabled={!answerText.trim()}>
                解析并导入
              </button>
            </div>

            {importErrors.length > 0 && (
              <div className="notice err" style={{ marginTop: 8 }}>
                有 {importErrors.length} 行未通过校验：
                {importErrors.slice(0, 6).map((e, i) => (
                  <div key={i}>· {e}</div>
                ))}
                {importErrors.length > 6 && <div>…… 其余 {importErrors.length - 6} 条略</div>}
              </div>
            )}
            {importWarnings.length > 0 && (
              <div className="notice info" style={{ marginTop: 8 }}>
                提示：
                {importWarnings.slice(0, 6).map((w, i) => (
                  <div key={i}>· {w}</div>
                ))}
              </div>
            )}

            <div className="grid3" style={{ marginTop: 12 }}>
              <div className="field">
                <label>手工新增答卷 · 姓名</label>
                <input type="text" value={mName} onChange={(e) => setMName(e.target.value)} placeholder="学生姓名" />
              </div>
              <div className="field">
                <label>考号</label>
                <input type="text" value={mExamNo} onChange={(e) => setMExamNo(e.target.value)} placeholder="如 2024001" />
              </div>
              <div className="field">
                <label>逐题作答（可选，每行「题号=答案」）</label>
                <textarea
                  rows={2}
                  value={mAnswers}
                  onChange={(e) => setMAnswers(e.target.value)}
                  placeholder={'1=B\n13=AC\n17-1=叶绿体类囊体薄膜'}
                  style={{ fontFamily: 'var(--mono)', fontSize: 12 }}
                />
              </div>
            </div>
            <div className="row">
              <button type="button" className="btn btn-secondary" onClick={addManualSheet}>
                新增这份答卷
              </button>
            </div>

            {archive.sheets.length === 0 ? (
              <div className="empty-state small" style={{ marginTop: 10 }}>
                <div className="title">还没有导入答卷</div>
                <div className="desc">把学生答卷表格粘贴到上方文本框后点「解析并导入」，或手工新增一份。</div>
              </div>
            ) : (
              <table className="data" style={{ marginTop: 10 }}>
                <thead>
                  <tr>
                    <th>姓名</th>
                    <th>考号</th>
                    <th>已填作答</th>
                    <th>来源</th>
                    <th>导入时间</th>
                    <th>评分状态</th>
                    <th>操作</th>
                  </tr>
                </thead>
                <tbody>
                  {archive.sheets.map((sh) => {
                    const res = archive.results.find((r) => r.submissionId === sh.id);
                    const pend = res ? res.details.filter((d) => d.pending).length : 0;
                    return (
                      <tr key={sh.id}>
                        <td>{sh.name}</td>
                        <td className="mono">{sh.examNo}</td>
                        <td className="num">
                          {Object.keys(sh.answers).length} / {archive.exam.questions.length}
                        </td>
                        <td>{sh.source === 'manual' ? '手工' : sh.source === 'paste' ? '粘贴导入' : '图片'}</td>
                        <td className="dim" style={{ fontSize: 11 }}>{fmtTime(sh.importedAt)}</td>
                        <td>
                          {!res ? (
                            <span className="badge gray">未判分</span>
                          ) : pend > 0 ? (
                            <span className="badge amber">待评 {pend}</span>
                          ) : (
                            <span className="badge green">已评完</span>
                          )}
                        </td>
                        <td>
                          <button
                            type="button"
                            className="btn btn-secondary"
                            style={{ padding: '3px 8px', fontSize: 12 }}
                            onClick={() => removeSheet(sh.id)}
                          >
                            删除
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}

            <details style={{ marginTop: 10 }}>
              <summary style={{ cursor: 'pointer', fontSize: 12, color: 'var(--text-mid)' }}>
                查看试卷结构与参考答案（{archive.exam.questions.length} 个评分单元）
              </summary>
              {grouped.map((g) => (
                <div key={g.key} style={{ marginTop: 8 }}>
                  <div className="dim" style={{ fontSize: 12, fontWeight: 600 }}>{g.section}</div>
                  <table className="data" style={{ marginTop: 4 }}>
                    <thead>
                      <tr>
                        <th>题号</th>
                        <th>题型</th>
                        <th>满分</th>
                        <th>答案 / 参考要点</th>
                      </tr>
                    </thead>
                    <tbody>
                      {g.items.map((q) => (
                        <tr key={q.questionId}>
                          <td className="mono">{q.label ?? q.questionId}</td>
                          <td>{typeLabel(q.type)}</td>
                          <td className="num">
                            {q.fullScore}
                            {q.partialScore !== undefined ? <span className="dim">（不全 {q.partialScore}）</span> : null}
                          </td>
                          <td style={{ maxWidth: 420 }}>{q.referenceAnswer ?? '—'}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ))}
            </details>
          </div>

          {/* ---------------------------------------------- 二、评分处理 */}
          <div className="panel" style={{ marginTop: 14 }}>
            <div className="card-header">
              <span className="card-title">二、评分处理</span>
              <span className="badge gray">
                已判分 {archive.results.length} / {archive.sheets.length} 份
              </span>
            </div>
            <div className="dim" style={{ fontSize: 12, lineHeight: 1.7 }}>
              判分规则：单选题按标准答案本地比对；多选题全对得满分、选对但不全得部分分、有错选得 0 分；
              未作答记 0 分（不算错）；主观题没有 AI 分时记为<strong>待评</strong>（不是 0 分）。
              已人工给分/确认的题目在重算时保持不变（改分记录不会被覆盖）。
            </div>
            <div className="row" style={{ marginTop: 10 }}>
              <button type="button" className="btn btn-primary" onClick={gradeAll} disabled={busy}>
                {archive.results.length === 0 ? '开始判分' : '重新判分（保留人工改分）'}
              </button>
              <span className="dim" style={{ fontSize: 12 }}>
                客观题本地判分，零网络零 token；本面板不调用 AI，没有 API Key 也能用。
              </span>
            </div>
            {gradeMsg && (
              <div className="notice info" style={{ marginTop: 8 }}>
                {gradeMsg}
              </div>
            )}
            {archive.results.length > 0 && (
              <div style={{ marginTop: 10 }}>
                <strong style={{ fontSize: 12 }}>待评题次分布</strong>
                {pendingByQuestion.size === 0 ? (
                  <div className="dim" style={{ fontSize: 12, marginTop: 4 }}>
                    没有待评题目 —— 全部评分单元已出分。
                  </div>
                ) : (
                  <table className="data" style={{ marginTop: 4 }}>
                    <thead>
                      <tr>
                        <th>题号</th>
                        <th>题型</th>
                        <th>满分</th>
                        <th>待评人数</th>
                      </tr>
                    </thead>
                    <tbody>
                      {archive.exam.questions
                        .filter((q) => (pendingByQuestion.get(q.questionId) ?? 0) > 0)
                        .map((q) => (
                          <tr key={q.questionId}>
                            <td className="mono">{q.label ?? q.questionId}</td>
                            <td>{typeLabel(q.type)}</td>
                            <td className="num">{q.fullScore}</td>
                            <td className="num">{pendingByQuestion.get(q.questionId)}</td>
                          </tr>
                        ))}
                    </tbody>
                  </table>
                )}
              </div>
            )}
          </div>

          {/* ---------------------------------------------- 三、成绩记录 */}
          <div className="panel" style={{ marginTop: 14 }}>
            <div className="card-header">
              <span className="card-title">三、成绩记录</span>
              <span className="badge gray">{archive.results.length} 条成绩</span>
            </div>
            {archive.results.length === 0 ? (
              <div className="empty-state small">
                <div className="title">还没有成绩</div>
                <div className="desc">先在「评分处理」执行判分，成绩会显示在这里。</div>
              </div>
            ) : (
              <>
                <table className="data">
                  <thead>
                    <tr>
                      <th>名次</th>
                      <th>姓名</th>
                      <th>考号</th>
                      <th>总分</th>
                      <th>待评</th>
                      <th>需复核</th>
                      <th>状态</th>
                      <th>操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {ranked.map(({ rank, result }) => {
                      const pend = result.details.filter((d) => d.pending).length;
                      const rev = result.details.filter((d) => d.reviewRequested && !d.pending).length;
                      return (
                        <tr key={result.submissionId}>
                          <td className="num">{rank}</td>
                          <td>{result.name}</td>
                          <td className="mono">{result.examNo}</td>
                          <td className="num">
                            {result.total} / {result.fullTotal}
                            {pend > 0 && <span className="dim">（非最终）</span>}
                          </td>
                          <td className="num">{pend > 0 ? <span className="badge amber">{pend}</span> : '0'}</td>
                          <td className="num">{rev > 0 ? <span className="badge pink">{rev}</span> : '0'}</td>
                          <td>
                            {pend > 0 ? '待评' : rev > 0 ? '待复核' : '已评完'}
                          </td>
                          <td>
                            <button
                              type="button"
                              className="btn btn-secondary"
                              style={{ padding: '3px 8px', fontSize: 12 }}
                              onClick={() => setSelectedId(result.submissionId)}
                            >
                              {selectedId === result.submissionId ? '正在查看' : '逐题查看 / 给分'}
                            </button>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>

                {selected && (
                  <div style={{ marginTop: 12 }}>
                    <div className="row">
                      <strong>
                        {selected.name}（{selected.examNo}）逐题明细
                      </strong>
                      <span className="badge gray">总分 {selected.total} / {selected.fullTotal}</span>
                      {selected.details.some((d) => d.pending) && (
                        <span className="badge amber">
                          {selected.details.filter((d) => d.pending).length} 题待评，当前总分不是最终成绩
                        </span>
                      )}
                    </div>
                    <table className="data" style={{ marginTop: 6 }}>
                      <thead>
                        <tr>
                          <th>题号</th>
                          <th>题型</th>
                          <th>得分</th>
                          <th>状态</th>
                          <th>学生答案</th>
                          <th>评语 / 改分记录</th>
                          <th>人工给分</th>
                        </tr>
                      </thead>
                      <tbody>
                        {selected.details.map((d) => (
                          <GradeRow
                            key={`${selected.submissionId}-${d.questionId}-${d.score}-${d.pending ? 'p' : 'g'}-${(d.adjustments ?? []).length}`}
                            result={selected}
                            exam={archive.exam}
                            detail={d}
                            sheet={archive.sheets.find((s) => s.id === selected.submissionId)}
                            onChanged={(next, okText) => {
                              const results = archive.results.map((r) =>
                                r.submissionId === next.submissionId ? next : r,
                              );
                              void commit({ ...archive, results }, okText);
                            }}
                            onError={(e) => say('err', e)}
                          />
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </>
            )}
          </div>

          {/* ---------------------------------------------- 四、结果查看与导出 */}
          <div className="panel" style={{ marginTop: 14 }}>
            <div className="card-header">
              <span className="card-title">四、结果查看与导出</span>
              {totalPendingCells > 0 && <span className="badge amber">仍有 {totalPendingCells} 题次待评</span>}
            </div>
            {archive.results.length === 0 ? (
              <div className="empty-state small">
                <div className="title">还没有可汇总的结果</div>
                <div className="desc">完成「评分处理」后这里会显示整卷统计，并可导出 Excel / Markdown。</div>
              </div>
            ) : (
              <>
                <div className="grid3">
                  <div className="field">
                    <label>参考人数</label>
                    <div className="num" style={{ fontSize: 18 }}>{report?.stats.count ?? archive.results.length}</div>
                  </div>
                  <div className="field">
                    <label>平均分（含待评题按 0 分占位，仅供参考）</label>
                    <div className="num" style={{ fontSize: 18 }}>
                      {report && report.stats.average !== null ? report.stats.average.toFixed(2) : '—'}
                    </div>
                  </div>
                  <div className="field">
                    <label>最高分 / 最低分</label>
                    <div className="num" style={{ fontSize: 18 }}>
                      {report && report.stats.max !== null ? report.stats.max : '—'} /{' '}
                      {report && report.stats.min !== null ? report.stats.min : '—'}
                    </div>
                  </div>
                </div>
                {totalPendingCells > 0 && (
                  <div className="warn-line">
                    当前统计含未完成的答卷：待评题在总分里按占位 0 分计。请先在「成绩记录」给待评题打分后再把统计结果作为最终依据。
                  </div>
                )}
                <div className="row" style={{ marginTop: 10 }}>
                  <div className="field inline">
                    <label>导出目录</label>
                    <input
                      type="text"
                      value={exportDir}
                      onChange={(e) => setExportDir(e.target.value)}
                      placeholder="留空则导出到软件进程当前目录；建议选择一个文件夹"
                    />
                  </div>
                  <button type="button" className="btn btn-secondary" onClick={() => void pickExportDir()}>
                    选择目录
                  </button>
                  <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void exportAs('excel')}>
                    导出 Excel
                  </button>
                  <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => void exportAs('markdown')}>
                    导出 Markdown
                  </button>
                </div>
                <div className="dim" style={{ fontSize: 12, marginTop: 6 }}>
                  导出文件按任务名命名（{safeFileName(archive.exam.title)}-成绩明细.xlsx /
                  {safeFileName(archive.exam.title)}-阅卷报告.md）；待评题在导出文件中显示为「待评」，不会写成 0 分。
                </div>
                {exportMsg && (
                  <div className="notice info" style={{ marginTop: 8 }}>
                    {exportMsg}
                  </div>
                )}
                {report && report.stats.byType.length > 0 && (
                  <table className="data" style={{ marginTop: 10 }}>
                    <thead>
                      <tr>
                        <th>题型</th>
                        <th>题次数</th>
                        <th>平均得分率</th>
                        <th>需复核率</th>
                      </tr>
                    </thead>
                    <tbody>
                      {report.stats.byType.map((t) => (
                        <tr key={t.type}>
                          <td>{typeLabel(t.type)}</td>
                          <td className="num">{t.count}</td>
                          <td className="num">
                            {t.avgScoreRate === null ? '—' : `${(t.avgScoreRate * 100).toFixed(1)}%`}
                          </td>
                          <td className="num">
                            {t.reviewRate === null ? '—' : `${(t.reviewRate * 100).toFixed(1)}%`}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}
              </>
            )}
          </div>
        </>
      )}
    </div>
  );
}
