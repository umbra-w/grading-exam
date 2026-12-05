/**
 * 仿真网阅平台（**行为模型**，不是 DOM）。
 *
 * ── 为什么需要它 ────────────────────────────────────────────────
 * 真实阅卷平台上的失败模式全都是"无声"的：值看着写进去了但框架没收到、
 * 输入框被重渲染替换、坐标在缩放后偏了几十像素点到了提交按钮。
 * 这些在本机无法用真账号复现，而它们恰恰是自动填分唯一值得验证的东西。
 *
 * 所以把平台抽象成"接收点击/输入/回读，返回当前可见值与已提交值"的模型，
 * 让**真实的状态机**（`page/autoloop.ts` 的 `nextFillStep`）跑在它上面。
 * 被测的是仓库里的真代码，不是桩。
 *
 * ── 两个值为什么必须分开 ─────────────────────────────────────────
 * `domValue` 是输入框显示的内容，`committedValue` 是平台框架真正持有的值。
 * 自动填分工具能读到的只有前者，而提交时平台用的是后者。
 * 两者一旦能分开，"回读一致 → 判定成功"就可能是一次**假成功** ——
 * 本仿真的核心指标就是数这种事发生了多少次。
 */
import { initialFillState, nextFillStep } from '../../src/main/page/autoloop';
import type { FillAction, FillState } from '../../src/main/page/autoloop';
import { normalizeNumeric, verifyFilledValue } from '../../src/main/page/geometry';
import type { FillCheck } from '../../src/main/page/geometry';

export interface Pt {
  x: number;
  y: number;
}

export interface Box extends Pt {
  w: number;
  h: number;
}

export interface PlatformLayout {
  inputs: Array<{ id: string; box: Box }>;
  submit: Box;
}

/** 一份答卷 12 题：纵向排列的分数框 + 底部提交按钮 */
export function defaultLayout(count = 12): PlatformLayout {
  const inputs = Array.from({ length: count }, (_, i) => ({
    id: `q${i + 1}`,
    box: { x: 720, y: 120 + i * 46, w: 90, h: 30 },
  }));
  return {
    inputs,
    submit: { x: 760, y: 120 + count * 46 + 40, w: 120, h: 36 },
  };
}

export interface FaultProfile {
  name: string;
  /** 前 N 次输入被平台丢弃（DOM 也不变） */
  dropInserts?: number;
  /** DOM 接受输入但不派发 input 事件：框架状态不更新，失焦后回滚 —— **假成功的来源** */
  swallowInputEvent?: boolean;
  /** 第 N 次点击后输入框被重渲染替换（翻页/换卷） */
  elementGoneAfterClicks?: number;
  /** 工具发送的坐标与元素实际位置的偏移（浏览器 zoom / DPR 未对齐） */
  coordinateOffset?: Pt;
  /** 回读拿不到值（元素已被移除） */
  unreadable?: boolean;
  /** 点击落在提交按钮上时，平台真的会提交（误触风险的分母） */
  submitIsLive?: boolean;
}

export interface FillRun {
  profile: string;
  actions: FillAction[];
  finalPhase: FillState['phase'] | string;
  /** 平台上显示的值（工具能看到的） */
  domValue: string;
  /** 平台框架真正持有的值（提交时会用到的） */
  committedValue: string;
  submitted: boolean;
  misclicks: number;
  /** 状态机说成功，但框架值是错的 —— 最危险的一类结果 */
  fakeSuccess: boolean;
  failReason: string | null;
}

interface InputState {
  dom: string;
  committed: string;
}

/**
 * 一个可编程的假平台。
 * 每次 `fill()` 重置内部状态，保证"同一故障 + 同一输入 → 同一结果"。
 */
export class MockPlatform {
  private readonly layout: PlatformLayout;
  private readonly state = new Map<string, InputState>();
  private focused: string | null = null;
  private selection = false;
  private clicksOnTarget = 0;
  private faults: FaultProfile;
  private submitted = false;
  private misclicks = 0;
  private gone = false;
  private dropped = 0;

  constructor(layout: PlatformLayout = defaultLayout(), faults: FaultProfile = { name: 'clean' }) {
    this.layout = layout;
    this.faults = faults;
    for (const { id } of layout.inputs) this.state.set(id, { dom: '', committed: '' });
  }

  /** 把"工具以为的坐标"映射到页面上真正的元素 */
  private hitTest(pt: Pt): { kind: 'input'; id: string } | { kind: 'submit' } | null {
    const off = this.faults.coordinateOffset ?? { x: 0, y: 0 };
    const x = pt.x + off.x;
    const y = pt.y + off.y;
    for (const { id, box } of this.layout.inputs) {
      if (x >= box.x && x <= box.x + box.w && y >= box.y && y <= box.y + box.h) {
        return { kind: 'input', id };
      }
    }
    const s = this.layout.submit;
    if (x >= s.x && x <= s.x + s.w && y >= s.y && y <= s.y + s.h) return { kind: 'submit' };
    return null;
  }

  private valueOf(id: string | null): string {
    if (!id) return '';
    return this.state.get(id)?.dom ?? '';
  }

  private focus(id: string | null): void {
    this.focused = id;
    this.selection = false;
  }

  private insertText(text: string): void {
    if (this.gone || this.faults.unreadable) return;
    const id = this.focused;
    if (!id) return; // 没有焦点：真实平台上这次输入就是丢了，且不报错
    if (this.dropped < (this.faults.dropInserts ?? 0)) {
      this.dropped++;
      return;
    }
    const st = this.state.get(id)!;
    const next = this.selection ? text : st.dom + text;
    st.dom = next;
    if (!this.faults.swallowInputEvent) st.committed = next;
  }

  private read(): string | null {
    if (this.gone || this.faults.unreadable) return null;
    return this.valueOf(this.focused);
  }

  /** 用真状态机跑完一次填分，平台作为执行器响应它发出的每个动作 */
  fill(
    targetId: string,
    score: string,
    opts: { write?: 'insert' | 'type'; maxAttempts?: number } = {},
  ): FillRun {
    const target = this.layout.inputs.find((i) => i.id === targetId);
    if (!target) throw new Error(`MockPlatform: 未知的分数框 ${targetId}`);
    this.state.set(targetId, { dom: '', committed: '' });
    this.focused = null;
    this.selection = false;
    this.clicksOnTarget = 0;
    this.submitted = false;
    this.misclicks = 0;
    this.gone = false;
    this.dropped = 0;

    const cx = target.box.x + target.box.w / 2;
    const cy = target.box.y + target.box.h / 2;

    // 执行器：把状态机动作翻译成这个假平台上的行为
    const act = (action: FillAction): void => {
      switch (action.kind) {
        case 'click': {
          const hit = this.hitTest({ x: action.x, y: action.y });
          if (hit?.kind === 'input' && hit.id === targetId) {
            this.clicksOnTarget++;
            if (
              this.faults.elementGoneAfterClicks !== undefined &&
              this.clicksOnTarget > this.faults.elementGoneAfterClicks
            ) {
              this.gone = true;
            }
            this.focus(targetId);
            return;
          }
          this.misclicks++;
          this.focus(null);
          if (hit?.kind === 'submit' && this.faults.submitIsLive) this.submitted = true;
          return;
        }
        case 'selectAll':
          this.selection = true;
          return;
        case 'insert':
        case 'type':
          this.insertText(action.text);
          return;
        case 'read':
          return; // 回读由下面的循环负责，与状态机的约定一致
        case 'success': {
          // 平台在失焦时按框架状态重渲染：吞了 input 事件的框会回滚
          const st = this.state.get(targetId);
          if (st && this.faults.swallowInputEvent) st.dom = st.committed;
          this.focus(null);
          return;
        }
        case 'fail':
          this.focus(null);
          return;
        default:
          return;
      }
    };

    const st0 = initialFillState(score, {
      x: cx,
      y: cy,
      write: opts.write ?? 'insert',
      maxAttempts: opts.maxAttempts ?? 3,
    });

    // 逐条执行 + 逐条回读：先执行动作、再按平台当前状态回读，
    // 与 `auto-runner.ts` 的真实时序一致（真机上 read 是一次独立 CDP 调用）。
    const actions: FillAction[] = [];
    let cur = st0;
    let lastCheck: FillCheck | null = null;
    let finalPhase: FillState['phase'] | string = st0.phase;

    for (let guard = 0; guard < 64; guard++) {
      const check = cur.phase === 'verifying' ? verifyFilledValue(st0.text, this.read()) : undefined;
      if (check) lastCheck = check;
      const step = nextFillStep(cur, check);
      actions.push(step.action);
      act(step.action);
      cur = step.next;
      finalPhase = cur.phase;
      if (step.action.kind === 'success' || step.action.kind === 'fail') break;
    }

    const committed = this.state.get(targetId)?.committed ?? '';
    const dom = this.state.get(targetId)?.dom ?? '';
    const fakeSuccess =
      finalPhase === 'done' &&
      (committed.trim() === '' || normalizeNumeric(committed) !== normalizeNumeric(st0.text));

    return {
      profile: this.faults.name,
      actions,
      finalPhase,
      domValue: dom,
      committedValue: committed,
      submitted: this.submitted,
      misclicks: this.misclicks,
      fakeSuccess,
      failReason: lastCheck && lastCheck.verdict !== 'ok' ? lastCheck.verdict : null,
    };
  }
}
