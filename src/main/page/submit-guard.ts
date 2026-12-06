/**
 * 事务型提交守卫（Q8）—— 把"重复提交 = 0、错卷填分 = 0"变成可证伪的状态机。
 *
 * 为什么需要它：仿真 S3 暴露的事故都源于同一个错误假设——
 * 把"坐标点击发出去了 + activeElement.value 相等"当成了"写对了卷子、
 * 框架接收了状态、提交幂等安全"。这四条都不成立：
 *   1. URL 会随填分自变 → 用 URL 当卷面身份必然误判
 *   2. 页面可能被后台刷新 → 点提交时卷已换
 *   3. 受控组件会吞输入 → 点击成功 ≠ 值生效
 *   4. 提交请求可能丢失/超时 → 重试 = 第二次真实提交
 *
 * 五道闸门（缺一不可）：
 *   闸门1 内容寻址卷面锁：paperToken = 图片内容/Canvas 指纹，不是 URL
 *   闸门2 派发前 elementFromPoint 命中预检：要命中的必须是输入框，且不能是提交按钮
 *   闸门3 blur 结算后按精确选择器二次回读：读 activeElement 不算数
 *   闸门4 预写账本（WAL）：点提交前先落盘，UNKNOWN_HALT 后永不重试
 *   闸门5 换卷稳定驻留：新 token 与已提交集合互斥，且连续两次采样一致
 *
 * 边界：本模块只管"能不能点"，不管怎么点（CDP 在 cdp.ts，属于薄绑定）。
 */

export type GuardState =
  | 'IDLE'
  | 'ARMED'
  | 'SUBMIT_DISPATCHED'
  | 'CONFIRMED_NEXT'
  /** 提交结果不明：**永久停机**，交人看，绝不补点第二下 */
  | 'UNKNOWN_HALT';

export type GuardDenyReason =
  | 'EMPTY_PAPER_TOKEN'
  | 'NOT_ARMED'
  | 'GUARD_HALTED_PREVIOUS_SUBMIT_UNKNOWN'
  | 'ALREADY_DISPATCHED_IN_WAL'
  | 'PAPER_SWAPPED_BEFORE_FILL'
  | 'PAPER_SWAPPED_BEFORE_SUBMIT'
  | 'MISCLICK_WOULD_HIT_SUBMIT'
  | 'TARGET_NOT_INPUT'
  | 'SUBMIT_BUTTON_DISABLED'
  | 'READBACK_MISSING'
  | 'READBACK_AFTER_BLUR_MISMATCH'
  | 'NEXT_PAPER_UNSTABLE'
  | 'NEXT_PAPER_ALREADY_SUBMITTED';

export interface GuardProbe {
  /** 实时从页面图片/Canvas 算出的内容令牌；null = 算不出来（无回读手段） */
  livePaperToken: string | null;
  /** elementFromPoint 命中的标签名与 id（小写） */
  hitTag: string | null;
  hitId: string | null;
  /** 命中的**是不是提交按钮**（命中就必须阻断：这是 S3 最危险的一条） */
  hitIsSubmitButton: boolean;
  /** blur 结算后按精确 selector 读回的值；null = 读不到 */
  settledInputValue: string | null;
  submitBtnDisabled: boolean;
}

export interface GuardDecision {
  ok: boolean;
  reason?: GuardDenyReason;
  /** 给日志/审计的人话说明 */
  detail?: string;
}

export interface SubmitGuardOptions {
  /** 已提交过的 token（会话启动时从本地账本恢复） */
  initialWal?: Iterable<string>;
  /** 预写落盘：**必须在物理点击之前调用** */
  persistWal?: (token: string) => void;
  /** 允许的输入控件标签 */
  inputTags?: readonly string[];
}

const DEFAULT_INPUT_TAGS = ['input', 'textarea'] as const;

/** 数字归一：`"8"` / `"8.0"` / `" 8 "` 视为同一个值 */
export function normalizeScoreText(raw: string): string {
  const s = String(raw ?? '').trim();
  if (!s) return '';
  const n = Number(s);
  return Number.isFinite(n) ? String(n) : s;
}

export class TransactionalSubmitGuard {
  private state: GuardState = 'IDLE';
  private armedToken: string | null = null;
  private readonly wal = new Set<string>();
  private readonly inputTags: ReadonlySet<string>;
  private readonly persistWal?: (token: string) => void;

  constructor(options: SubmitGuardOptions = {}) {
    for (const t of options.initialWal ?? []) this.wal.add(t);
    this.inputTags = new Set(options.inputTags ?? DEFAULT_INPUT_TAGS);
    this.persistWal = options.persistWal;
  }

  getState(): GuardState {
    return this.state;
  }

  getArmedToken(): string | null {
    return this.armedToken;
  }

  /** 闸门1：给当前卷上锁。空 token / 已提交过 / 上次提交结果不明 → 拒绝。 */
  armPaper(paperToken: string): GuardDecision {
    if (!paperToken) {
      return { ok: false, reason: 'EMPTY_PAPER_TOKEN', detail: '算不出卷面令牌（页面无可回读图像/画布），禁止自动填分' };
    }
    if (this.state === 'UNKNOWN_HALT') {
      return {
        ok: false,
        reason: 'GUARD_HALTED_PREVIOUS_SUBMIT_UNKNOWN',
        detail: '上一次提交结果不明已停机，必须人工确认平台状态后才能继续',
      };
    }
    if (this.wal.has(paperToken)) {
      return { ok: false, reason: 'ALREADY_DISPATCHED_IN_WAL', detail: '该卷已在已提交账本中，禁止二次提交' };
    }
    this.armedToken = paperToken;
    this.state = 'ARMED';
    return { ok: true };
  }

  /** 闸门2（填分点击前）：防换卷 + 防坐标偏移点到提交按钮。 */
  canClickScoreInput(probe: GuardProbe): GuardDecision {
    if (this.state !== 'ARMED' || !this.armedToken) {
      return { ok: false, reason: 'NOT_ARMED', detail: '未对当前卷上锁' };
    }
    if (probe.livePaperToken !== this.armedToken) {
      return { ok: false, reason: 'PAPER_SWAPPED_BEFORE_FILL', detail: '填分前发现卷面已变（后台刷新/翻页）' };
    }
    if (probe.hitIsSubmitButton) {
      return { ok: false, reason: 'MISCLICK_WOULD_HIT_SUBMIT', detail: '该坐标命中的是提交按钮，点击会提交，已阻断' };
    }
    if (!probe.hitTag || !this.inputTags.has(probe.hitTag.toLowerCase())) {
      return { ok: false, reason: 'TARGET_NOT_INPUT', detail: `坐标命中 ${probe.hitTag ?? 'null'}，不是输入框` };
    }
    return { ok: true };
  }

  /**
   * 闸门3+4（提交点击前）：回读一致 + 预写账本 + 单份只放行一次。
   *
   * ⚠ 副作用：通过时**会先写 WAL 并切换到 SUBMIT_DISPATCHED**，然后调用方才允许
   * 物理点击。顺序不能反——先点后记，一旦进程崩在中间就会漏账，重跑即双提交。
   */
  authorizeSubmitClick(expectedScore: string, probe: GuardProbe): GuardDecision {
    // 先查账本再查状态：同一卷第二次授权时状态已是 SUBMIT_DISPATCHED，
    // 若先报 NOT_ARMED 会掩盖真实原因（"已经提交过"），排查时容易误判。
    if (!this.armedToken) {
      return { ok: false, reason: 'NOT_ARMED', detail: '未对当前卷上锁' };
    }
    if (this.wal.has(this.armedToken)) {
      return { ok: false, reason: 'ALREADY_DISPATCHED_IN_WAL', detail: '已提交过该卷' };
    }
    if (this.state !== 'ARMED') {
      return { ok: false, reason: 'NOT_ARMED', detail: '未对当前卷上锁' };
    }
    if (probe.livePaperToken !== this.armedToken) {
      return { ok: false, reason: 'PAPER_SWAPPED_BEFORE_SUBMIT', detail: '提交前发现卷面已变' };
    }
    if (probe.submitBtnDisabled) {
      return { ok: false, reason: 'SUBMIT_BUTTON_DISABLED', detail: '提交按钮处于禁用态' };
    }
    if (probe.settledInputValue === null) {
      return { ok: false, reason: 'READBACK_MISSING', detail: 'blur 后读不到输入值，无法确认框架已接收' };
    }
    if (normalizeScoreText(probe.settledInputValue) !== normalizeScoreText(expectedScore)) {
      return {
        ok: false,
        reason: 'READBACK_AFTER_BLUR_MISMATCH',
        detail: `回读值「${probe.settledInputValue}」≠ 期望「${expectedScore}」，框架可能吞了输入`,
      };
    }

    this.wal.add(this.armedToken);
    this.persistWal?.(this.armedToken);
    this.state = 'SUBMIT_DISPATCHED';
    return { ok: true };
  }

  /**
   * 闸门5（提交之后）：只有确认换到**新的**卷才收敛为 CONFIRMED_NEXT；
   * 其余一切（异常、超时、页面没跳）一律 UNKNOWN_HALT，永不重试。
   */
  settleAfterSubmit(nextPaperToken: string | null): GuardState {
    if (
      this.state === 'SUBMIT_DISPATCHED' &&
      nextPaperToken !== null &&
      nextPaperToken !== this.armedToken
    ) {
      this.state = 'CONFIRMED_NEXT';
      this.armedToken = null;
      return this.state;
    }
    this.state = 'UNKNOWN_HALT';
    return this.state;
  }

  /**
   * 闸门5前置：换卷稳定驻留。
   * 连续两次采样一致（说明图片加载完，不是半截白图）且不在已提交账本里，才允许下一轮。
   */
  static checkNextPaperStable(first: string | null, second: string | null, submitted: ReadonlySet<string>): GuardDecision {
    if (!first || !second || first !== second) {
      return { ok: false, reason: 'NEXT_PAPER_UNSTABLE', detail: '下一份卷两次采样不一致（可能仍在加载）' };
    }
    if (submitted.has(first)) {
      return { ok: false, reason: 'NEXT_PAPER_ALREADY_SUBMITTED', detail: '下一份卷的令牌已在已提交账本中' };
    }
    return { ok: true };
  }

  /** 人工放行 UNKNOWN_HALT（必须由人确认平台侧状态后调用） */
  releaseHalt(operatorConfirmedToken: string | null): GuardDecision {
    if (this.state !== 'UNKNOWN_HALT') {
      return { ok: false, reason: 'NOT_ARMED', detail: '当前不处于停机态' };
    }
    if (operatorConfirmedToken && !this.wal.has(operatorConfirmedToken)) {
      return { ok: false, reason: 'ALREADY_DISPATCHED_IN_WAL', detail: '人工确认的令牌不在账本中，拒绝放行' };
    }
    this.state = 'IDLE';
    this.armedToken = null;
    return { ok: true };
  }

  /** 已提交账本快照（供持久化/审计） */
  snapshotWal(): string[] {
    return [...this.wal];
  }
}
