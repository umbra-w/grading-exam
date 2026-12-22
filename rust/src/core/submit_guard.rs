//! 事务型提交守卫：把"重复提交 = 0、错卷填分 = 0"变成可证伪的状态机。
//!
//! 移植自 Electron 版 `src/main/page/submit-guard.ts`。仿真 S3 的事故都源于同一个错误假设——
//! 把"点击发出去了 + activeElement.value 相等"当成了"写对了卷子、框架接收了状态、提交幂等安全"。
//! 五道闸门（缺一不可）：
//!   1. 内容寻址卷面锁：paperToken = 图片内容/Canvas 指纹，不是 URL
//!   2. 派发前 elementFromPoint 命中预检：要命中的必须是输入框，且不能是提交按钮
//!   3. blur 结算后按精确选择器二次回读：读 activeElement 不算数
//!   4. 预写账本（WAL）：点提交前先落盘，UNKNOWN_HALT 后永不重试
//!   5. 换卷稳定驻留：新 token 与已提交集合互斥，且连续两次采样一致
//!
//! 边界：本模块只管"能不能点"，不管怎么点（那在 services 层，属于薄绑定）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GuardState {
    Idle,
    Armed,
    SubmitDispatched,
    ConfirmedNext,
    /// 提交结果不明：**永久停机**，交人看，绝不补点第二下
    UnknownHalt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GuardDenyReason {
    EmptyPaperToken,
    NotArmed,
    GuardHaltedPreviousSubmitUnknown,
    AlreadyDispatchedInWal,
    PaperSwappedBeforeFill,
    PaperSwappedBeforeSubmit,
    MisclickWouldHitSubmit,
    TargetNotInput,
    SubmitButtonDisabled,
    ReadbackMissing,
    ReadbackAfterBlurMismatch,
    NextPaperUnstable,
    NextPaperAlreadySubmitted,
}

impl GuardDenyReason {
    pub fn as_str(self) -> &'static str {
        match self {
            GuardDenyReason::EmptyPaperToken => "EMPTY_PAPER_TOKEN",
            GuardDenyReason::NotArmed => "NOT_ARMED",
            GuardDenyReason::GuardHaltedPreviousSubmitUnknown => "GUARD_HALTED_PREVIOUS_SUBMIT_UNKNOWN",
            GuardDenyReason::AlreadyDispatchedInWal => "ALREADY_DISPATCHED_IN_WAL",
            GuardDenyReason::PaperSwappedBeforeFill => "PAPER_SWAPPED_BEFORE_FILL",
            GuardDenyReason::PaperSwappedBeforeSubmit => "PAPER_SWAPPED_BEFORE_SUBMIT",
            GuardDenyReason::MisclickWouldHitSubmit => "MISCLICK_WOULD_HIT_SUBMIT",
            GuardDenyReason::TargetNotInput => "TARGET_NOT_INPUT",
            GuardDenyReason::SubmitButtonDisabled => "SUBMIT_BUTTON_DISABLED",
            GuardDenyReason::ReadbackMissing => "READBACK_MISSING",
            GuardDenyReason::ReadbackAfterBlurMismatch => "READBACK_AFTER_BLUR_MISMATCH",
            GuardDenyReason::NextPaperUnstable => "NEXT_PAPER_UNSTABLE",
            GuardDenyReason::NextPaperAlreadySubmitted => "NEXT_PAPER_ALREADY_SUBMITTED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GuardProbe {
    /// 实时从页面图片/Canvas 算出的内容令牌；None = 算不出来（无回读手段）
    pub live_paper_token: Option<String>,
    /// elementFromPoint 命中的标签名与 id（小写）
    pub hit_tag: Option<String>,
    pub hit_id: Option<String>,
    /// 命中的**是不是提交按钮**（命中就必须阻断：这是 S3 最危险的一条）
    pub hit_is_submit_button: bool,
    /// blur 结算后按精确 selector 读回的值；None = 读不到
    pub settled_input_value: Option<String>,
    pub submit_btn_disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardDecision {
    pub ok: bool,
    pub reason: Option<GuardDenyReason>,
    /// 给日志/审计的人话说明
    pub detail: Option<String>,
}

impl GuardDecision {
    fn ok() -> Self {
        Self { ok: true, reason: None, detail: None }
    }
    fn deny(reason: GuardDenyReason, detail: impl Into<String>) -> Self {
        Self { ok: false, reason: Some(reason), detail: Some(detail.into()) }
    }
}

/// 数字归一：`"8"` / `"8.0"` / `" 8 "` 视为同一个值；非数字原样保留。
pub fn normalize_score_text(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    match s.parse::<f64>() {
        Ok(n) if n.is_finite() => {
            if n == n.trunc() && n.abs() < 1e21 {
                format!("{}", n as i64)
            } else {
                format!("{n}")
            }
        }
        _ => s.to_string(),
    }
}

const DEFAULT_INPUT_TAGS: [&str; 2] = ["input", "textarea"];

/// 事务型提交守卫。WAL 的落盘通过 [`Self::set_persist_wal`] 注入，**必须在物理点击之前**被调用。
#[derive(Debug, Clone)]
pub struct TransactionalSubmitGuard {
    state: GuardState,
    armed_token: Option<String>,
    wal: BTreeSet<String>,
    input_tags: BTreeSet<String>,
    /// 预写账本时需要落盘的令牌（由调用方取走并写入磁盘）
    pending_persist: Vec<String>,
}

impl Default for TransactionalSubmitGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl TransactionalSubmitGuard {
    pub fn new() -> Self {
        Self::with_options(Vec::new(), DEFAULT_INPUT_TAGS.iter().map(|s| s.to_string()).collect())
    }

    /// `initial_wal`：已提交过的 token（会话启动时从本地账本恢复）。
    pub fn with_options(initial_wal: Vec<String>, input_tags: BTreeSet<String>) -> Self {
        Self { state: GuardState::Idle, armed_token: None, wal: initial_wal.into_iter().collect(), input_tags, pending_persist: Vec::new() }
    }

    /// 从持久化的账本恢复。上次停机（提交结果不明）时保持停机状态，
    /// 必须由人确认平台侧状态后调用 `release_halt` 才能继续。
    pub fn restore(wal: Vec<String>, halted: bool) -> Self {
        let mut g = Self::new();
        g.wal = wal.into_iter().collect();
        if halted {
            g.state = GuardState::UnknownHalt;
        }
        g
    }

    pub fn is_halted(&self) -> bool {
        self.state == GuardState::UnknownHalt
    }

    pub fn state(&self) -> GuardState {
        self.state
    }

    pub fn armed_token(&self) -> Option<&str> {
        self.armed_token.as_deref()
    }

    /// 取走自上次以来新写入账本的令牌，调用方应立即把它们落盘。
    pub fn take_persist(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_persist)
    }

    /// 已提交账本快照（供持久化/审计）
    pub fn snapshot_wal(&self) -> Vec<String> {
        self.wal.iter().cloned().collect()
    }

    /// 闸门1：给当前卷上锁。空 token / 已提交过 / 上次提交结果不明 → 拒绝。
    pub fn arm_paper(&mut self, paper_token: &str) -> GuardDecision {
        if paper_token.is_empty() {
            return GuardDecision::deny(GuardDenyReason::EmptyPaperToken, "算不出卷面令牌（页面无可回读图像/画布），禁止自动填分");
        }
        if self.state == GuardState::UnknownHalt {
            return GuardDecision::deny(
                GuardDenyReason::GuardHaltedPreviousSubmitUnknown,
                "上一次提交结果不明已停机，必须人工确认平台状态后才能继续",
            );
        }
        if self.wal.contains(paper_token) {
            return GuardDecision::deny(GuardDenyReason::AlreadyDispatchedInWal, "该卷已在已提交账本中，禁止二次提交");
        }
        self.armed_token = Some(paper_token.to_string());
        self.state = GuardState::Armed;
        GuardDecision::ok()
    }

    /// 闸门2（填分点击前）：防换卷 + 防坐标偏移点到提交按钮。
    pub fn can_click_score_input(&self, probe: &GuardProbe) -> GuardDecision {
        if self.state != GuardState::Armed || self.armed_token.is_none() {
            return GuardDecision::deny(GuardDenyReason::NotArmed, "未对当前卷上锁");
        }
        if probe.live_paper_token.as_deref() != self.armed_token.as_deref() {
            return GuardDecision::deny(GuardDenyReason::PaperSwappedBeforeFill, "填分前发现卷面已变（后台刷新/翻页）");
        }
        if probe.hit_is_submit_button {
            return GuardDecision::deny(GuardDenyReason::MisclickWouldHitSubmit, "该坐标命中的是提交按钮，点击会提交，已阻断");
        }
        let tag_ok = probe.hit_tag.as_deref().is_some_and(|t| self.input_tags.contains(t.to_lowercase().as_str()));
        if !tag_ok {
            return GuardDecision::deny(
                GuardDenyReason::TargetNotInput,
                format!("坐标命中 {}，不是输入框", probe.hit_tag.as_deref().unwrap_or("null")),
            );
        }
        GuardDecision::ok()
    }

    /// 闸门3+4（提交点击前）：回读一致 + 预写账本 + 单份只放行一次。
    ///
    /// 通过时**会先写 WAL 并切换到 SubmitDispatched**，然后调用方才允许物理点击。
    /// 顺序不能反——先点后记，一旦进程崩在中间就会漏账，重跑即双提交。
    pub fn authorize_submit_click(&mut self, expected_score: &str, probe: &GuardProbe) -> GuardDecision {
        let Some(armed) = self.armed_token.clone() else {
            return GuardDecision::deny(GuardDenyReason::NotArmed, "未对当前卷上锁");
        };
        // 先查账本再查状态：同一卷第二次授权时状态已是 SubmitDispatched，
        // 若先报 NOT_ARMED 会掩盖真实原因（"已经提交过"）。
        if self.wal.contains(&armed) {
            return GuardDecision::deny(GuardDenyReason::AlreadyDispatchedInWal, "已提交过该卷");
        }
        if self.state != GuardState::Armed {
            return GuardDecision::deny(GuardDenyReason::NotArmed, "未对当前卷上锁");
        }
        if probe.live_paper_token.as_deref() != Some(armed.as_str()) {
            return GuardDecision::deny(GuardDenyReason::PaperSwappedBeforeSubmit, "提交前发现卷面已变");
        }
        if probe.submit_btn_disabled {
            return GuardDecision::deny(GuardDenyReason::SubmitButtonDisabled, "提交按钮处于禁用态");
        }
        let Some(settled) = probe.settled_input_value.as_deref() else {
            return GuardDecision::deny(GuardDenyReason::ReadbackMissing, "blur 后读不到输入值，无法确认框架已接收");
        };
        if normalize_score_text(settled) != normalize_score_text(expected_score) {
            return GuardDecision::deny(
                GuardDenyReason::ReadbackAfterBlurMismatch,
                format!("回读值「{settled}」≠ 期望「{expected_score}」，框架可能吞了输入"),
            );
        }
        self.wal.insert(armed.clone());
        self.pending_persist.push(armed);
        self.state = GuardState::SubmitDispatched;
        GuardDecision::ok()
    }

    /// 闸门5（提交之后）：只有确认换到**新的**卷才收敛为 ConfirmedNext；
    /// 其余一切（异常、超时、页面没跳）一律 UnknownHalt，永不重试。
    pub fn settle_after_submit(&mut self, next_paper_token: Option<&str>) -> GuardState {
        let moved_on = self.state == GuardState::SubmitDispatched
            && next_paper_token.is_some()
            && next_paper_token != self.armed_token.as_deref();
        if moved_on {
            self.state = GuardState::ConfirmedNext;
            self.armed_token = None;
        } else {
            self.state = GuardState::UnknownHalt;
        }
        self.state
    }

    /// 闸门5前置：换卷稳定驻留。连续两次采样一致（说明图片加载完，不是半截白图）
    /// 且不在已提交账本里，才允许下一轮。
    pub fn check_next_paper_stable(first: Option<&str>, second: Option<&str>, submitted: &BTreeSet<String>) -> GuardDecision {
        match (first, second) {
            (Some(a), Some(b)) if a == b => {
                if submitted.contains(a) {
                    GuardDecision::deny(GuardDenyReason::NextPaperAlreadySubmitted, "下一份卷的令牌已在已提交账本中")
                } else {
                    GuardDecision::ok()
                }
            }
            _ => GuardDecision::deny(GuardDenyReason::NextPaperUnstable, "下一份卷两次采样不一致（可能仍在加载）"),
        }
    }

    /// 人工放行 UnknownHalt（必须由人确认平台侧状态后调用）。
    /// `operator_confirmed_token`：若提供了，必须确实在账本中，否则拒绝放行。
    pub fn release_halt(&mut self, operator_confirmed_token: Option<&str>) -> GuardDecision {
        if self.state != GuardState::UnknownHalt {
            return GuardDecision::deny(GuardDenyReason::NotArmed, "当前不处于停机态");
        }
        if let Some(token) = operator_confirmed_token {
            if !self.wal.contains(token) {
                return GuardDecision::deny(GuardDenyReason::AlreadyDispatchedInWal, "人工确认的令牌不在账本中，拒绝放行");
            }
        }
        self.state = GuardState::Idle;
        self.armed_token = None;
        GuardDecision::ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(token: &str) -> GuardProbe {
        GuardProbe { live_paper_token: Some(token.into()), hit_tag: Some("input".into()), settled_input_value: Some("8".into()), ..Default::default() }
    }

    #[test]
    fn happy_path_goes_through_all_gates() {
        let mut g = TransactionalSubmitGuard::new();
        assert_eq!(g.arm_paper("tok-1").ok, true);
        assert_eq!(g.state(), GuardState::Armed);
        assert_eq!(g.can_click_score_input(&probe("tok-1")).ok, true);
        assert_eq!(g.authorize_submit_click("8", &probe("tok-1")).ok, true);
        assert_eq!(g.state(), GuardState::SubmitDispatched);
        assert_eq!(g.take_persist(), vec!["tok-1".to_string()], "点提交前必须先落盘");
        assert_eq!(g.settle_after_submit(Some("tok-2")), GuardState::ConfirmedNext);
        assert_eq!(g.snapshot_wal(), vec!["tok-1".to_string()]);
    }

    #[test]
    fn gate1_rejects_empty_already_submitted_and_halted() {
        let mut g = TransactionalSubmitGuard::with_options(vec!["old".into()], BTreeSet::new());
        assert_eq!(g.arm_paper("").reason, Some(GuardDenyReason::EmptyPaperToken));
        assert_eq!(g.arm_paper("old").reason, Some(GuardDenyReason::AlreadyDispatchedInWal));
        assert_eq!(g.arm_paper("tok").ok, true);
        assert_eq!(g.authorize_submit_click("8", &probe("tok")).ok, true);
        assert_eq!(g.settle_after_submit(None), GuardState::UnknownHalt);
        assert_eq!(g.arm_paper("tok-2").reason, Some(GuardDenyReason::GuardHaltedPreviousSubmitUnknown));
    }

    #[test]
    fn gate2_blocks_swapped_paper_submit_button_and_non_input() {
        let mut g = TransactionalSubmitGuard::new();
        g.arm_paper("tok");
        assert_eq!(g.can_click_score_input(&probe("other")).reason, Some(GuardDenyReason::PaperSwappedBeforeFill));
        let mut p = probe("tok");
        p.hit_is_submit_button = true;
        assert_eq!(g.can_click_score_input(&p).reason, Some(GuardDenyReason::MisclickWouldHitSubmit), "S3 最危险的一条");
        let mut p = probe("tok");
        p.hit_tag = Some("div".into());
        assert_eq!(g.can_click_score_input(&p).reason, Some(GuardDenyReason::TargetNotInput));
        let mut g2 = TransactionalSubmitGuard::new();
        assert_eq!(g2.can_click_score_input(&probe("tok")).reason, Some(GuardDenyReason::NotArmed));
    }

    #[test]
    fn gate3_and_4_require_settled_readback_and_persist_before_click() {
        let mut g = TransactionalSubmitGuard::new();
        g.arm_paper("tok");
        let mut p = probe("tok");
        p.live_paper_token = Some("other".into());
        assert_eq!(g.authorize_submit_click("8", &p).reason, Some(GuardDenyReason::PaperSwappedBeforeSubmit));
        let mut p = probe("tok");
        p.submit_btn_disabled = true;
        assert_eq!(g.authorize_submit_click("8", &p).reason, Some(GuardDenyReason::SubmitButtonDisabled));
        let mut p = probe("tok");
        p.settled_input_value = None;
        assert_eq!(g.authorize_submit_click("8", &p).reason, Some(GuardDenyReason::ReadbackMissing));
        let mut p = probe("tok");
        p.settled_input_value = Some("6".into());
        assert_eq!(g.authorize_submit_click("8", &p).reason, Some(GuardDenyReason::ReadbackAfterBlurMismatch));
        assert_eq!(g.state(), GuardState::Armed, "被拒绝时不能改变状态");
        let mut p = probe("tok");
        p.settled_input_value = Some("8.0".into());
        assert_eq!(g.authorize_submit_click("8", &p).ok, true, "8.0 与 8 视为一致");
        assert_eq!(g.authorize_submit_click("8", &p).reason, Some(GuardDenyReason::AlreadyDispatchedInWal), "单份只放行一次");
    }

    #[test]
    fn gate5_requires_a_new_stable_paper() {
        let mut g = TransactionalSubmitGuard::new();
        g.arm_paper("tok");
        g.authorize_submit_click("8", &probe("tok"));
        assert_eq!(g.settle_after_submit(Some("tok")), GuardState::UnknownHalt, "页面没跳");
        assert_eq!(g.settle_after_submit(Some("tok-2")), GuardState::UnknownHalt, "一旦不明，永不停机态自恢复");

        let submitted: BTreeSet<String> = ["tok".to_string()].into_iter().collect();
        assert_eq!(TransactionalSubmitGuard::check_next_paper_stable(Some("a"), Some("b"), &submitted).reason, Some(GuardDenyReason::NextPaperUnstable));
        assert_eq!(TransactionalSubmitGuard::check_next_paper_stable(Some("a"), None, &submitted).reason, Some(GuardDenyReason::NextPaperUnstable));
        assert_eq!(
            TransactionalSubmitGuard::check_next_paper_stable(Some("tok"), Some("tok"), &submitted).reason,
            Some(GuardDenyReason::NextPaperAlreadySubmitted)
        );
        assert_eq!(TransactionalSubmitGuard::check_next_paper_stable(Some("new"), Some("new"), &submitted).ok, true);
    }

    #[test]
    fn release_halt_needs_operator_and_validates_token() {
        let mut g = TransactionalSubmitGuard::new();
        assert_eq!(g.release_halt(None).reason, Some(GuardDenyReason::NotArmed), "不在停机态不能放行");
        g.arm_paper("tok");
        g.authorize_submit_click("8", &probe("tok"));
        g.settle_after_submit(None);
        assert_eq!(g.release_halt(Some("nope")).reason, Some(GuardDenyReason::AlreadyDispatchedInWal));
        assert_eq!(g.state(), GuardState::UnknownHalt);
        assert_eq!(g.release_halt(Some("tok")).ok, true);
        assert_eq!(g.state(), GuardState::Idle);
    }

    #[test]
    fn score_text_is_normalized() {
        assert_eq!(normalize_score_text(" 8 "), "8");
        assert_eq!(normalize_score_text("8.0"), "8");
        assert_eq!(normalize_score_text(""), "");
        assert_eq!(normalize_score_text("abc"), "abc");
    }
}
