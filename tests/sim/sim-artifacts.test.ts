/**
 * 场景 S0：产出仿真扫描件（PNG）与真值表。
 *
 * 为什么做成测试而不是独立脚本：`page/quality.ts` 内部是**无扩展名**的
 * ESM import（`../ai/prompts`），`node --experimental-strip-types` 解析不了；
 * vitest 的解析器可以。与其为了跑一个生成器去改生产代码的 import 风格，
 * 不如让生成器跟着测试跑 —— 顺带每次 `pnpm test` 都验证一遍生成器没坏。
 *
 * 产出：`sim/artifacts/*.png` + `ground-truth.csv`（不入库，见 .gitignore）。
 */
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { parsePngSize } from '../../src/main/page/quality';
import { composePage, renderBubbleRow } from '../../sim/lib/bubbles';
import type { BubbleRowSpec } from '../../sim/lib/bubbles';
import { encodeGrayPng } from '../../sim/lib/png';

const CLEAN: BubbleRowSpec[] = [
  { truth: ['A'] },
  { truth: ['C'] },
  { truth: ['B'] },
  { truth: ['D'] },
  { truth: ['A'] },
  { truth: ['C'] },
  { truth: ['B'] },
  { truth: ['D'] },
  { truth: ['A', 'C'] },
  { truth: [] },
];

const CASES = [
  { file: 'scan-clean.png', condition: '干净扫描件', specs: CLEAN },
  {
    file: 'scan-shadow.png',
    condition: '左上偏暗60',
    specs: CLEAN.map((c) => ({ ...c, shadow: 60 })),
  },
  {
    file: 'scan-noisy.png',
    condition: '噪声12+灰纸235',
    specs: CLEAN.map((c) => ({ ...c, noise: 12, paperGray: 235 })),
  },
  {
    file: 'scan-light-pencil.png',
    condition: '淡铅笔170',
    specs: CLEAN.map((c) => ({ ...c, inkGray: 170 })),
  },
  {
    file: 'scan-double-mark.png',
    condition: '改答案未擦净',
    specs: CLEAN.map((c, i) => ({ ...c, strayMarks: [['B'], ['D'], ['C'], ['A']][i % 4]! })),
  },
];

describe('S0 仿真扫描件生成', () => {
  it('每张 PNG 都能被质量闸门读出正确尺寸，且真值表行数对得上', () => {
    const out = join(import.meta.dirname, '..', '..', 'sim', 'artifacts');
    mkdirSync(out, { recursive: true });
    const truth: string[] = ['file,row,condition,truth'];

    for (const c of CASES) {
      const rows = c.specs.map((s, i) => renderBubbleRow(s, i + 101).matrix);
      const page = composePage(rows);
      const png = encodeGrayPng(page);
      writeFileSync(join(out, c.file), png);

      const size = parsePngSize(new Uint8Array(png));
      console.log(
        `[S0] ${c.file} ${size?.width}×${size?.height} ${(png.length / 1024).toFixed(1)}KB — ${c.condition}`,
      );
      expect(size).not.toBeNull();
      expect(size!.width).toBe(page[0]!.length);
      expect(size!.height).toBe(page.length);

      c.specs.forEach((s, i) => truth.push(`${c.file},${i + 1},${c.condition},${s.truth.join('')}`));
    }

    writeFileSync(join(out, 'ground-truth.csv'), truth.join('\n') + '\n', 'utf8');
    expect(truth.length - 1).toBe(CASES.reduce((n, c) => n + c.specs.length, 0));
  });

  it('反向自检：垃圾字节不得被读成尺寸（否则"读得出"本身不可信）', () => {
    expect(parsePngSize(new Uint8Array(Array.from({ length: 24 }, (_, i) => i + 1)))).toBeNull();
    expect(parsePngSize(new Uint8Array(0))).toBeNull();
  });
});
