/**
 * 提交守卫单测 —— 每条断言对应一次真实事故。
 *
 * 事故清单（仿真 S3 复现过）：
 *   1. 提交按钮被坐标偏移点到 → 未阅卷的卷子被提交
 *   2. 值被框架吞掉但仍点了提交 → 平台记 0 分
 *   3. 提交超时后重试 → 同一份卷提交两次
 *   4. 后台刷新导致卷已换，分数填到别人卷上
 */
import { describe, it, expect, vi } from 'vitest';
import { TransactionalSubmitGuard, normalizeScoreText } from '@main/page/submit-guard';
import type { GuardProbe } from '@main/page/submit-guard';

function probe(over: Partial<GuardProbe> = {}): GuardProbe {
  return {
    livePaperToken: 'P1',
    hitTag: 'input',
    hitId: 'tbs_1',
    hitIsSubmitButton: false,
    settledInputValue: '8',
    submitBtnDisabled: false,
    ...over,
  };
}

function armed(token = 'P1') {
  const g = new TransactionalSubmitGuard();
  expect(g.armPaper(token).ok).toBe(true);
  return g;
}

describe('normalizeScoreText', () => {
  it('数值等价写法归一', () => {
    expect(normalizeScoreText(' 8 ')).toBe('8');
    expect(normalizeScoreText('8.0')).toBe('8');
    expect(normalizeScoreText('')).toBe('');
    expect(normalizeScoreText('八')).toBe('八');
  });
});

describe('闸门1：卷面锁', () => {
  it('空令牌拒绝（算不出内容身份就不许自动填分）', () => {
    const g = new TransactionalSubmitGuard();
    expect(g.armPaper('').reason).toBe('EMPTY_PAPER_TOKEN');
  });

  it('已提交过的卷拒绝上锁', () => {
    const g = new TransactionalSubmitGuard({ initialWal: ['P1'] });
    expect(g.armPaper('P1').reason).toBe('ALREADY_DISPATCHED_IN_WAL');
  });

  it('正常上锁', () => {
    const g = new TransactionalSubmitGuard();
    expect(g.armPaper('P1').ok).toBe(true);
    expect(g.getState()).toBe('ARMED');
  });
});

describe('闸门2：填分点击前', () => {
  it('未上锁不许点', () => {
    const g = new TransactionalSubmitGuard();
    expect(g.canClickScoreInput(probe()).reason).toBe('NOT_ARMED');
  });

  it('★ 坐标命中提交按钮 → 阻断（点一下就会提交未阅卷的卷）', () => {
    const g = armed();
    const d = g.canClickScoreInput(probe({ hitIsSubmitButton: true }));
    expect(d.ok).toBe(false);
    expect(d.reason).toBe('MISCLICK_WOULD_HIT_SUBMIT');
  });

  it('卷面已换 → 阻断', () => {
    const g = armed('P1');
    expect(g.canClickScoreInput(probe({ livePaperToken: 'P2' })).reason).toBe('PAPER_SWAPPED_BEFORE_FILL');
  });

  it('命中非输入控件 → 阻断', () => {
    const g = armed();
    expect(g.canClickScoreInput(probe({ hitTag: 'div' })).reason).toBe('TARGET_NOT_INPUT');
  });

  it('正常输入框放行', () => {
    expect(armed().canClickScoreInput(probe()).ok).toBe(true);
  });
});

describe('闸门3+4：提交点击前', () => {
  it('★ blur 后回读不一致 → 阻断（框架吞了输入）', () => {
    const g = armed();
    const d = g.authorizeSubmitClick('8', probe({ settledInputValue: '' }));
    expect(d.reason).toBe('READBACK_AFTER_BLUR_MISMATCH');
    expect(g.getState()).toBe('ARMED');
  });

  it('读不到值（null）→ 阻断', () => {
    expect(armed().authorizeSubmitClick('8', probe({ settledInputValue: null })).reason).toBe('READBACK_MISSING');
  });

  it('提交按钮禁用 → 阻断', () => {
    expect(armed().authorizeSubmitClick('8', probe({ submitBtnDisabled: true })).reason).toBe('SUBMIT_BUTTON_DISABLED');
  });

  it('提交前卷面已换 → 阻断', () => {
    expect(armed().authorizeSubmitClick('8', probe({ livePaperToken: 'P2' })).reason).toBe('PAPER_SWAPPED_BEFORE_SUBMIT');
  });

  it('★ 预写账本先于点击：通过时 WAL 立即落盘', () => {
    const persist = vi.fn();
    const g = new TransactionalSubmitGuard({ persistWal: persist });
    g.armPaper('P1');
    const d = g.authorizeSubmitClick('8', probe());
    expect(d.ok).toBe(true);
    expect(persist).toHaveBeenCalledWith('P1'); // 必须先记账再允许点击
    expect(g.snapshotWal()).toContain('P1');
    expect(g.getState()).toBe('SUBMIT_DISPATCHED');
  });

  it('★ 同一卷第二次授权必然被拒（重复提交 = 0）', () => {
    const g = armed();
    expect(g.authorizeSubmitClick('8', probe()).ok).toBe(true);
    expect(g.authorizeSubmitClick('8', probe()).reason).toBe('ALREADY_DISPATCHED_IN_WAL');
  });
});

describe('闸门5：提交结果收敛', () => {
  it('换到新卷 → CONFIRMED_NEXT', () => {
    const g = armed();
    g.authorizeSubmitClick('8', probe());
    expect(g.settleAfterSubmit('P2')).toBe('CONFIRMED_NEXT');
    expect(g.getArmedToken()).toBeNull();
  });

  it('★ 没换卷 / 异常 / null → UNKNOWN_HALT', () => {
    for (const next of [null, 'P1']) {
      const g = armed();
      g.authorizeSubmitClick('8', probe());
      expect(g.settleAfterSubmit(next)).toBe('UNKNOWN_HALT');
    }
  });

  it('★ 停机后不许再上锁（绝不补点第二下）', () => {
    const g = armed();
    g.authorizeSubmitClick('8', probe());
    g.settleAfterSubmit(null);
    expect(g.armPaper('P3').reason).toBe('GUARD_HALTED_PREVIOUS_SUBMIT_UNKNOWN');
  });

  it('人工放行：确认令牌在账本中才允许解除', () => {
    const g = armed();
    g.authorizeSubmitClick('8', probe());
    g.settleAfterSubmit(null);
    expect(g.releaseHalt('P1').ok).toBe(true);
    expect(g.getState()).toBe('IDLE');
  });

  it('人工放行：令牌不在账本 → 拒绝', () => {
    const g = armed();
    g.authorizeSubmitClick('8', probe());
    g.settleAfterSubmit(null);
    expect(g.releaseHalt('PX').ok).toBe(false);
  });
});

describe('闸门5前置：换卷稳定驻留', () => {
  it('两次采样不一致 → 拒绝（半截白图）', () => {
    expect(TransactionalSubmitGuard.checkNextPaperStable('P2', 'P2b', new Set()).reason).toBe('NEXT_PAPER_UNSTABLE');
    expect(TransactionalSubmitGuard.checkNextPaperStable(null, 'P2', new Set()).ok).toBe(false);
  });

  it('新卷已在账本 → 拒绝', () => {
    expect(TransactionalSubmitGuard.checkNextPaperStable('P1', 'P1', new Set(['P1'])).reason).toBe('NEXT_PAPER_ALREADY_SUBMITTED');
  });

  it('稳定且未提交 → 放行', () => {
    expect(TransactionalSubmitGuard.checkNextPaperStable('P2', 'P2', new Set(['P1'])).ok).toBe(true);
  });
});
