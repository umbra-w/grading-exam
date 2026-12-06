/**
 * 页面读取桥 —— 把「解析适配包 → 读页面现状」收成一次调用。
 *
 * 为什么需要这一层：`resolveAdapter` 只回答"这是哪个平台"，而执行层真正要问的是
 * 四个更具体的问题：
 *   1. 这页是不是批改页（三特征齐备）？
 *   2. 当前是哪份卷（稳定身份）？
 *   3. 有多少个可写入的评分单元、各自满分多少？
 *   4. 现在能不能提交（图没换、分数齐、按钮可用）？
 *
 * 把它们收在一个纯函数里，执行层（auto-runner / browser，均为薄绑定）只负责
 * 喂 `Document` 和 `URL`，读页面逻辑全部可被 jsdom 覆盖。
 *
 * 纪律：**没命中平台时返回 `unknown`，绝不猜**。猜一个适配包去读页面，
 * 就是 AI-Marker-Suite 那次"把好分数的卷当自己的处理"的同款事故。
 */

import { resolveAdapter } from '@shared/adapters';
import type { PaperSnapshot, PlatformAdapter, ScoreUnit, SubmitCheck } from '@shared/adapters';

export interface PageReadResult {
  /** 命中的适配包 id；未命中为 null */
  adapterId: string | null;
  adapterName: string | null;
  /** 页面是否具备批改页三特征 */
  detected: boolean;
  /** 题目级键（同一题换学生不变） */
  taskKey: string | null;
  /** 当前答卷快照；页面未加载完为 null */
  paper: PaperSnapshot | null;
  /** 可写入的评分单元 */
  units: ScoreUnit[];
  /** 提交前校验；未传 expected 时为 null */
  submitCheck: SubmitCheck | null;
  /** 逐条可读问题；空数组 = 一切正常 */
  problems: string[];
}

export interface ReadPageInput {
  url: URL;
  doc: Document;
  /** 期望的答卷快照（提交前校验用）；不传则跳过校验 */
  expected?: PaperSnapshot;
}

/**
 * 读当前页面。任何一步失败都写进 `problems`，而不是抛错——
 * 执行层需要的是"能不能继续 + 为什么不能"，不是一个异常。
 */
export function readPage(input: ReadPageInput): PageReadResult {
  const { url, doc, expected } = input;
  const problems: string[] = [];
  const base: PageReadResult = {
    adapterId: null,
    adapterName: null,
    detected: false,
    taskKey: null,
    paper: null,
    units: [],
    submitCheck: null,
    problems,
  };

  let adapter: PlatformAdapter | null = null;
  try {
    adapter = resolveAdapter(url);
  } catch (e) {
    // 多包命中属于配置冲突：宁可整页停用，也不能随便挑一个
    problems.push(`适配包冲突：${(e as Error).message}`);
    return base;
  }
  if (!adapter) {
    problems.push(`当前页面没有匹配的适配包（${url.hostname}），不做任何自动化操作`);
    return base;
  }
  base.adapterId = adapter.id;
  base.adapterName = adapter.name;

  try {
    base.detected = adapter.detect(doc);
  } catch (e) {
    problems.push(`批次页检测抛错：${(e as Error).message}`);
    return base;
  }
  if (!base.detected) {
    problems.push('页面不具备批改页三特征（题图 + 分数框 + 提交按钮），可能是登录页/列表页');
    return base;
  }

  try {
    base.taskKey = adapter.readTaskKey(url, doc);
  } catch (e) {
    problems.push(`读取题目键失败：${(e as Error).message}`);
  }
  try {
    base.paper = adapter.readPaper(doc);
    if (!base.paper) problems.push('读不到当前答卷（图片可能仍在加载）');
  } catch (e) {
    problems.push(`读取答卷失败：${(e as Error).message}`);
  }
  try {
    base.units = adapter.readScoreUnits(doc);
    if (!base.units.length) problems.push('页面没有可写入的评分单元');
  } catch (e) {
    problems.push(`读取评分单元失败：${(e as Error).message}`);
  }
  if (expected) {
    try {
      base.submitCheck = adapter.checkSubmit(doc, expected);
      if (!base.submitCheck.ok) problems.push(...base.submitCheck.reasons);
    } catch (e) {
      problems.push(`提交前校验失败：${(e as Error).message}`);
    }
  }
  return base;
}

/** 能否安全开始填分：命中平台 + 批改页 + 有答卷 + 有评分单元 + 无问题 */
export function canStartGrading(r: PageReadResult): { ok: boolean; reason: string } {
  if (!r.adapterId) return { ok: false, reason: '未命中任何平台适配包' };
  if (!r.detected) return { ok: false, reason: '不是批改页' };
  if (!r.paper) return { ok: false, reason: '读不到当前答卷' };
  if (!r.units.length) return { ok: false, reason: '没有可写入的评分单元' };
  if (r.problems.length) return { ok: false, reason: r.problems[0]! };
  return { ok: true, reason: '' };
}

/** 平台概况：给界面显示"当前识别到哪个平台、几个评分框、满分多少" */
export function summarizePage(r: PageReadResult): string {
  if (!r.adapterId) return '未识别平台（不做自动化）';
  const units = r.units.length;
  const maxes = r.units
    .map((u) => u.maxScore)
    .filter((v): v is number => typeof v === 'number');
  const maxText = maxes.length === r.units.length && maxes.length ? `，满分 ${maxes.join('/')}` : '，满分未标注';
  return `${r.adapterName}：${units} 个评分框${maxText}${r.taskKey ? `，题目键 ${r.taskKey.slice(0, 24)}` : ''}`;
}
