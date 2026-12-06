// @vitest-environment jsdom
/**
 * 七天回评页只读适配变体单测。
 *
 * 背景：真机发现回评页 `/record` 与批改页 `/Review` 是两套 DOM。
 * 本包只读——能读图与分数，但任何提交都被拒绝。
 */
import { beforeAll, describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { qitianReviewAdapter, QITIAN_REVIEW_SELECTORS } from '@shared/adapters/qitian-review';
import { resolveAdapter } from '@shared/adapters';

const FIXTURE = resolve(import.meta.dirname, 'fixtures/platforms/qitian-record.html');

beforeAll(() => {
  Element.prototype.getBoundingClientRect = function () {
    return { width: 100, height: 20, top: 0, left: 0, right: 100, bottom: 20, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
  };
});

function loadDoc(html = readFileSync(FIXTURE, 'utf8')): Document {
  const doc = document.implementation.createHTMLDocument('t');
  doc.documentElement.innerHTML = html;
  return doc;
}

const urlOf = (p: string) => new URL('https://yj.7net.cc' + p);
const RECORD = '/record?km=%E7%94%9F%E7%89%A9&yjType=yj&th=20&viewIndex=0';

describe('命中范围', () => {
  it('只认 /record，不认 /Review', () => {
    expect(qitianReviewAdapter.matches(urlOf(RECORD))).toBe(true);
    expect(qitianReviewAdapter.matches(urlOf('/Review?th=20'))).toBe(false);
  });

  it('别的域名不命中', () => {
    expect(qitianReviewAdapter.matches(new URL('https://www.haofenshu.com/record'))).toBe(false);
    expect(qitianReviewAdapter.matches(new URL('https://7net.cc.evil.com/record'))).toBe(false);
  });

  it('★ resolveAdapter 对 /record 与 /Review 分派到不同包（不冲突）', () => {
    expect(resolveAdapter(urlOf(RECORD))?.id).toBe('qitian-review');
    expect(resolveAdapter(urlOf('/Review?th=20'))?.id).toBe('qitian');
  });
});

describe('读页面', () => {
  it('detect：图 + 分数框即为可读页（回评页没有提交按钮是正常的）', () => {
    expect(qitianReviewAdapter.detect(loadDoc())).toBe(true);
  });

  it('detect：缺图不通过', () => {
    const doc = loadDoc('<div id="scoreArea"><input id="txtDFen" type="text"></div>');
    expect(qitianReviewAdapter.detect(doc)).toBe(false);
  });

  it('readPaper：用 paperimag 去签名后取身份', () => {
    const p = qitianReviewAdapter.readPaper(loadDoc());
    expect(p).not.toBeNull();
    expect(p!.imageKeys[0]).toContain('71bb0d4f');
    expect(p!.imageKeys[0]).not.toContain('Signature');
  });

  it('★ 用批改页选择器读回评页会落空（证明两套 DOM 不能混用）', () => {
    const doc = loadDoc();
    expect(doc.querySelectorAll('#paperImage .reviewimg img').length).toBe(0);
    expect(doc.querySelectorAll('#dutailBot input[id^="tbs"]').length).toBe(0);
    expect(doc.querySelectorAll(QITIAN_REVIEW_SELECTORS.ANSWER_IMAGE).length).toBe(1);
  });

  it('readScoreUnits：两个只读框，标签可读，满分不猜', () => {
    const units = qitianReviewAdapter.readScoreUnits(loadDoc());
    expect(units.map((u) => u.id)).toEqual(['txtDFen', 'txtGFen']);
    expect(units[0]!.label).toBe('评阅得分');
    expect(units[0]!.maxScore).toBeNull();
  });

  it('readTaskKey：同一题换学生不变', () => {
    const k1 = qitianReviewAdapter.readTaskKey(urlOf(RECORD), loadDoc());
    const k2 = qitianReviewAdapter.readTaskKey(urlOf(RECORD + '&paperId=abc'), loadDoc());
    expect(k1).toBe(k2);
    expect(k1).toContain('qitian-review');
  });
});

describe('只读边界', () => {
  it('★ checkSubmit 恒拒绝，并说明原因', () => {
    const doc = loadDoc();
    const paper = qitianReviewAdapter.readPaper(doc)!;
    const r = qitianReviewAdapter.checkSubmit(doc, paper);
    expect(r.ok).toBe(false);
    expect(r.reasons.join('|')).toContain('只读');
  });

  it('图变了也要报出来（不能静默）', () => {
    const doc = loadDoc();
    const r = qitianReviewAdapter.checkSubmit(doc, { imageKeys: ['other'], identity: 'other' });
    expect(r.reasons.join('|')).toContain('已变化');
  });

  it('读出当前分数值（供"回评核对"用）', () => {
    const doc = loadDoc();
    (doc.getElementById('txtDFen') as HTMLInputElement).value = '8';
    const r = qitianReviewAdapter.checkSubmit(doc, qitianReviewAdapter.readPaper(doc)!);
    expect(r.values).toContain(8);
  });
});
