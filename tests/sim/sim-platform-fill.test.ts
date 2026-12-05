/**
 * 场景 S3：真状态机 × 仿真平台 × 故障注入。
 *
 * 这是整套仿真里最重要的一组：它验证的是**有不可逆副作用**的那条链路
 * （往平台写分、点提交）。真实平台上这些故障都不会报错，只会在成绩单上
 * 留下一个看起来正常、实际是旧值的分数。
 *
 * 被测代码：`page/autoloop.ts` 的 `nextFillStep`（真状态机）
 * 执行环境：`sim/lib/platform.ts` 的可编程假平台（故障可注入）
 */
import { describe, expect, it } from 'vitest';
import { defaultLayout, MockPlatform } from '../../sim/lib/platform';
import type { FaultProfile } from '../../sim/lib/platform';

const LAYOUT = defaultLayout(12);

function run(profile: FaultProfile, score = '6.5', inputId = 'q1', maxAttempts = 3) {
  const platform = new MockPlatform(LAYOUT, profile);
  return platform.fill(inputId, score, { maxAttempts });
}

describe('S3 填分与提交：仿真平台上的状态机行为', () => {
  it('正常平台：值写进去、框架收到事件、无多余点击、绝不提交', () => {
    const r = run({ name: 'clean' });
    console.log(
      `[S3] clean：phase=${r.finalPhase} committed=${r.committedValue} clicks=${r.actions.filter((a) => a.kind === 'click').length} submitted=${r.submitted}`,
    );
    expect(r.finalPhase).toBe('done');
    expect(r.committedValue).toBe('6.5');
    expect(r.misclicks).toBe(0);
    expect(r.submitted).toBe(false);
    expect(r.fakeSuccess).toBe(false);
  });

  it('平台瞬时丢输入：重试一次后写入成功（且必须回读确认）', () => {
    const r = run({ name: 'drop-once', dropInserts: 1 });
    console.log(
      `[S3] drop-once：phase=${r.finalPhase} clicks=${r.actions.filter((a) => a.kind === 'click').length} committed=${r.committedValue}`,
    );
    expect(r.finalPhase).toBe('done');
    expect(r.committedValue).toBe('6.5');
    expect(r.actions.filter((a) => a.kind === 'click').length).toBeGreaterThanOrEqual(2);
  });

  it('平台持续丢输入：重试到上限后放弃，且不提交', () => {
    const r = run({ name: 'drop-always', dropInserts: 99 });
    console.log(`[S3] drop-always：phase=${r.finalPhase} reason=${r.failReason} submitted=${r.submitted}`);
    expect(r.finalPhase).toBe('gaveUp');
    expect(r.submitted).toBe(false);
    expect(r.committedValue).toBe('');
  });

  it('输入框被重渲染替换：判"需重新拾取"并立即停止重试', () => {
    const r = run({ name: 'element-gone', elementGoneAfterClicks: 0 });
    console.log(`[S3] element-gone：phase=${r.finalPhase} reason=${r.failReason}`);
    expect(r.finalPhase).toBe('gaveUp');
    expect(r.submitted).toBe(false);
  });

  it('回读不到值：不得判成功（unreadable 优先于 mismatch）', () => {
    const r = run({ name: 'unreadable', unreadable: true });
    console.log(`[S3] unreadable：phase=${r.finalPhase} reason=${r.failReason}`);
    expect(r.finalPhase).toBe('gaveUp');
    expect(r.fakeSuccess).toBe(false);
  });

  it('已知 P0 盲区：DOM 接受输入但框架不认，回读一致 → 状态机判成功，提交的是旧值', () => {
    // 这是自动填分最典型的假成功：insertText 落进了 DOM，
    // 但平台的受控组件没收到 input 事件，失焦后回滚。
    // 状态机按"回读一致"判 done —— 而框架里的值仍是空。
    // 该断言把这条链路的现状钉住：它**没有被任何检查兜住**。
    const r = run({ name: 'swallow-input-event', swallowInputEvent: true });
    console.log(
      `[S3] swallow：phase=${r.finalPhase} dom=「${r.domValue}」committed=「${r.committedValue}」fakeSuccess=${r.fakeSuccess}`,
    );
    expect(r.finalPhase).toBe('done');
    expect(r.fakeSuccess).toBe(true);
  });

  it('坐标偏移（zoom/DPR 未对齐）：点击落到别的元素，必须放弃而不是把分写错框', () => {
    // 46 个像素的纵向偏移就让点击落到下一题的分数框。
    const r = run({ name: 'coord-offset', coordinateOffset: { x: 0, y: 46 } });
    console.log(`[S3] coord-offset：phase=${r.finalPhase} misclicks=${r.misclicks} committed=${r.committedValue}`);
    expect(r.misclicks).toBeGreaterThan(0);
    expect(r.finalPhase).toBe('gaveUp');
    expect(r.committedValue).toBe('');
    expect(r.submitted).toBe(false);
  });

  it('已知 P0 盲区：点击落偏到"提交"按钮上，平台会真的提交', () => {
    // 布局是固定的：偏移 577px 恰好把分数框中心打到提交按钮上。
    // 状态机对"点击落点是什么元素"没有断言，误触即真实提交。
    const r = run({ name: 'misclick-submit', coordinateOffset: { x: 0, y: 577 }, submitIsLive: true });
    console.log(`[S3] misclick-submit：phase=${r.finalPhase} submitted=${r.submitted} misclicks=${r.misclicks}`);
    expect(r.submitted).toBe(true);
  });

  it('空分数：绝不写 0（空白分不等于 0 分）', () => {
    const r = run({ name: 'clean' }, '   ');
    console.log(`[S3] empty-score：phase=${r.finalPhase} reason=${r.failReason}`);
    expect(r.finalPhase).toBe('gaveUp');
    expect(r.committedValue).toBe('');
    expect(r.actions.some((a) => a.kind === 'click')).toBe(false);
  });

  it('不同分数字符串（6 / 6.0 / 全角６．５ / 50%）都能被写入并规范化', () => {
    for (const [score, want] of [
      ['6', '6'],
      ['6.0', '6.0'],
      ['６．５', '6.5'],
      ['50%', '50'],
    ] as const) {
      const r = run({ name: 'clean' }, score);
      console.log(`[S3] score=${score} → committed=${r.committedValue}`);
      expect(r.finalPhase).toBe('done');
      expect(r.committedValue).toBe(want);
    }
  });
});
