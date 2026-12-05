/**
 * 场景 S1：合成答题卡 → OMR 填涂识别 → 准确率实测。
 *
 * 目的不是"跑通"，而是**给出一个数字**：在受控的成像条件下，
 * `detectBubbleMarks` 的逐题准确率是多少、误差来自哪一类样本。
 * 这批数字不能替代真实扫描件实测（那仍需真机 + 真实答卷），
 * 但它能把"哪些条件会翻车"从猜测变成有据可查的边界。
 */
import { describe, expect, it } from 'vitest';
import { detectBubbleMarks } from '../../src/renderer/sheet/omr';
import { renderBubbleRow } from '../../sim/lib/bubbles';
import type { BubbleRowSpec } from '../../sim/lib/bubbles';

interface Row {
  label: string;
  matrix: number[][];
  truth: string[];
  allowMultiple: boolean;
}

interface Measure {
  total: number;
  exact: number;
  wrong: string[];
}

function measure(rows: Row[]): Measure {
  let exact = 0;
  const wrong: string[] = [];
  for (const r of rows) {
    const res = detectBubbleMarks(r.matrix, { optionCount: 4, allowMultiple: r.allowMultiple });
    const got = res.recognizedAnswer;
    const want = r.truth.join('');
    if (got === want) exact++;
    else wrong.push(`${r.label}: 期望「${want || '空白'}」得到「${got || '空白'}」`);
  }
  return { total: rows.length, exact, wrong };
}

function pct(m: Measure): string {
  return `${((m.exact / m.total) * 100).toFixed(1)}% (${m.exact}/${m.total})`;
}

function build(specs: BubbleRowSpec[], allowMultiple = false): Row[] {
  return specs.map((s, i) => {
    const row = renderBubbleRow(s, i + 1);
    return { label: row.label, matrix: row.matrix, truth: row.truth, allowMultiple };
  });
}

describe('S1 OMR 仿真：受控成像条件下的识别准确率', () => {
  it('四选项单选题：干净扫描件应逐题全对', () => {
    const cases = ['A', 'B', 'C', 'D'].flatMap((truth) =>
      Array.from({ length: 25 }, () => ({ truth: [truth] })),
    );
    const m = measure(build(cases));
    console.log(`[S1] 干净单选：${pct(m)}`);
    if (m.wrong.length) console.log('  误差样本：', m.wrong.slice(0, 5));
    expect(m.exact).toBe(m.total);
  });

  it('方向性阴影（左上偏暗 60 级）下仍应识别', () => {
    const cases = ['A', 'B', 'C', 'D'].flatMap((truth) =>
      Array.from({ length: 25 }, () => ({ truth: [truth], shadow: 60 })),
    );
    const m = measure(build(cases));
    console.log(`[S1] 阴影响应：${pct(m)}`);
    expect(m.exact / m.total).toBeGreaterThanOrEqual(0.95);
  });

  it('像素噪声（±12）与偏灰纸（235）下仍应识别', () => {
    const noisy = ['A', 'B', 'C', 'D'].flatMap((truth) =>
      Array.from({ length: 25 }, () => ({ truth: [truth], noise: 12 })),
    );
    const gray = ['A', 'B', 'C', 'D'].flatMap((truth) =>
      Array.from({ length: 25 }, () => ({ truth: [truth], paperGray: 235 })),
    );
    const mn = measure(build(noisy));
    const mg = measure(build(gray));
    console.log(`[S1] 噪声 ±12：${pct(mn)}；偏灰纸 235：${pct(mg)}`);
    expect(mn.exact / mn.total).toBeGreaterThanOrEqual(0.95);
    expect(mg.exact / mg.total).toBeGreaterThanOrEqual(0.95);
  });

  it('未填涂的题：必须判为空白（空白 ≠ 做错，这一步弄反会把整卷判成全错）', () => {
    const m = measure(build(Array.from({ length: 40 }, () => ({ truth: [] as string[] }))));
    console.log(`[S1] 空白识别：${pct(m)}`);
    expect(m.exact).toBe(m.total);
  });

  it('多选模式：涂 A+C 必须原样返回 AC', () => {
    const m = measure(
      build([{ truth: ['A', 'C'] }, { truth: ['B', 'D'] }, { truth: ['A', 'B', 'D'] }], true),
    );
    console.log(`[S1] 多选：${pct(m)}`);
    expect(m.exact).toBe(m.total);
  });

  it('已知盲区：淡铅笔（灰 170，高于阈值 150）被静默判为"未作答"', () => {
    // 这不是"测试通过"，而是把**当前实现的边界**钉住：
    // 灰度 170 的涂点不满足 val < 150，整行被判空白且 confidence=0.95。
    // 后果是"学生涂了但被判未作答"——与"做错"不等价，必须进复核。
    const row = renderBubbleRow({ truth: ['B'], inkGray: 170 }, 7);
    const res = detectBubbleMarks(row.matrix, { optionCount: 4 });
    console.log(
      `[S1] 淡铅笔 170：isBlank=${res.isBlank} answer=「${res.recognizedAnswer}」confidence=${res.confidence}`,
    );
    expect(res.isBlank).toBe(true);
    expect(res.recognizedAnswer).toBe('');
  });

  it('已知盲区：单选模式下涂了两个点，会返回两位字母而不是"可疑"', () => {
    // 真实考场上"改过答案没擦干净"极常见。当前实现对等深度的双涂
    // 直接返回 "AB"（confidence 按最高项算），下游 compareObjective 会判错，
    // 而不是判"可疑"。这里同样是把边界钉住，不是认可它。
    const row = renderBubbleRow({ truth: ['A'], strayMarks: ['B'] }, 11);
    const res = detectBubbleMarks(row.matrix, { optionCount: 4, allowMultiple: false });
    console.log(`[S1] 双涂单模：answer=「${res.recognizedAnswer}」confidence=${res.confidence}`);
    expect(res.recognizedAnswer).toBe('AB');
    expect(res.isBlank).toBe(false);
  });
});
