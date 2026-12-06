/**
 * 适配包注册表 —— URL → 唯一适配包。
 *
 * 关键约束（照 AI-Marker-Suite 的 `huahanyun` 事故修法）：
 * **没有命中时返回 null，绝不"兜底到最后一个包"**。
 * 该事故里一个无条件注册的适配器排在 bundle 末位，劫持了所有平台页面，
 * 把好分数的卷当成自己的处理。这类错误在类型检查与单测里都看不见，
 * 只会在真实页面上"批错卷"。
 */

import type { PlatformAdapter } from './types';
import { qitianAdapter } from './qitian';
import { qitianReviewAdapter } from './qitian-review';

/** 注册顺序 = 优先级；先命中先返回（目前各包域名互斥，顺序不影响结果） */
const ADAPTERS: PlatformAdapter[] = [qitianReviewAdapter, qitianAdapter];

export function listAdapters(): readonly PlatformAdapter[] {
  return ADAPTERS;
}

export function resolveAdapter(url: URL): PlatformAdapter | null {
  const hits = ADAPTERS.filter((a) => {
    try {
      return a.matches(url);
    } catch {
      return false;
    }
  });
  if (hits.length > 1) {
    // 多包命中说明域名划分有漏洞，宁可报错也不要静默选一个
    throw new Error(
      `多个适配包同时命中 ${url.href}：${hits.map((a) => a.id).join(', ')}（域名划分冲突）`,
    );
  }
  return hits[0] ?? null;
}

export { qitianAdapter, qitianReviewAdapter };
export type { PaperSnapshot, PlatformAdapter, ScoreUnit, SubmitCheck } from './types';
