/**
 * 七天网络 · 回评页（`/record`）只读适配变体。
 *
 * 为什么单独一个包（2026-12-06 真机发现）：
 *   回评页与批改页是**两套 DOM**，不是"同一页面的不同状态"：
 *
 *   | 元素   | 批改页 `/Review`            | 回评页 `/record`        |
 *   |--------|------------------------------|--------------------------|
 *   | 题图   | `#paperImage .reviewimg img` | `#paperimag img`         |
 *   | 分数框 | `#dutailBot input#tbsN`      | `#txtDFen` / `#txtGFen`  |
 *   | 提交   | `#subfen`                    | **不存在**               |
 *
 * 用批改页选择器读回评页会全部落空；而如果"兜底抓任意 img"，会把页头二维码、
 * 客服图标当成答题图。所以宁可读不到，也不能猜。
 *
 * 能力边界：**只读**。回评是查看已批结果，没有提交按钮，这里不提供任何写操作。
 */

import {
  isVisible,
  maxScoreFromOnkeydown,
  parseScore,
  snapshotOf,
  stableImageKey,
} from './types';
import type { PaperSnapshot, PlatformAdapter, ScoreUnit, SubmitCheck } from './types';

/** 回评页用的选择器（按 2026-12-06 真机 DOM 采集） */
export const QITIAN_REVIEW_SELECTORS = {
  /** 答题图：容器 id 是 `paperimag`（比批改页少一个 e） */
  ANSWER_IMAGE: '#paperimag img',
  /** 得分 / 给分两个只读文本 */
  SCORE_INPUT: '#txtDFen, #txtGFen',
  /** 回评页没有提交按钮——留空选择器，checkSubmit 恒不支持 */
  SUBMIT: '',
} as const;

function isYjHost(hostname: string): boolean {
  const host = hostname.toLowerCase();
  return host === 'yj.7net.cc' || host === 'yj5.7net.cc';
}

/** 可见性 + 有尺寸；jsdom 下依赖测试桩 */
function visible(el: Element): boolean {
  return isVisible(el);
}

export const qitianReviewAdapter: PlatformAdapter = {
  id: 'qitian-review',
  name: '七天网络（回评只读）',

  matches(url) {
    if (!isYjHost(url.hostname)) return false;
    // 只认回评页；批改页 `/Review` 归 qitian 包，避免两包同域冲突
    return url.pathname === '/record';
  },

  /**
   * 回评页的"批改页特征"只有两个：答题图 + 得分框。
   * 没有提交按钮是**这个页面的正常形态**，不是缺特征。
   */
  detect(doc) {
    const hasImage = doc.querySelectorAll(QITIAN_REVIEW_SELECTORS.ANSWER_IMAGE).length > 0;
    const hasScore = doc.querySelectorAll(QITIAN_REVIEW_SELECTORS.SCORE_INPUT).length > 0;
    return hasImage && hasScore;
  },

  readTaskKey(url) {
    const km = url.searchParams.get('km');
    const th = url.searchParams.get('th');
    if (!km || !th) return null;
    return `qitian-review|${url.searchParams.get('yjType') || 'yj'}|${km}|${th}`;
  },

  readPaper(doc): PaperSnapshot | null {
    const imgs = [...doc.querySelectorAll(QITIAN_REVIEW_SELECTORS.ANSWER_IMAGE)].filter(visible);
    return snapshotOf(imgs.map((el) => stableImageKey((el as HTMLImageElement).src || '')));
  },

  readScoreUnits(doc): ScoreUnit[] {
    const units: ScoreUnit[] = [];
    for (const el of doc.querySelectorAll(QITIAN_REVIEW_SELECTORS.SCORE_INPUT)) {
      const input = el as HTMLInputElement;
      if (input.type === 'hidden' || !visible(input)) continue;
      const label =
        input.id === 'txtDFen' ? '评阅得分' : input.id === 'txtGFen' ? '给分' : (input.id || '分数');
      // 回评页没有 onkeydown 满分约定，读不到就给 null（不猜）
      units.push({
        id: input.id || `score:${units.length + 1}`,
        label,
        maxScore: maxScoreFromOnkeydown(input.getAttribute('onkeydown')),
      });
    }
    return units;
  },

  /** 回评页只读：任何提交都被拒绝，且给出明确原因 */
  checkSubmit(doc, expected): SubmitCheck {
    const paper = this.readPaper(doc);
    const units = this.readScoreUnits(doc);
    const values: (number | null)[] = units.map((u) => {
      const el = doc.getElementById(u.id) as HTMLInputElement | null;
      return parseScore(el?.value ?? '');
    });
    const reasons = ['回评页是只读查看，不支持提交（要提交请到待阅卷的批改页）'];
    if (!paper) reasons.push('读不到答题图');
    else if (paper.identity !== expected.identity) reasons.push('答题图已变化：当前页不是评分时的那份卷');
    return { ok: false, reasons, values };
  },
};
