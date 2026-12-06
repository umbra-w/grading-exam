// @vitest-environment jsdom
/**
 * 七天网络适配包单测 —— 用重建的批改页夹具跑真实选择器与守卫逻辑。
 *
 * 覆盖的四类真实翻车：
 *  1. 串台：近似域名（yj5 / qt7）必须不进这个包
 *  2. 换卷：OSS 签名每次抖动，但同一份卷的稳定键必须相同
 *  3. 缺分/超分：提交前必须逐条报原因，而不是一个 false
 *  4. 假成功：按钮 disabled、图片变化时必须拒绝
 */
import { describe, it, expect, beforeAll } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { qitianAdapter, QITIAN_SELECTORS } from '@shared/adapters/qitian';
import { resolveAdapter, listAdapters } from '@shared/adapters';
import { maxScoreFromOnkeydown, parseScore, stableImageKey, snapshotOf } from '@shared/adapters/types';

const FIXTURE = readFileSync(resolve(__dirname, 'fixtures/platforms/qitian-review.html'), 'utf8');

/** jsdom 不做布局，getBoundingClientRect 恒为 0；可见性判定需要非零矩形 */
beforeAll(() => {
  Element.prototype.getBoundingClientRect = function () {
    return { width: 100, height: 20, top: 0, left: 0, right: 100, bottom: 20, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
  };
});

function loadDoc(html = FIXTURE): Document {
  const doc = document.implementation.createHTMLDocument('t');
  doc.documentElement.innerHTML = html;
  return doc;
}

function urlOf(path: string): URL {
  return new URL('https://yj.7net.cc' + path);
}

describe('注册与命中', () => {
  it('批改页命中；回评页交给 qitian-review（两页 DOM 不同）；新版 yj5 与其他域名不命中', () => {
    expect(qitianAdapter.matches(urlOf('/Review?th=20&km=%E7%94%9F%E7%89%A9&yjType=yj'))).toBe(true);
    // /record 由 qitian-review 负责：批改页选择器读不到回评页元素（真机已确认）
    expect(qitianAdapter.matches(urlOf('/record?th=20&km=x'))).toBe(false);
    expect(resolveAdapter(urlOf('/record?th=20&km=x'))?.id).toBe('qitian-review');
    expect(qitianAdapter.matches(new URL('https://yj5.7net.cc/#/MarkIng?id=1'))).toBe(false);
    expect(qitianAdapter.matches(new URL('https://www.haofenshu.com/minions/x'))).toBe(false);
    expect(qitianAdapter.matches(new URL('https://7net.cc.evil.com/Review'))).toBe(false);
  });

  it('resolveAdapter 无命中返回 null，不兜底', () => {
    expect(resolveAdapter(new URL('https://example.com/Review'))).toBeNull();
    expect(resolveAdapter(urlOf('/Review?th=20&km=x'))?.id).toBe('qitian');
    expect(listAdapters().length).toBeGreaterThan(0);
  });
});

describe('批改页三特征', () => {
  it('图 + 分数框 + 提交齐全才算批改页', () => {
    expect(qitianAdapter.detect(loadDoc())).toBe(true);
    expect(qitianAdapter.detect(loadDoc(FIXTURE.replace(/<input class="subfen"[\s\S]*?>/, '')))).toBe(false);
    expect(qitianAdapter.detect(loadDoc(FIXTURE.replace(/<span class="reviewimg">[\s\S]*?<\/span>/, '')))).toBe(false);
    expect(qitianAdapter.detect(loadDoc(FIXTURE.replace(/<div id="dutailBot">[\s\S]*?<\/div>\s*<\/div>/, '')))).toBe(false);
  });
});

describe('稳定图片键', () => {
  it('签名/缓存参数不影响同一份卷的判定', () => {
    const a = 'https://yjimage.oss-cn-hangzhou.aliyuncs.com/a/b.jpg?x-oss-process=image/auto-orient,0/crop,x_1,y_2,w_3,h_4&OSSAccessKeyId=K&Expires=1&Signature=aaa';
    const b = 'https://yjimage.oss-cn-hangzhou.aliyuncs.com/a/b.jpg?x-oss-process=image/auto-orient,0/crop,x_1,y_2,w_3,h_4&OSSAccessKeyId=K&Expires=2&Signature=bbb&_t=999';
    expect(stableImageKey(a)).toBe(stableImageKey(b));
  });

  it('裁切区域不同视为不同图（否则同一答题卡不同题区会撞键）', () => {
    const a = 'https://x.com/a.jpg?x-oss-process=image/crop,x_1,y_2,w_3,h_4';
    const b = 'https://x.com/a.jpg?x-oss-process=image/crop,x_9,y_9,w_3,h_4';
    expect(stableImageKey(a)).not.toBe(stableImageKey(b));
  });

  it('非法/空地址返回 null，不编造键', () => {
    expect(stableImageKey('')).toBeNull();
    expect(stableImageKey('data:image/png;base64,AAA')).toBeNull();
    expect(snapshotOf([null, null])).toBeNull();
  });
});

describe('评分单元与满分', () => {
  it('从 onkeydown 读满分，不执行页面代码', () => {
    expect(maxScoreFromOnkeydown('inputByKey(event,0,1,10)')).toBe(10);
    expect(maxScoreFromOnkeydown('inputByKey(event, 1, 2, 6.5)')).toBe(6.5);
    expect(maxScoreFromOnkeydown('inputByKey(event,0,1)')).toBeNull();
    expect(maxScoreFromOnkeydown(null)).toBeNull();
  });

  it('读到 #tbs1 与满分 10，标签来自 .timuArea', () => {
    const units = qitianAdapter.readScoreUnits(loadDoc());
    expect(units).toHaveLength(1);
    expect(units[0]!.id).toBe('tbs1');
    expect(units[0]!.maxScore).toBe(10);
    expect(units[0]!.label).toContain('第20题');
  });

  it('分数只接受纯数值：8/10、6分、空串都是 null', () => {
    expect(parseScore('8')).toBe(8);
    expect(parseScore('8.5')).toBe(8.5);
    expect(parseScore(' 6 ')).toBe(6);
    expect(parseScore('8/10')).toBeNull();
    expect(parseScore('6分')).toBeNull();
    expect(parseScore('')).toBeNull();
  });
});

describe('提交守卫', () => {
  function withValue(value: string, html = FIXTURE): { doc: Document; expected: NonNullable<ReturnType<typeof qitianAdapter.readPaper>> } {
    const doc = loadDoc(html);
    (doc.getElementById('tbs1') as HTMLInputElement).value = value;
    const expected = qitianAdapter.readPaper(doc);
    if (!expected) throw new Error('fixture 没有答题图');
    return { doc, expected };
  }

  it('分数齐全合法时放行', () => {
    const { doc, expected } = withValue('8');
    const r = qitianAdapter.checkSubmit(doc, expected);
    expect(r.ok).toBe(true);
    expect(r.reasons).toEqual([]);
    expect(r.values).toEqual([8]);
  });

  it('空分被拒，并给出具体原因', () => {
    const { doc, expected } = withValue('');
    const r = qitianAdapter.checkSubmit(doc, expected);
    expect(r.ok).toBe(false);
    expect(r.reasons.join('|')).toContain('为空或不是纯数值');
  });

  it('超过满分被拒', () => {
    const { doc, expected } = withValue('11');
    const r = qitianAdapter.checkSubmit(doc, expected);
    expect(r.ok).toBe(false);
    expect(r.reasons.join('|')).toContain('超过满分 10');
  });

  it('换卷（图片 identity 变化）被拒', () => {
    const { doc, expected } = withValue('8');
    doc.querySelector('#paperImage img')!.setAttribute(
      'src',
      'https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/other.jpg?x-oss-process=image/crop,x_1,y_1,w_2,h_2',
    );
    const r = qitianAdapter.checkSubmit(doc, expected);
    expect(r.ok).toBe(false);
    expect(r.reasons.join('|')).toContain('答题图已变化');
  });

  it('按钮 disabled 被拒', () => {
    const { doc, expected } = withValue('8');
    (doc.getElementById('subfen') as HTMLInputElement).disabled = true;
    const r = qitianAdapter.checkSubmit(doc, expected);
    expect(r.ok).toBe(false);
    expect(r.reasons.join('|')).toContain('禁用');
  });

  it('选择器常量与夹具一致（防止改名后静默失效）', () => {
    const doc = loadDoc();
    expect(doc.querySelector(QITIAN_SELECTORS.SUBMIT)).not.toBeNull();
    expect(doc.querySelectorAll(QITIAN_SELECTORS.SCORE_INPUT)).toHaveLength(1);
    expect(doc.querySelectorAll(QITIAN_SELECTORS.ANSWER_IMAGE)).toHaveLength(1);
  });
});
