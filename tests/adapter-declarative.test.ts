// @vitest-environment jsdom
/**
 * 声明式适配器单测：差分生成 + 解释为只读契约。
 *
 * 重点：
 *   · 域名必须后缀精确匹配（近似域名返回 false，防串台）
 *   · 只有提交按钮的页面不算批改页
 *   · 换卷后图片身份变化要能被 checkSubmit 拦住
 *   · 满分读不到时返回 null（**不猜**）
 */
import { describe, it, expect } from 'vitest';
import {
  createDeclarativeAdapter,
  diffSnapshots,
  matchSpecUrl,
  type DeclarativeAdapterSpec,
  type ElementSnapshot,
  type RecordingSnapshot,
} from '@shared/adapters/declarative';

const spec: DeclarativeAdapterSpec = {
  id: 'demo',
  name: '演示平台',
  urlMatch: { hostSuffixes: ['yj.example.com'], excludeHosts: ['old.example.com'] },
  paperSource: { kind: 'dom-img', selectors: ['#paperImage img'] },
  scoreSink: {
    kind: 'input-list',
    selectors: ['input.score'],
    maxScoreSource: { kind: 'text-regex', scopeCss: '.q', pattern: '(\\d+(?:\\.\\d+)?)\\s*分' },
  },
  submitTrigger: { selectors: ['button#submit'] },
};

function el(over: Partial<ElementSnapshot> & { path: string }): ElementSnapshot {
  return { tag: 'div', width: 100, height: 40, ...over };
}

describe('URL 匹配', () => {
  it('后缀命中', () => {
    expect(matchSpecUrl(spec, new URL('https://yj.example.com/record'))).toBe(true);
  });
  it('排除域名返回 false', () => {
    expect(matchSpecUrl(spec, new URL('https://old.example.com/record'))).toBe(false);
  });
  it('★ 近似域名返回 false（防串台）', () => {
    expect(matchSpecUrl(spec, new URL('https://yj-example.com.evil.cn/record'))).toBe(false);
    expect(matchSpecUrl(spec, new URL('https://notexample.com/record'))).toBe(false);
  });
});

describe('快照差分', () => {
  const before: RecordingSnapshot = {
    phase: 'before-submit',
    elements: [
      el({ path: 'div>img', tag: 'img', width: 900, height: 400, srcKey: 'k1' }),
      el({ path: 'div>input', tag: 'input', width: 80, height: 30, interacted: true, value: '8' }),
      el({ path: 'div>button', tag: 'button', width: 100, height: 40, clicked: true }),
      el({ path: 'div>span', tag: 'span', width: 60, height: 20 }),
    ],
  };
  const after: RecordingSnapshot = {
    phase: 'after-submit',
    elements: [
      el({ path: 'div>img', tag: 'img', width: 900, height: 400, srcKey: 'k2' }),
      el({ path: 'div>input', tag: 'input', width: 80, height: 30, value: '' }),
      el({ path: 'div>button', tag: 'button', width: 100, height: 40 }),
      el({ path: 'div>span', tag: 'span', width: 60, height: 20 }),
    ],
  };

  it('识别题图（面积大且 src 变化）', () => {
    expect(diffSnapshots(before, after).paperSourcePaths).toEqual(['div>img']);
  });

  it('识别分数框与提交按钮', () => {
    const d = diffSnapshots(before, after);
    expect(d.scoreSinkPaths).toEqual(['div>input']);
    expect(d.submitTriggerPaths).toEqual(['div>button']);
  });

  it('识别不到时给具体警告（不是静默空结果）', () => {
    const d = diffSnapshots({ phase: 'before-submit', elements: [] }, { phase: 'after-submit', elements: [] });
    expect(d.warnings.length).toBeGreaterThanOrEqual(3);
    expect(d.warnings.join('|')).toContain('题图');
  });
});

describe('解释器', () => {
  function mount(): Document {
    document.body.innerHTML = `
      <div id="paperImage"><img src="https://cdn.example.com/p1.jpg?Signature=abc" /></div>
      <div class="q"><span>第 20 题（12 分）</span><input class="score" value="" /></div>
      <button id="submit">提交</button>
    `;
    return document;
  }

  it('detect 三特征齐备才为 true', () => {
    const doc = mount();
    const a = createDeclarativeAdapter(spec);
    expect(a.detect(doc)).toBe(true);
    doc.body.innerHTML = '<button id="submit">提交</button>';
    expect(a.detect(doc)).toBe(false);
  });

  it('readPaper 用去签名后的稳定键', () => {
    const a = createDeclarativeAdapter(spec);
    const p = a.readPaper(mount());
    expect(p).not.toBeNull();
    expect(p!.imageKeys[0]).toContain('p1.jpg');
    expect(p!.imageKeys[0]).not.toContain('Signature');
  });

  it('readScoreUnits 从邻近文本读满分', () => {
    const a = createDeclarativeAdapter(spec);
    const units = a.readScoreUnits(mount());
    expect(units).toHaveLength(1);
    expect(units[0]!.maxScore).toBe(12);
  });

  it('读不到满分时为 null（不猜）', () => {
    const noHint: DeclarativeAdapterSpec = {
      ...spec,
      scoreSink: { kind: 'input-list', selectors: ['input.score'], maxScoreSource: { kind: 'none' } },
    };
    expect(createDeclarativeAdapter(noHint).readScoreUnits(mount())[0]!.maxScore).toBeNull();
  });

  it('★ checkSubmit：空分数 / 图片已换 都要拦', () => {
    const a = createDeclarativeAdapter(spec);
    const doc = mount();
    const paper = a.readPaper(doc)!;
    const bad = a.checkSubmit(doc, paper);
    expect(bad.ok).toBe(false);
    expect(bad.reasons.join('|')).toContain('为空或非数字');

    (doc.querySelector('input.score') as HTMLInputElement).value = '8';
    expect(a.checkSubmit(doc, paper).ok).toBe(true);

    // 换卷：图片身份变化
    (doc.querySelector('#paperImage img') as HTMLImageElement).src = 'https://cdn.example.com/p2.jpg';
    const swapped = a.checkSubmit(doc, paper);
    expect(swapped.ok).toBe(false);
    expect(swapped.reasons.join('|')).toContain('已变');
  });

  it('超分要拦', () => {
    const a = createDeclarativeAdapter(spec);
    const doc = mount();
    (doc.querySelector('input.score') as HTMLInputElement).value = '99';
    const r = a.checkSubmit(doc, a.readPaper(doc)!);
    expect(r.reasons.join('|')).toContain('超过满分');
  });
});
