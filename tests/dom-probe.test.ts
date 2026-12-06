/**
 * 页面探测单测 —— 主进程不解析 DOM，只解析页面回传的精简 JSON。
 *
 * 覆盖：
 *   · 注入脚本只读（不得出现 click / value= / insertText）
 *   · 三特征缺一即判"不是批改页"
 *   · 图片去签名：同一张图换签名后 identity 不变（否则会误判换卷）
 *   · 满分读不到给 null（不猜）
 *   · 页面跳登录要能识别
 */
import { describe, it, expect } from 'vitest';
import { buildProbeScript, parseProbeResult, selectorsOf } from '@main/page/dom-probe';

const SIGNED_A =
  'https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/abc.jpg?x-oss-process=image/auto-orient,0/crop,x_1205,y_383,w_909,h_368&OSSAccessKeyId=K1&Expires=111&Signature=aaa';
const SIGNED_B =
  'https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/abc.jpg?x-oss-process=image/auto-orient,0/crop,x_1205,y_383,w_909,h_368&OSSAccessKeyId=K1&Expires=222&Signature=bbb';

function payload(over: Partial<{ url: string; images: Array<{ src: string }>; units: Array<{ id: string; maxAttr: string }>; hasSubmit: boolean }> = {}) {
  return JSON.stringify({
    url: over.url ?? 'https://yj.7net.cc/Review?km=%E7%94%9F%E7%89%A9&th=20',
    images: over.images ?? [{ src: SIGNED_A }],
    units: over.units ?? [{ id: 'tbs1', maxAttr: 'inputByKey(event,0,1,12)' }],
    hasSubmit: over.hasSubmit ?? true,
  });
}

describe('选择器登记', () => {
  it('七天有登记，未知平台返回 null（不猜）', () => {
    expect(selectorsOf('qitian')).not.toBeNull();
    expect(selectorsOf('nope')).toBeNull();
  });
});

describe('注入脚本', () => {
  const sel = selectorsOf('qitian')!;
  const script = buildProbeScript(sel);

  it('包含平台选择器', () => {
    expect(script).toContain('#paperImage');
    expect(script).toContain('tbs');
    expect(script).toContain('#subfen');
  });

  it('★ 只读：不得出现点击、赋值、输入派发', () => {
    for (const bad of ['click(', 'insertText', '.value =', 'dispatchEvent', 'focus(']) {
      expect(script).not.toContain(bad);
    }
  });

  it('选择器语法错误不抛：每个候选都包在 try/catch 里', () => {
    expect(script).toContain('catch');
  });
});

describe('回传解析', () => {
  it('三特征齐备 → detected，且图片身份已去签名', () => {
    const r = parseProbeResult(payload(), 'yj.7net.cc');
    expect(r.detected).toBe(true);
    expect(r.paper).not.toBeNull();
    expect(r.units).toHaveLength(1);
    expect(r.problems).toEqual([]);
  });

  it('★ 同一张图换签名后 identity 不变（防误判换卷）', () => {
    const a = parseProbeResult(payload({ images: [{ src: SIGNED_A }] }));
    const b = parseProbeResult(payload({ images: [{ src: SIGNED_B }] }));
    expect(a.paper!.identity).toBe(b.paper!.identity);
  });

  it('没有图 → 不是批改页', () => {
    const r = parseProbeResult(payload({ images: [] }));
    expect(r.detected).toBe(false);
    expect(r.problems.join('|')).toContain('答题图');
  });

  it('没有分数框 → 不是批改页', () => {
    const r = parseProbeResult(payload({ units: [] }));
    expect(r.detected).toBe(false);
    expect(r.problems.join('|')).toContain('分数输入框');
  });

  it('没有提交按钮 → 不是批改页（列表页也有按钮，必须三特征同框）', () => {
    const r = parseProbeResult(payload({ hasSubmit: false }));
    expect(r.detected).toBe(false);
    expect(r.problems.join('|')).toContain('提交按钮');
  });

  it('满分读不到给 null（不猜）', () => {
    const r = parseProbeResult(payload({ units: [{ id: 'tbs1', maxAttr: '' }] }));
    expect(r.units[0]!.maxScore).toBeNull();
  });

  it('满分能从 onkeydown 读出', () => {
    const r = parseProbeResult(payload());
    expect(r.units[0]!.maxScore).toBe(12);
  });

  it('页面跳登录（host 变了）要报出来', () => {
    const r = parseProbeResult(payload({ url: 'https://www.7net.cc/login' }), 'yj.7net.cc');
    expect(r.problems.join('|')).toContain('跳转');
  });

  it('非法 JSON 不抛，给出可读原因', () => {
    const r = parseProbeResult('not json');
    expect(r.detected).toBe(false);
    expect(r.problems.join('|')).toContain('合法 JSON');
  });
});


describe('回评页：不要求提交按钮', () => {
  it('★ requireSubmit=false 时，无提交按钮也能判为可读页', () => {
    const r = parseProbeResult(payload({ hasSubmit: false }), undefined, { requireSubmit: false });
    expect(r.detected).toBe(true);
    expect(r.problems.join('|')).not.toContain('提交按钮');
    expect(r.units.length).toBeGreaterThan(0);
  });

  it('默认（批改页）仍要求提交按钮', () => {
    const r = parseProbeResult(payload({ hasSubmit: false }));
    expect(r.detected).toBe(false);
    expect(r.problems.join('|')).toContain('提交按钮');
  });

  it('回评页缺图仍不算可读（图是必需的）', () => {
    const r = parseProbeResult(payload({ images: [], hasSubmit: false }), undefined, { requireSubmit: false });
    expect(r.detected).toBe(false);
    expect(r.problems.join('|')).toContain('答题图');
  });
});
