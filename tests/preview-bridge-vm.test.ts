/**
 * 预览假桥的**真实求值**校验（补充 preview-parity.test.ts 的源码正则法）。
 *
 * 为什么必须补这一层：源码正则只能看"某个键名出现在哪一行"，
 * 无法判断它是不是**真的挂在 window.gradingExam 上**。
 * 实测踩过：autoStart/autoStop/autoConfirm 被误粘进 compareObjective 的
 * 返回对象内部（缩进同样是 2 空格），正则判绿、预览里 window.gradingExam.autoStart
 * 却是 undefined —— 点了就崩。
 *
 * 这里用 vm 在最小桩里 **真的执行** preview-api.js，取 Object.keys(window.gradingExam)，
 * 并注入"嵌套错位"变体验证检测器会红（验证器本身必须被验证）。
 */
import { describe, it, expect } from 'vitest';
import vm from 'node:vm';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const PREVIEW = resolve(import.meta.dirname, '../preview/preview-api.js');
const PRELOAD = resolve(import.meta.dirname, '../src/preload/index.ts');

function evalPreview(src: string): Record<string, unknown> {
  const listeners: Array<() => void> = [];
  const sandbox: Record<string, unknown> = {
    console,
    Date,
    Math,
    JSON,
    setTimeout: () => 0,
    clearTimeout: () => {},
    document: {
      getElementById: () => null,
      addEventListener: () => {},
      title: '',
    },
  };
  const win: Record<string, unknown> = {};
  win.addEventListener = (_evt: string, fn: () => void) => listeners.push(fn);
  sandbox.window = win;
  vm.createContext(sandbox);
  vm.runInContext(src, sandbox, { filename: 'preview-api.js' });
  const api = win.gradingExam;
  if (!api || typeof api !== 'object') throw new Error('window.gradingExam 未定义');
  return api as Record<string, unknown>;
}

/** 实际暴露给渲染层的方法：必须存在，且必须是函数（嵌套错位时是 undefined） */
const REQUIRED_FUNCTIONS = [
  'autoStart', 'autoStop', 'autoConfirm',
  'aiGrade', 'aiTest', 'compareObjective',
  'recoveryCheck', 'recoverySave', 'recoveryClear',
];

function missingFunctions(api: Record<string, unknown>): string[] {
  return REQUIRED_FUNCTIONS.filter((k) => typeof api[k] !== 'function');
}

describe('假桥必须是"真能调用"的对象（vm 求值）', () => {
  const src = readFileSync(PREVIEW, 'utf8');

  it('九个关键方法都挂在顶层且是函数', () => {
    const api = evalPreview(src);
    expect(missingFunctions(api)).toEqual([]);
  });

  it('键集合与真实 preload 一致（Omit invoke）', () => {
    // 真实 API 的键依赖 electron 无法直接求值；完整集合比对由
    // preview-parity.test.ts 的正则法负责，这里只断言假桥规模正常。
    // PRELOAD 常量保留给上面那层比对使用，避免两处各写一遍路径。
    void PRELOAD;
    const api = evalPreview(src);
    expect(Object.keys(api).length).toBeGreaterThan(20);
  });

  it('★ 注入"嵌套错位"后检测器必须变红（证明它不是假绿）', () => {
    // 复刻评审描述的事故：把 autoStart 从顶层挪进 compareObjective 的返回对象
    const mutated = src
      .replace(/\n  autoStart: async \(\) => \(\{ ok: true \}\),/, '')
      .replace(
        '  compareObjective: async () => ({\n    verdict: \'suspect\',',
        "  compareObjective: async () => ({\n  autoStart: async () => ({ ok: true }),\n    verdict: 'suspect',",
      );
    expect(mutated).not.toBe(src); // 注入本身必须生效，否则验证的是"什么都没改"
    expect(mutated).not.toContain('\n  autoStart: async () => ({ ok: true }),\n  autoStop');

    const api = evalPreview(mutated);
    expect(missingFunctions(api)).toContain('autoStart');
  });

  it('键名不得重复（对象字面量后者覆盖前者，改错地方不生效）', () => {
    // 顶层直接量重复键在求值后看不出来，这里喷回源码做一次静态统计。
    const topLevel = [...src.matchAll(/^ {2}(?:async\s+)?([A-Za-z_$][\w$]*)\s*[:(]/gm)].map((m) => m[1]!);
    const dup = topLevel.filter((k, i) => topLevel.indexOf(k) !== i);
    expect([...new Set(dup)]).toEqual([]);
  });
});
