/**
 * 界面预览用的 IPC 模拟层 —— **仅用于本地渲染验证，不参与打包产物**。
 *
 * 存在的理由：本机 Electron 启动即崩（见 BLOCKERS.md B3），
 * 而"改了 CSS 但没看过一眼"等于没做。用系统自带的 Edge（Chromium）
 * 加载同一份渲染层代码 + 这份假桥，就能真实渲染并验证布局与配色。
 *
 * 用法（三条命令）：
 *   pnpm ui:preview      # 打包预览页（vite）
 *   pnpm ui:serve        # 起静态服务（127.0.0.1:8765）
 *   preview\shoot-all.cmd  # 逐面板截图 + dump DOM
 *   pnpm ui:verify       # 算对比度 + 统计截图像素
 *
 * 所有返回值都是**写死的假数据**，唯一目的是让界面水合到"有内容"的状态，
 * 从而能看出卡片、拾取槽、模式卡在真实数据下的样子。
 * 严禁在任何形式的真实运行中引入本文件。
 *
 * 维护提醒：这里的假数据必须**跟着 AppSettings 的真实结构走**。
 * 本文件踩过一次坑——顶层写了 exportDir 而真实结构是 general.exportDir，
 * 结果设置面板直接白屏。假数据与真类型脱节时，预览反而会骗人。
 */

const now = Date.now();

/* ---- 阅卷任务预览假数据：与 ExamArchive 的真实字段一一对应 ----
 * 刻意造出三种状态：整份待评（张思远）、已人工给分并留痕（李雨桐）、
 * 部分已评部分待评（王浩然），让面板里的「待评」「人工已处理」徽标、
 * 改分记录、待评提示与排名都能在预览里被看见。 */
function buildPreviewExamArchive() {
  const ts = Date.now();
  const questions = [];
  const singleAns = ['B', 'D', 'D', 'C', 'C', 'A', 'D', 'D', 'A', 'C', 'B', 'B'];
  const multiAns = ['AC', 'C', 'ACD', 'BD'];
  const singleQs = singleAns.map((ans, i) => ({
    questionId: String(i + 1), label: String(i + 1), section: '一、选择题（单选，每题 2 分）',
    index: i + 1, type: 'choice', fullScore: 2, referenceAnswer: ans,
  }));
  const multiQs = multiAns.map((ans, i) => ({
    questionId: String(i + 13), label: String(i + 13), section: '二、选择题（多选，每题 4 分）',
    index: i + 13, type: 'choice', fullScore: 4, referenceAnswer: ans, partialScore: 2,
  }));
  singleQs.concat(multiQs).forEach((q) => questions.push(q));
  const subDefs = [
    ['17-1', '17(1)', 17, 2, '叶绿体类囊体薄膜'],
    ['17-2', '17(2)', 17, 4, 'ATP；H2O；光能→电能→NADPH 中的化学能'],
    ['17-3', '17(3)', 17, 2, '降低'],
    ['17-4', '17(4)', 17, 4, '常温+CO2 处理组叶片中淀粉积累过多；单独增施 CO2 不超过 30 天，适当提高温度'],
    ['18-1', '18(1)', 18, 4, '维持酸碱平衡（pH 稳定）；细胞渗透失水'],
    ['18-2', '18(2)', 18, 2, 'NA+PT；酒精+PT'],
    ['18-3', '18(3)', 18, 2, '酒精通过 NA 受体参与的途径延长屈反射时长'],
    ['18-4', '18(4)', 18, 2, '先麻醉传入神经再麻醉传出神经'],
    ['18-5', '18(5)', 18, 2, '刺激 A 点腓肠肌收缩；刺激 B 点电表指针不偏转'],
    ['19-1', '19(1)', 19, 4, '隐性；2/3'],
    ['19-2', '19(2)', 19, 4, '一对；5∶1'],
    ['19-3', '19(3)', 19, 2, '1/2'],
    ['19-4', '19(4)', 19, 2, '3/16'],
    ['20-1', '20(1)', 20, 4, '分解者；三'],
    ['20-2', '20(2)', 20, 2, '1%~4%'],
    ['20-3', '20(3)', 20, 4, '6~10 天肉食和腐食动物平均捕获量显著增加，植食动物明显减少'],
    ['20-4', '20(4)', 20, 2, '与 1~5 天对照，评估人工光照是否产生不可逆影响'],
    ['21-1', '21(1)', 21, 2, '利用 PCR 获取目的基因'],
    ['21-2', '21(2)', 21, 2, 'T4'],
    ['21-3', '21(3)', 21, 2, '萎锈灵'],
    ['21-4', '21(4)', 21, 2, '443'],
    ['21-5', '21(5)', 21, 4, '①②④⑥；纤维素为碳源时导入 Pcbh2 和 yfp 的菌株发黄色荧光'],
  ];
  subDefs.forEach((d, i) => {
    questions.push({
      questionId: d[0], label: d[1], parent: String(d[2]), section: '三、非选择题（共 60 分）',
      index: 17 + i, type: 'short', fullScore: d[3], referenceAnswer: d[4],
    });
  });
  const exam = {
    id: 'bio-2024-yongzhou-2nd-mock',
    title: '2024届湖南省永州市高三第二次模拟考试·生物学',
    subject: '生物学',
    fullScore: 100,
    questions,
    createdAt: ts - 86400000,
    updatedAt: ts - 3600000,
    source: '2024届湖南省永州市高三第二次模拟生物试题（试题正文+答案解析）',
    note: '非选择题逐空分值原卷未标注，按每题 12 分分配。',
  };

  const people = [
    { id: 'S-P1', name: '张思远', examNo: '240101', kind: 'allPending' },
    { id: 'S-P2', name: '李雨桐', examNo: '240102', kind: 'graded' },
    { id: 'S-P3', name: '王浩然', examNo: '240103', kind: 'partial' },
  ];
  const wrongMap = {
    'S-P1': { 4: 'A', 10: 'B' },
    'S-P2': {},
    'S-P3': { 1: 'A', 4: 'A', 8: 'B', 13: 'A', 14: 'CD', 16: 'BC' },
  };
  const parseLetters = (raw) => String(raw || '').toUpperCase().replace(/[^A-Z]/g, '').split('').sort().join('');

  const sheets = [];
  const results = [];
  people.forEach((p, pi) => {
    const wrong = wrongMap[p.id] || {};
    const answers = {};
    const details = [];
    let subSeen = 0;
    questions.forEach((q) => {
      const isObj = q.type === 'choice';
      const raw = isObj ? (wrong[q.questionId] !== undefined ? wrong[q.questionId] : q.referenceAnswer) : q.referenceAnswer;
      answers[q.questionId] = raw;
      if (isObj) {
        let score = 0;
        let comment = '回答正确';
        let resultLocal = true;
        if (q.partialScore !== undefined) {
          const st = parseLetters(raw);
          const exp = parseLetters(q.referenceAnswer);
          if (st === exp) { score = q.fullScore; comment = '全部选对（' + st + '）'; }
          else if (st && st.split('').every((c) => exp.includes(c))) { score = q.partialScore; comment = '选对但不全（' + st + '），得 ' + q.partialScore + ' 分'; }
          else { score = 0; comment = '有错选（' + st + '）'; }
        } else if (raw === q.referenceAnswer) {
          score = q.fullScore;
        } else if (!raw) {
          score = 0; comment = '学生未作答';
        } else {
          score = 0; comment = '回答错误';
        }
        details.push({
          questionId: q.questionId, index: q.index, type: q.type, score, fullScore: q.fullScore,
          comment, hitPoints: score > 0 ? ['本地答案比对通过'] : [], missedPoints: score < q.fullScore ? ['失分'] : [],
          local: resultLocal, confidence: 1, reviewRequested: false,
        });
        return;
      }
      subSeen += 1;
      if (p.kind === 'allPending' || (p.kind === 'partial' && subSeen > 12)) {
        details.push({
          questionId: q.questionId, index: q.index, type: q.type, score: 0, fullScore: q.fullScore,
          comment: '未评分：主观题需人工评分（或配置 AI 后重试）',
          hitPoints: [], missedPoints: [], local: false, confidence: 0,
          reviewRequested: true, pending: true,
        });
        return;
      }
      // 已评分的主观题：每 3 题给半分的边界情况，前两题带人工改分留痕
      const base = subSeen % 3 === 0 ? Math.round(q.fullScore / 2) : q.fullScore;
      const withAdj = pi === 1 && subSeen <= 2;
      const from = base - 1;
      details.push({
        questionId: q.questionId, index: q.index, type: q.type,
        score: withAdj ? base : base, fullScore: q.fullScore,
        comment: withAdj ? '人工评分：按评分要点给分' : '要点基本齐全',
        hitPoints: base > 0 ? ['答出关键要点'] : [],
        missedPoints: base < q.fullScore ? ['要点不完整'] : [],
        local: false, confidence: withAdj ? 1 : 0.82,
        reviewRequested: false,
        ...(withAdj ? {
          originalScore: from,
          adjustments: [{ at: ts - 1800000, from, to: base, note: '按评分要点给分' }],
        } : {}),
      });
    });
    const total = Math.round(details.reduce((s, d) => s + d.score, 0) * 100) / 100;
    const fullTotal = details.reduce((s, d) => s + d.fullScore, 0);
    const pend = details.filter((d) => d.pending).length;
    const rev = details.filter((d) => d.reviewRequested).length;
    const parts = [];
    if (pend > 0) parts.push(pend + ' 题待评');
    if (rev > 0) parts.push(rev + ' 题需复核');
    sheets.push({
      id: p.id, examId: exam.id, name: p.name, examNo: p.examNo, answers,
      source: 'paste', importedAt: ts - 7200000 + pi * 60000, updatedAt: ts - 7200000 + pi * 60000,
    });
    results.push({
      submissionId: p.id, name: p.name, examNo: p.examNo,
      details, total, fullTotal, comment: parts.join('，'), gradedAt: ts - 3600000,
    });
  });
  return { version: 1, exam, sheets, results, updatedAt: ts - 1800000 };
}

const previewExam = buildPreviewExamArchive();
const previewExamSummary = {
  id: previewExam.exam.id,
  title: previewExam.exam.title,
  subject: previewExam.exam.subject,
  questionCount: previewExam.exam.questions.length,
  fullScore: previewExam.exam.fullScore,
  sheetCount: previewExam.sheets.length,
  resultCount: previewExam.results.length,
  pendingCount: previewExam.results.reduce(
    (n, r) => n + r.details.filter((d) => d.pending).length, 0,
  ),
  updatedAt: previewExam.updatedAt,
};

window.gradingExam = {
  getSettings: async () => ({
    ai: {
      provider: 'deepseek',
      baseUrl: 'https://api.deepseek.com/v1',
      apiKey: 'sk-PREVIEW-PLACEHOLDER-NOT-A-REAL-KEY',
      model: 'deepseek-chat',
      temperature: 0.2,
      maxTokens: 4096,
      timeoutMs: 60000,
      disableThinking: true,
    },
    general: { theme: 'light', exportDir: 'C:\\exports', pollIntervalMs: 800 },
    autoDefaults: { mode: 'steady', throttleMs: 1200, maxPapers: 50, nextPaperTimeoutMs: 15000 },
  }),
  // settings:save 的契约是 Partial<AppSettings>，桩也照 Partial 回填，
  // 不要在这里断言成完整对象——那会掩盖真实的结构错误（本文件已经踩过一次）。
  saveSettings: async (patch) => ({
    ai: {
      provider: 'deepseek',
      baseUrl: 'https://api.deepseek.com/v1',
      apiKey: 'sk-PREVIEW',
      model: 'deepseek-chat',
      temperature: 0.2,
      maxTokens: 4096,
      timeoutMs: 60000,
      disableThinking: true,
      ...(patch && patch.ai ? patch.ai : {}),
    },
    general: { theme: 'light', exportDir: 'C:\\exports', pollIntervalMs: 800, ...(patch && patch.general ? patch.general : {}) },
    autoDefaults: { mode: 'steady', throttleMs: 1200, maxPapers: 50, nextPaperTimeoutMs: 15000, ...(patch && patch.autoDefaults ? patch.autoDefaults : {}) },
  }),
  getUsage: async () => ({ prompt: 18420, completion: 3915, total: 22335, costCNY: 0.41 }),
  resetUsage: async () => ({ prompt: 0, completion: 0, total: 0, costCNY: 0 }),
  getAppInfo: async () => ({
    version: '0.1.0',
    // 与 AppInfo 真实结构保持一致（§7.4：假桥漂移编译期发现不了）。
    // 预览里演示"便携模式"，因为它最能体现这个字段的意义。
    storeSource: 'portable',
    electron: '45.0.0',
    node: '24.11.0',
    chrome: '140.0.0',
    storePath: 'C:\\Users\\PREVIEW\\AppData\\Roaming\\Grading_exam\\config.json',
  }),
  getLogHistory: async () => [
    { ts: now - 5200, level: 'info', message: '应用启动 · Grading_exam 0.1.0' },
    { ts: now - 4800, level: 'info', message: '已加载设置：模型 deepseek-v4，温度 0.20' },
    { ts: now - 4100, level: 'ok', message: '已打开阅卷窗口：https://YOUR_PLATFORM/exam/123' },
    { ts: now - 3600, level: 'warn', message: '元素拾取：题目区域尚未拾取，请先在页面上点击目标位置' },
    { ts: now - 2900, level: 'ok', message: '已拾取「题目区域」：x812 y364 · div' },
    { ts: now - 2100, level: 'info', message: '多次评分结果：6 / 6.5 / 6 → 取中位数 6/10；3 次运行结果接近（极差 0.5 分，中位数 6），差异在可接受范围。' },
    { ts: now - 1500, level: 'warn', message: '⚠ 系统性盲区（各次都漏）：单位' },
    { ts: now - 800, level: 'error', message: '第 2 次运行失败：TIMEOUT（网络类失败已自动重试 1 次）' },
  ],
  writeLog: async () => undefined,
  pickFile: async () => ({ canceled: false, paths: ['C:\\samples\\answer-01.png'] }),
  pickDir: async () => ({ canceled: false, path: 'C:\\exports' }),
  // F3.4 假桥：返回 1 张真实可解码的 SVG 图（黑白条纹）——
  // 预览的 Edge 能真解码算出灰度统计，展示「可识别」徽标的真实分支。
  // 与 paperAggregate 假桥同一理由：真实形状才能让断言抓到字段名写错。
  readImages: async () => {
    const svg =
      '<svg xmlns="http://www.w3.org/2000/svg" width="64" height="48">' +
      '<rect width="64" height="48" fill="#ffffff"/><rect width="16" height="48" fill="#111111"/></svg>';
    return {
      ok: true,
      errors: [],
      images: [
        { fileName: 'answer-01.png', dataUrl: 'data:image/svg+xml;base64,' + btoa(svg), bytes: 1284 },
      ],
    };
  },

  aiOptimizeCriteria: async () => ({
    ok: true,
    result: {
      scoringPoints: ['得分点1: 5分', '得分点2: 5分'],
      supplementaryCorrect: ['等价代数解法亦可给分'],
      supplementaryIncorrect: ['缺少单位扣1分'],
      rawText: '{}',
    },
  }),

  browserOpen: async () => ({ ok: true }),
  browserNavigate: async () => ({ ok: true }),
  windowCompact: async (enable) => ({ ok: true, isCompact: Boolean(enable) }),
  recoveryCheck: async () => ({ hasCrash: false }),
  recoverySave: async () => ({ ok: true }),
  recoveryClear: async () => ({ ok: true }),
  browserClose: async () => ({ ok: true }),

  pickerStart: async () => ({ ok: true }),
  pickerCancel: async () => ({ ok: true }),
  pickerCoordinate: async () => ({ ok: true }),
  // 回显两项：题目区域 + 分数框已拾取，提交按钮未拾取，
  // 这样截图里能同时看到「已拾取」与「未拾取」两种视觉状态。
  pickerState: async () => ({
    // BrowserStateSnapshot 的完整形状。缺字段会让面板读到 undefined 而不报错——
    // 之前这里就漏了 open/url/kernel/pendingPick，面板显示的窗口状态是假的。
    open: true,
    url: 'https://platform.example.com/grading/paper/12345',
    kernel: 'chrome',
    pendingPick: null,
    fingerprint: 'preview-fingerprint-0000',
    picks: {
      questionRegion: {
        kind: 'questionRegion', mode: 'element', topX: 812, topY: 364,
        localX: 412, localY: 214, framePath: [], selector: 'role=group[name="第 3 题"]',
        candidates: [
          { kind: 'role', selector: 'role=group[name="第 3 题"]', score: 100 },
          { kind: 'testid', selector: '[data-testid="q3-body"]', score: 88 },
          { kind: 'css', selector: '.exam-question-body', score: 30 },
        ],
        width: 620, height: 180, tag: 'div', inIframe: false, pickedAt: now - 2900,
      },
      scoreInput: {
        kind: 'scoreInput', mode: 'element', topX: 1180, topY: 522,
        localX: 780, localY: 372, framePath: [], selector: 'role=spinbutton[name="得分"]',
        candidates: [
          { kind: 'role', selector: 'role=spinbutton[name="得分"]', score: 100 },
          { kind: 'label', selector: 'label="得分"', score: 92 },
          { kind: 'id', selector: '#a1b2c3d4e5f60718', score: 20 },
        ],
        width: 96, height: 32, tag: 'input', inIframe: false, pickedAt: now - 1800,
      },
    },
  }),
  captureQuestion: async () => ({ ok: true, base64: 'iVBORw0KGgoAAAANSUhEUg'.repeat(60) }),
  checkDrift: async () => ({ changed: false }),

  // ⚠ 这里**刻意不提供 invoke 逃生口**：真实的 Window 类型是
  // `Omit<typeof api, 'invoke'>`，渲染层拿不到任意通道的调用能力。
  // 假桥比真桥多出这个能力，就会让"渲染层绕过契约"的代码在预览里跑通、
  // 到真机上才炸 —— 预览的职责是复现真实约束，不是放宽它。

  onLog: () => () => undefined,
  onUsage: () => () => undefined,
  onPick: () => () => undefined,
  onProgress: () => () => undefined,
  onBrowserClosed: () => () => undefined,
  onAwaitConfirm: () => () => undefined,

  /* ---- 阅卷任务（考试档案）假桥：与 exam:* 四个通道对应 ---- */
  examList: async () => [previewExamSummary],
  examGet: async (id) => (id === previewExam.exam.id ? previewExam : null),
  examSave: async () => ({ ok: true }),
  examDelete: async () => ({ ok: true }),

  // Phase 4：解析与导出。返回**真实形状**的假结果，
  // 让界面能渲染出"解析成功 + 警告"和"解析失败 + 原因"两种状态。
  parseFile: async (filePath) => {
    const name = String(filePath || '').split(/[\\/]/).pop() || 'unknown.txt';
    if (name.endsWith('.pdf')) {
      // 演示失败分支：界面必须能显示原因码与中文说明
      return {
        ok: false, name, ext: '.pdf', code: 'SCANNED_PDF',
        message: '这个 PDF 共 12 页，几乎提取不到文字，应该是扫描件或整页图片。本软件不做 OCR。',
      };
    }
    return {
      ok: true, name, ext: '.docx', charCount: 1284, pageCount: 4,
      text: '一、选择题（每题 3 分）\n1. 下列关于碳酸钙的说法正确的是（ ）\n...',
      warnings: [{ code: 'PARTIAL_TEXT', message: '有 1 页没有提取到文字（可能是图片页），请核对。' }],
    };
  },
  exportExcel: async (p) => ({ ok: true, path: String(p?.outPath || 'C:\\exports\\report.xlsx') }),
  exportMarkdown: async (p) => ({ ok: true, path: String(p?.outPath || 'C:\\exports\\report.md') }),

  /*
   * 整卷聚合的假实现。刻意返回**一份真实的报告形状**（含 null 统计），
   * 而不是空对象：界面若字段名写错，空对象会让它静默显示占位，
   * 真实形状才能让 ui:verify 的文案断言抓到问题。
   */
  paperAggregate: async (p) => {
    const results = Array.isArray(p?.results) ? p.results : [];
    const count = results.length;
    return {
      paperId: String(p?.paperId || 'DEMO'),
      paperTitle: String(p?.paperTitle || '预览试卷'),
      results,
      stats: {
        count,
        average: count > 0 ? 22 : null,
        max: count > 0 ? 22 : null,
        min: count > 0 ? 22 : null,
        passRate: count > 0 ? 1 : null,
        fullTotal: 25,
        mixedFullScore: false,
        numberValid: true,
        distribution: [
          { bucket: '0~59%', count: 0 },
          { bucket: '60~69%', count: 0 },
          { bucket: '70~79%', count: 0 },
          { bucket: '80~89%', count: 0 },
          { bucket: '90~100%', count },
        ],
        lossRanking: [],
        byType: [{ type: 'calc', count: 1, avgScoreRate: 0.9, reviewRate: 0 }],
      },
      generatedAt: Date.now(),
    };
  },

  /* ---- AI ---- */
  // ⚠ AICallResult 的字段名：诊断信息叫 `diag`（不是 diagnostic），
  // 评分类结构化结果叫 `grade`（不是 result）。写错不报错，
  // 只是读出来永远是 undefined —— 这正是本轮修过的一类缺陷。
  aiGrade: async () => ({
    ok: true,
    text: '{"score":8,"confidence":0.86}',
    usage: { promptTokens: 812, completionTokens: 168, totalTokens: 980 },
    diag: { model: 'preview-model', finishReason: 'stop', httpStatus: 200, thinkingDisabled: true },
    grade: {
      score: 8,
      comment:
        'M(CaCO₃) = 40 + 12 + 16×3 = 100 g/mol 的计算完全正确，也标注了单位。' +
        '但式中 16×3 未单独写出，扣 2 分。',
      hitPoints: ['写出相对原子质量求和式', '结果 100 正确', '标注了单位 g/mol'],
      missedPoints: ['未单独写出 16×3 = 48 这一步'],
      confidence: 0.86,
      reviewRequested: false,
      warnings: ['模型把「相对分子质量」说成了「摩尔质量」，术语已在校验中纠正'],
      promptVersion: 'p1',
      promptHash: 'a1b2c3d4e5f60718',
    },
  }),

  aiParsePaper: async () => ({
    ok: true,
    text: '{"questions":[]}',
    usage: { promptTokens: 1240, completionTokens: 420, totalTokens: 1660 },
    diag: { model: 'preview-model', finishReason: 'stop', httpStatus: 200 },
    data: { questions: [] },
  }),

  // 多次运行（自一致性）：界面要能看出"模型自己都不一致"的证据
  aiGradeMulti: async () => ({
    ok: true,
    text: '{}',
    usage: { promptTokens: 2400, completionTokens: 500, totalTokens: 2900 },
    diag: { model: 'preview-model', finishReason: 'stop' },
    grade: {
      score: 8,
      comment: '三次运行结果一致。',
      hitPoints: ['写出求和式'],
      missedPoints: ['未写出 16×3'],
      confidence: 0.86,
      reviewRequested: false,
      warnings: [],
      promptVersion: 'p1',
      promptHash: 'a1b2c3d4e5f60718',
      ensemble: {
        runs: 3,
        scores: [8, 8, 7.5],
        disagreement: 0.05,
        agreement: 'consistent',
        commonMisses: ['未写出 16×3'],
        contradictoryPoints: [],
      },
    },
  }),

  aiExtractRubric: async () => ({
    ok: true,
    rubric: {
      stem: '题目题干',
      questionType: 'short',
      fullScore: 10,
      referenceAnswer: '参考答案',
      scoringPoints: ['得分点1: 5分', '得分点2: 5分'],
    },
    usage: { prompt: 0, completion: 0, total: 0, costCNY: 0 },
  }),
  aiVisionAnswers: async () => ({
    ok: true,
    text: '{}',
    usage: { promptTokens: 3200, completionTokens: 300, totalTokens: 3500 },
    diag: { model: 'preview-vision', finishReason: 'stop' },
    data: { answers: [] },
  }),

  aiTest: async () => ({
    ok: true,
    text: 'pong',
    usage: { promptTokens: 8, completionTokens: 2, totalTokens: 10 },
    diag: { model: 'preview-model', finishReason: 'stop', httpStatus: 200 },
  }),

  /*
   * 连续阅卷（Phase 5）。预览里这三个方法**只做假响应**：
   *   · auto:start 返回 ok:true，让面板切到"运行中"的样子
   *   · auto:stop / auto:confirm 返回 ok:true
   * 注意：预览**不模拟 evt:progress 推送**，所以"运行中 N 份"
   * 在预览里会停在 0 份——这是刻意留白，不假装预览能演示进度。
   */
  /* 页面探测：预览里返回"未打开浏览器"的确定性结果，不假装能读真实页面 */
  pageRead: async () => ({ ok: false, error: '预览环境没有真实阅卷窗口' }),
  autoStart: async () => ({ ok: true }),
  autoStop: async () => ({ ok: true }),
  autoConfirm: async () => ({ ok: true }),

  /* ---- 客观题本地比对（零网络零 token） ---- */
  // 特意演示 suspect 分支：学生写了选项内容而不是字母。
  // 真实实现里这个分支**不给分且要求人工确认**，界面必须能看到它，
  // 否则这个最容易被忽略的分支就永远没被人看过。
  compareObjective: async () => ({
    verdict: 'suspect',
    awarded: false,
    normalized: '碳酸钙的摩尔质量',
    expected: 'B',
    reason: '学生填写的是选项内容而非选项字母，无法自动确认对应关系，需人工核对。',
    needsReview: true,
  }),

  /*
   * ---- 复核队列（P1-8） ----
   *
   * 刻意造出**四种状态各一条**，并摆出两个最有价值的边界：
   *   · corrected：模型分 5 → 当前分 6。界面必须同时显示两个数，否则
   *     "老师改之前模型给了几分"这个唯一可回溯的证据就看不到了
   *   · pending 且理由有三条：验证多理由标签与警示的就地显示
   * 假数据覆盖不到的分支，在预览里永远没人看过。
   */
  reviewQueue: async () => ({
    items: [
      {
        id: 'P1::第17题',
        paperId: 'P1',
        questionNo: '第17题',
        subject: '数学',
        createdAt: Date.now() - 3600000,
        updatedAt: Date.now() - 1800000,
        original: {
          score: 5,
          comment: '步骤基本完整，单位换算有误',
          hitPoints: ['列方程', '求解正确'],
          missedPoints: ['单位换算'],
          confidence: 0.62,
          reviewRequested: true,
          warnings: [],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        effective: {
          score: 6,
          comment: '步骤基本完整，单位换算有误',
          hitPoints: ['列方程', '求解正确', '单位换算'],
          missedPoints: [],
          confidence: 0.62,
          reviewRequested: false,
          warnings: [],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        reasons: ['low_confidence', 'extreme_score'],
        status: 'corrected',
        history: [
          {
            at: Date.now() - 1800000,
            by: '张老师',
            fromScore: 5,
            toScore: 6,
            markedHit: ['单位换算'],
            markedMissed: [],
            note: '单位换算正确，应给分',
          },
        ],
        fullScore: 6,
      },
      {
        id: 'P1::第18题',
        paperId: 'P1',
        questionNo: '第18题',
        subject: '数学',
        createdAt: Date.now() - 600000,
        updatedAt: Date.now() - 600000,
        original: {
          score: 4,
          comment: '思路方向正确但结论缺失',
          hitPoints: ['设未知数'],
          missedPoints: ['列不等式', '得出结论'],
          confidence: 0.48,
          reviewRequested: true,
          warnings: ['score 字段是字符串 "4"，已转换为数字'],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        effective: {
          score: 4,
          comment: '思路方向正确但结论缺失',
          hitPoints: ['设未知数'],
          missedPoints: ['列不等式', '得出结论'],
          confidence: 0.48,
          reviewRequested: true,
          warnings: ['score 字段是字符串 "4"，已转换为数字'],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        reasons: ['low_confidence', 'output_warnings', 'ensemble_disagreement'],
        status: 'pending',
        history: [],
        fullScore: 8,
      },
      {
        id: 'P1::第19题',
        paperId: 'P1',
        questionNo: '第19题',
        subject: '数学',
        createdAt: Date.now() - 900000,
        updatedAt: Date.now() - 300000,
        original: {
          score: 3,
          comment: '仅写出公式',
          hitPoints: ['写出公式'],
          missedPoints: ['代入计算'],
          confidence: 0.88,
          reviewRequested: false,
          warnings: [],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        effective: {
          score: 3,
          comment: '仅写出公式',
          hitPoints: ['写出公式'],
          missedPoints: ['代入计算'],
          confidence: 0.88,
          reviewRequested: false,
          warnings: [],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        reasons: ['model_requested'],
        status: 'confirmed',
        history: [
          {
            at: Date.now() - 300000,
            by: '',
            fromScore: 3,
            toScore: 3,
            markedHit: [],
            markedMissed: [],
            note: '人工确认模型结果正确',
          },
        ],
        fullScore: 10,
      },
      {
        id: 'P1::第20题',
        paperId: 'P1',
        questionNo: '第20题',
        subject: '数学',
        createdAt: Date.now() - 1200000,
        updatedAt: Date.now() - 900000,
        original: {
          score: 0,
          comment: '未作答',
          hitPoints: [],
          missedPoints: ['全部'],
          confidence: 0.55,
          reviewRequested: true,
          warnings: [],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        effective: {
          score: 0,
          comment: '未作答',
          hitPoints: [],
          missedPoints: ['全部'],
          confidence: 0.55,
          reviewRequested: false,
          warnings: [],
          promptVersion: 'v1',
          promptHash: 'demo',
        },
        reasons: ['extreme_score'],
        status: 'excluded',
        history: [
          {
            at: Date.now() - 900000,
            by: '张老师',
            fromScore: 0,
            toScore: 0,
            markedHit: [],
            markedMissed: [],
            note: '该生缺考，本题不计入统计',
          },
        ],
        fullScore: 10,
      },
    ],
    stats: {
      total: 4,
      pending: 1,
      corrected: 1,
      confirmed: 1,
      excluded: 1,
      // 1 修正 / (1 修正 + 1 确认) = 0.5
      correctionRate: 0.5,
      netScoreDelta: 1,
    },
    // 刻意给非零值：验证"队列可能不完整"这条警告在预览里真的会被渲染。
    // 若恒为 0，这条警告永远没人看过。
    invalidDropped: 1,
  }),
  reviewCorrect: async () => ({ ok: true, warnings: [] }),
  reviewVerdict: async () => ({ ok: true }),
  reviewRemove: async () => ({ ok: true, removed: 1 }),
};

// 让自动化脚本能判断"界面确实水合成功了"，而不是只看截图猜
window.addEventListener('DOMContentLoaded', () => {
  setTimeout(() => {
    const root = document.getElementById('root');
    const ok = Boolean(root && root.children.length > 0);
    document.title = ok ? 'PREVIEW_RENDER_OK' : 'PREVIEW_RENDER_FAIL';
  }, 600);
});
