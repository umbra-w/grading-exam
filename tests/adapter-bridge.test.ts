// @vitest-environment jsdom
/**
 * 页面读取桥单测 —— 用七天真实 DOM 夹具驱动，验证"接平台"这一步真的能读页面。
 *
 * 覆盖三类真实失败：
 *   1. 页面不是批改页（登录页/列表页）却继续自动化
 *   2. 没命中平台却"猜一个"去读（串台）
 *   3. 读不到答卷还继续填分（填到空处/别人卷上）
 */
import { beforeAll, describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { canStartGrading, readPage, summarizePage } from '@main/page/adapter-bridge';

const FIXTURE = resolve(import.meta.dirname, 'fixtures/platforms/qitian-review.html');

// jsdom 不做布局，getBoundingClientRect 恒为 0；而适配包的可见性判定要求非零矩形。
// 与 adapter-qitian.test.ts 保持同一套桩，否则 readPaper/readScoreUnits 会全空。
beforeAll(() => {
  Element.prototype.getBoundingClientRect = function () {
    return { width: 100, height: 20, top: 0, left: 0, right: 100, bottom: 20, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
  };
});

function mountFixture(): Document {
  const html = readFileSync(FIXTURE, 'utf8');
  const doc = document.implementation.createHTMLDocument('t');
  doc.documentElement.innerHTML = html;
  return doc;
}

const QITIAN_URL = new URL('https://yj.7net.cc/Review?examId=1');

describe('命中七天网络', () => {
  it('能识别平台、批次页特征、评分单元与题目键', () => {
    const r = readPage({ url: QITIAN_URL, doc: mountFixture() });
    expect(r.adapterId).toBe('qitian');
    expect(r.detected).toBe(true);
    expect(r.units.length).toBeGreaterThan(0);
    expect(r.problems).toEqual([]);
    expect(canStartGrading(r).ok).toBe(true);
  });

  it('能读到答卷身份（去签名后的图片键）', () => {
    const r = readPage({ url: QITIAN_URL, doc: mountFixture() });
    expect(r.paper).not.toBeNull();
    expect(r.paper!.identity.length).toBeGreaterThan(0);
  });

  it('概况文案包含平台名与评分框数量', () => {
    const r = readPage({ url: QITIAN_URL, doc: mountFixture() });
    const text = summarizePage(r);
    expect(text).toContain('七天');
    expect(text).toContain('评分框');
  });
});

describe('未命中平台：绝不猜', () => {
  it('陌生域名返回 adapterId=null 且禁止自动化', () => {
    const url = new URL('https://some-other-platform.example.com/review');
    const r = readPage({ url, doc: mountFixture() });
    expect(r.adapterId).toBeNull();
    expect(canStartGrading(r).ok).toBe(false);
    expect(r.problems.join('|')).toContain('没有匹配的适配包');
  });
});

describe('不是批改页', () => {
  it('空页面 detected=false 并给出原因', () => {
    document.documentElement.innerHTML = '<body><div>登录页</div></body>';
    const r = readPage({ url: QITIAN_URL, doc: document });
    expect(r.detected).toBe(false);
    expect(canStartGrading(r).ok).toBe(false);
    expect(r.problems.join('|')).toContain('三特征');
  });
});

describe('提交前校验', () => {
  it('传入期望快照时给出 submitCheck；图未变则 ok', () => {
    const doc = mountFixture();
    const first = readPage({ url: QITIAN_URL, doc });
    const second = readPage({ url: QITIAN_URL, doc, expected: first.paper! });
    expect(second.submitCheck).not.toBeNull();
    // 夹具里分数框为空 → 校验会报"为空或非数字"，这是正确行为
    expect(second.submitCheck!.ok).toBe(false);
    expect(second.submitCheck!.reasons.join('|')).toContain('分数为空或不是纯数值');
  });
});
