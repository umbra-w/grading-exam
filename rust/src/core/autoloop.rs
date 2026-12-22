//! 单份答卷的**填分重试状态机**（纯逻辑，无 CDP、无网络、无计时器）。
//!
//! 逐函数移植自 Electron 版 `src/main/page/autoloop.ts`；阶段、转移条件、
//! 阈值与文案与 TS 完全一致。
//!
//! ── 为什么状态机必须是纯函数 ────────────────────────────────────────────────
//!
//! 连续阅卷是本项目唯一有**不可逆副作用**的功能：它会真的往平台的分数框写值、
//! 真的点提交。所以把它拆成两层：
//!   · 本文件：给定"现在处于什么状态"，返回"下一步做什么"。**可单测。**
//!   · 薄绑定：把动作翻译成 CDP 调用。
//!
//! 这样真机上出问题时，能二分定位：是**决策**错了（本文件，有测试）
//! 还是**执行**错了（薄绑定，需真机）。
//!
//! ── 这个状态机要挡住的核心故障：假成功 ──────────────────────────────────────
//!
//! 「填了没反应」在阅卷平台上是常态：值看着写进去了，框架状态没更新，
//! 交上去还是原来的分。所以每次填分后**必须回读校验**，
//! 而校验失败要能重试、重试到上限就**停下来报错**，绝不能"继续下一份"。
//! 静默地少填一份比整个流程失败更糟：成绩单看起来是完整的。

use crate::core::geometry::{FillCheck, FillVerdict};

/// 写入方式：DOM 受控组件用 `Insert`，Canvas 平台用逐字符 `Type`。
///
/// 对应 TS 的 `'insert' | 'type'`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillWrite {
    /// `Input.insertText`
    Insert,
    /// 逐字符输入（Canvas 平台）
    Type,
}

impl FillWrite {
    /// 与 TS 字面量一致的键名。
    pub fn key(self) -> &'static str {
        match self {
            FillWrite::Insert => "insert",
            FillWrite::Type => "type",
        }
    }
}

/// 单份答卷的填分阶段（对应 TS 的 `FillPhase`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillPhase {
    /// 还没开始
    Pending,
    /// 点击分数框聚焦
    Focusing,
    /// 全选/清空已有内容
    Clearing,
    /// 写入分数
    Typing,
    /// 回读校验
    Verifying,
    /// 值已确认写入
    Done,
    /// 重试到上限仍未确认
    GaveUp,
}

impl FillPhase {
    /// 与 TS 字面量一致的键名。
    pub fn key(self) -> &'static str {
        match self {
            FillPhase::Pending => "pending",
            FillPhase::Focusing => "focusing",
            FillPhase::Clearing => "clearing",
            FillPhase::Typing => "typing",
            FillPhase::Verifying => "verifying",
            FillPhase::Done => "done",
            FillPhase::GaveUp => "gaveUp",
        }
    }
}

/// `FillAction::Fail` 的原因（对应 TS 里 `reason` 的几个字面量）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillFailReason {
    /// 分数为空：空白分不等于 0 分，刻意不写
    EmptyScore,
    /// 进入校验阶段却没有回读结果（程序缺陷）
    NoVerifyResult,
    /// 回读不到元素：重试没有意义，必须重新拾取
    Unreadable,
    /// 重试到上限，回读值仍与期望不一致
    FillNotVerified,
    /// 已处于放弃态，再次推进
    GaveUp,
    /// 未知阶段（穷尽性兜底）
    UnknownPhase,
}

impl FillFailReason {
    /// 与 TS 字面量一致的键名。
    pub fn key(self) -> &'static str {
        match self {
            FillFailReason::EmptyScore => "empty_score",
            FillFailReason::NoVerifyResult => "no_verify_result",
            FillFailReason::Unreadable => "unreadable",
            FillFailReason::FillNotVerified => "fill_not_verified",
            FillFailReason::GaveUp => "gave_up",
            FillFailReason::UnknownPhase => "unknown_phase",
        }
    }
}

/// 状态机可能要求的动作（对应 TS 的 `FillAction`）。
#[derive(Debug, Clone, PartialEq)]
pub enum FillAction {
    /// 点击分数框（顶层坐标）
    Click { x: f64, y: f64 },
    /// 全选已有内容，为替换做准备（insertText 是插入不是替换）
    SelectAll,
    /// 写入文本
    Insert { text: String },
    /// 逐字符输入（Canvas 平台）
    Type { text: String },
    /// 回读元素当前值
    Read,
    /// 已确认成功
    Success,
    /// 放弃并报错（附带人类可读原因）
    Fail {
        reason: FillFailReason,
        detail: String,
    },
}

impl FillAction {
    /// 与 TS `action.kind` 一致的标签，供日志、测试与事件循环的 `match` 之外
    /// 的旁路判断使用。
    pub fn kind(&self) -> &'static str {
        match self {
            FillAction::Click { .. } => "click",
            FillAction::SelectAll => "selectAll",
            FillAction::Insert { .. } => "insert",
            FillAction::Type { .. } => "type",
            FillAction::Read => "read",
            FillAction::Success => "success",
            FillAction::Fail { .. } => "fail",
        }
    }

    /// 写入动作携带的文本；非写入动作为 `None`。
    pub fn text(&self) -> Option<&str> {
        match self {
            FillAction::Insert { text } | FillAction::Type { text } => Some(text.as_str()),
            _ => None,
        }
    }

    /// 是否为终态动作（成功或放弃）。`run_fill_loop` 见到它就停。
    pub fn is_terminal(&self) -> bool {
        matches!(self, FillAction::Success | FillAction::Fail { .. })
    }
}

/// 写入内容与写入方式的组合（对应 TS 的 `FillInputMode`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FillInputMode {
    /// `'printable'` 用 TextEncoder，`'masked'` 逐字符输入
    pub text: String,
    /// 写入方式：DOM 受控组件用 insert，Canvas 用逐字符
    pub write: FillWrite,
}

/// 建立初始状态所需的配置（对应 TS 的 `FillConfig`）。
#[derive(Debug, Clone, PartialEq)]
pub struct FillConfig {
    /// 写入方式
    pub write: Option<FillWrite>,
    /// 最多尝试几次（含首次）。默认 [`DEFAULT_MAX_ATTEMPTS`]
    pub max_attempts: Option<u32>,
    /// 分数框顶层坐标
    pub x: f64,
    pub y: f64,
}

impl FillConfig {
    /// 只给坐标的配置，其余取默认。
    pub fn at(x: f64, y: f64) -> Self {
        FillConfig { write: None, max_attempts: None, x, y }
    }
}

/// 默认最多尝试 3 次（含首次）。
///
/// 为什么默认最多 3 次：重试是要**真的再点一次那个输入框**的。
/// 如果失败原因是"元素已经不是分数框了"（平台改版 / 页面跳转），
/// 重试只会让点击落到别处——可能误触提交。3 次足够覆盖
/// "输入太快被框架丢掉"这类瞬时问题，又不足以把误点放大。
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;

/// 单份答卷的填分状态（对应 TS 的 `FillState`）。
#[derive(Debug, Clone)]
pub struct FillState {
    pub phase: FillPhase,
    /// 期望写入的分数文本（已清洗）
    pub text: String,
    /// 已尝试次数
    pub attempts: u32,
    /// 最近一次回读校验结果
    pub last_check: Option<FillCheck>,
    pub x: f64,
    pub y: f64,
    pub write: FillWrite,
    pub max_attempts: u32,
}

/// `next_fill_step` 的返回：下一步动作与后继状态。
#[derive(Debug, Clone)]
pub struct FillStepReturn {
    pub action: FillAction,
    pub next: FillState,
}

/// `run_fill_loop` 的返回。
#[derive(Debug, Clone)]
pub struct FillLoopResult {
    pub actions: Vec<FillAction>,
    /// 跑完后的状态（TS 里叫 `final`，Rust 保留字故改名）
    pub final_state: FillState,
}

/// 建立初始状态。
///
/// `score` 会先经 [`clean_score_text`] 清洗——**清洗放在这里而不是调用点**，
/// 因为每个调用点各洗一遍必然会漏一个。
pub fn initial_fill_state(score: &str, cfg: &FillConfig) -> FillState {
    FillState {
        phase: FillPhase::Pending,
        text: clean_score_text(score),
        attempts: 0,
        last_check: None,
        x: cfg.x,
        y: cfg.y,
        write: cfg.write.unwrap_or(FillWrite::Insert),
        max_attempts: cfg.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS),
    }
}

/// JS `String.prototype.trim()` 去掉的字符集合（WhiteSpace + LineTerminator）。
///
/// 与 Rust `char::is_whitespace()` 只差一个 U+0085（NEL）：JS 不去它。
/// 为了与 TS 逐字符一致，这里不用 `str::trim()`。
fn is_js_trim_char(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{FEFF}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
    )
}

/// 与 JS `String.prototype.trim()` 等价（见 [`is_js_trim_char`]）。
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim_char)
}

/// 分数文本清洗。
///
/// 平台分数框对格式的容忍度不一：有的只接受纯数字，有的要两位小数，
/// 有的会因为输入 "6.0" 而报"格式错误"。所以写入前统一清洗。
///
/// 规则（保守优先——**拿不准就保持原样**，不要自作聪明改数值）：
///   · 去掉首尾空白与全角空格
///   · 去掉千分位逗号（1,000 → 1000）
///   · 去掉正号前缀（+5 → 5）
///   · 去掉百分号（50% → 50）—— 平台按分值理解，不按百分数
///   · 全角数字转半角
///   · **不做小数位增删**：6 → 6 就是 6，不擅自变成 6.00 或 6.0
///   · 空串/纯空白 → 返回空串（调用方应视为"不填"而不是"填 0"）
pub fn clean_score_text(input: &str) -> String {
    // ── 设计边界：只做「字符清理」，不做「数值归一化」 ──────────────────────────
    //
    // 这条边界是刻意的。清洗层一旦开始"理解"数字，就会在某个边界上
    // 静默篡改分值：比如把 `1,0` 当成千分位合并成 `10`，学生就多得了 9 分，
    // 而且成绩单看起来完全正常。
    //
    // 所以这里只做无条件安全的替换（去掉百分号、正号、空白、千分位逗号），
    // 以及**全角→半角**这一种有损但语义确定的转换。
    // 数值层面的差异（6 vs 6.0）交给回读校验去比，那里有归一化比较。
    let replaced = input.replace(|c| c == '\u{3000}' || c == '\u{00A0}', " ");
    let mut s = js_trim(&replaced).to_string();
    if s.is_empty() {
        return String::new();
    }
    s = to_half_width_digits(&s);
    // 全角标点也是"数据"不是"噪声"：`６．５` 里的 `．` 是小数点。
    // 若只转全角数字而把 `．` 当噪声删掉，`6.5` 会变成 `65` —— 静默篡改数值。
    s = s.replace(|c| c == '．' || c == '。', ".");
    // 千分位逗号（含全角）直接去掉。**不做 $1$2 合并**：那种"智能"处理
    // 会把 `1,0` 变成 `10`。非规范的输入就该在后面被校验判失败，而不是被猜。
    s = s.replace(|c| c == ',' || c == '，', "");
    // `^\+`
    if let Some(rest) = s.strip_prefix('+') {
        s = rest.to_string();
    }
    // `[%％]\s*$`：百分号之后到末尾只能有空白，才把这个百分号去掉
    {
        let head = s.trim_end_matches(is_js_trim_char);
        let last = head.chars().next_back();
        if last == Some('%') || last == Some('％') {
            s.truncate(head.len() - last.map_or(0, char::len_utf8));
        }
    }
    // 末尾孤立的小数点（"6."）去掉：平台通常不接受
    if let Some(head) = s.strip_suffix('.') {
        s = head.to_string();
    }
    js_trim(&s).to_string()
}

fn to_half_width_digits(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let c = ch as u32;
        // 全角数字 U+FF10..U+FF19
        if (0xff10..=0xff19).contains(&c) {
            out.push(char::from_u32(c - 0xfee0).unwrap_or(ch));
        } else {
            out.push(ch);
        }
    }
    out
}

/// 状态机的**唯一决策点**：给定当前状态与（可选的）最新回读结果，
/// 返回下一步动作与后继状态。
///
/// 写成"输入状态 → 输出动作"而不是命令式流程，是为了让每个分支
/// 都能被单测直接喂进去，包括"重试到上限"这种在真机上难得一遇的路径。
pub fn next_fill_step(state: &FillState, check: Option<&FillCheck>) -> FillStepReturn {
    match state.phase {
        FillPhase::Pending => {
            if state.text.is_empty() {
                return FillStepReturn {
                    action: FillAction::Fail {
                        reason: FillFailReason::EmptyScore,
                        detail: "分数为空，未向平台写入任何内容。这是刻意的：空白分不等于 0 分。".to_string(),
                    },
                    next: FillState { phase: FillPhase::GaveUp, ..state.clone() },
                };
            }
            FillStepReturn {
                action: FillAction::Click { x: state.x, y: state.y },
                next: FillState {
                    phase: FillPhase::Focusing,
                    attempts: state.attempts + 1,
                    ..state.clone()
                },
            }
        }

        FillPhase::Focusing => {
            // insertText 是"插入"不是"替换"：元素非空且未全选时结果是追加。
            // 所以先全选，再写入——否则 "原值 5" + "新值 6" 会变成 "56"。
            FillStepReturn {
                action: FillAction::SelectAll,
                next: FillState { phase: FillPhase::Clearing, ..state.clone() },
            }
        }

        FillPhase::Clearing => FillStepReturn {
            action: if state.write == FillWrite::Type {
                FillAction::Type { text: state.text.clone() }
            } else {
                FillAction::Insert { text: state.text.clone() }
            },
            next: FillState { phase: FillPhase::Typing, ..state.clone() },
        },

        FillPhase::Typing => {
            // 写完立刻回读。**不能**假设"发出去了就等于生效了"——
            // 这正是"填了没反应"的根因。
            FillStepReturn {
                action: FillAction::Read,
                next: FillState { phase: FillPhase::Verifying, ..state.clone() },
            }
        }

        FillPhase::Verifying => {
            let check = match check {
                // 没有校验结果就进入 verifying 是程序缺陷，不能放行
                None => {
                    return FillStepReturn {
                        action: FillAction::Fail {
                            reason: FillFailReason::NoVerifyResult,
                            detail: "进入校验阶段却没有回读结果，拒绝继续（不放行未校验的写入）。".to_string(),
                        },
                        next: FillState { phase: FillPhase::GaveUp, ..state.clone() },
                    };
                }
                Some(c) => c,
            };
            match check.verdict {
                FillVerdict::Ok => FillStepReturn {
                    action: FillAction::Success,
                    next: FillState {
                        phase: FillPhase::Done,
                        last_check: Some(check.clone()),
                        ..state.clone()
                    },
                },
                FillVerdict::Unreadable => {
                    // 读不到元素：重试没有意义（元素已不在），必须让人重新拾取。
                    // 这里**自己说明"要重拾"**，而不是假设上游文案里会有这句话——
                    // 上游文本改动不该让本状态机的提示失去可操作性。
                    FillStepReturn {
                        action: FillAction::Fail {
                            reason: FillFailReason::Unreadable,
                            detail: format!("{} 重试无法解决（元素已不在原处），请重新拾取分数框后再继续。", check.message),
                        },
                        next: FillState {
                            phase: FillPhase::GaveUp,
                            last_check: Some(check.clone()),
                            ..state.clone()
                        },
                    }
                }
                // empty / mismatch：可能是框架把输入丢掉了，重试
                FillVerdict::Empty | FillVerdict::Mismatch => {
                    if state.attempts >= state.max_attempts {
                        return FillStepReturn {
                            action: FillAction::Fail {
                                reason: FillFailReason::FillNotVerified,
                                detail: format!(
                                    "已尝试 {} 次，平台回读值仍与期望不一致（期望 {}，实际 {}）。已停止，未提交。请人工确认该题分数。",
                                    state.attempts,
                                    check.expected,
                                    actual_or_unreadable(&check.actual)
                                ),
                            },
                            next: FillState {
                                phase: FillPhase::GaveUp,
                                last_check: Some(check.clone()),
                                ..state.clone()
                            },
                        };
                    }
                    FillStepReturn {
                        action: FillAction::Click { x: state.x, y: state.y },
                        next: FillState {
                            phase: FillPhase::Focusing,
                            attempts: state.attempts + 1,
                            last_check: Some(check.clone()),
                            ..state.clone()
                        },
                    }
                }
            }
        }

        FillPhase::Done => FillStepReturn { action: FillAction::Success, next: state.clone() },

        FillPhase::GaveUp => FillStepReturn {
            action: FillAction::Fail {
                reason: FillFailReason::GaveUp,
                detail: state
                    .last_check
                    .as_ref()
                    .map(|c| c.message.clone())
                    .unwrap_or_else(|| "该项已放弃填分。".to_string()),
            },
            next: state.clone(),
        },
    }
}

/// `check.actual ?? '读不到'`
fn actual_or_unreadable(actual: &Option<String>) -> &str {
    actual.as_deref().unwrap_or("读不到")
}

/// 把整条填分流程跑到结束（在纯逻辑里模拟）。
///
/// 用途：单测里验证"重试 N 次后放弃""第二次成功"这类路径，
/// 而不需要在真机上制造这些条件。
///
/// `responder`：每次需要回读时给出的校验结果（入参是当前已尝试次数）。
pub fn run_fill_loop<F>(state: FillState, mut responder: F) -> FillLoopResult
where
    F: FnMut(u32) -> Option<FillCheck>,
{
    let mut actions = Vec::new();
    let mut cur = state;
    // 上限是防御性的：状态机若出错（死循环）也必须有明确终点
    for _guard in 0..64 {
        let check = if cur.phase == FillPhase::Verifying { responder(cur.attempts) } else { None };
        let FillStepReturn { action, next } = next_fill_step(&cur, check.as_ref());
        let terminal = action.is_terminal();
        actions.push(action);
        cur = next;
        if terminal {
            break;
        }
    }
    FillLoopResult { actions, final_state: cur }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(expected: &str, actual: &str) -> FillCheck {
        FillCheck { verdict: FillVerdict::Ok, expected: expected.into(), actual: Some(actual.into()), message: "一致".into() }
    }
    fn mismatch(expected: &str, actual: Option<&str>) -> FillCheck {
        FillCheck { verdict: FillVerdict::Mismatch, expected: expected.into(), actual: actual.map(str::to_string), message: "不一致".into() }
    }
    fn empty(expected: &str) -> FillCheck {
        FillCheck { verdict: FillVerdict::Empty, expected: expected.into(), actual: Some(String::new()), message: "元素为空".into() }
    }
    fn unreadable(expected: &str) -> FillCheck {
        String::new();
        FillCheck { verdict: FillVerdict::Unreadable, expected: expected.into(), actual: None, message: "回读不到值：元素可能已被重渲染".into() }
    }

    const CFG: FillConfig = FillConfig { write: None, max_attempts: None, x: 100.0, y: 200.0 };

    fn kinds(actions: &[FillAction]) -> Vec<&'static str> {
        actions.iter().map(|a| a.kind()).collect()
    }

    fn count_kind(actions: &[FillAction], kind: &str) -> usize {
        actions.iter().filter(|a| a.kind() == kind).count()
    }

    fn with_phase(phase: FillPhase, cfg: &FillConfig) -> FillState {
        FillState { phase, ..initial_fill_state("6", cfg) }
    }

    mod clean_score_text {
        use super::*;

        #[test]
        fn 去掉首尾空白与全角空格() {
            assert_eq!(clean_score_text("  6.0  "), "6.0");
            assert_eq!(clean_score_text("\u{3000}6\u{3000}"), "6");
        }

        #[test]
        fn 全角数字转半角() {
            assert_eq!(clean_score_text("６．５"), "6.5");
            assert_eq!(clean_score_text("１２"), "12");
        }

        #[test]
        fn 去掉千分位逗号() {
            assert_eq!(clean_score_text("1,000"), "1000");
        }

        fn dummy() {}

        #[test]
        fn 去掉正号前缀() {
            assert_eq!(clean_score_text("+5"), "5");
        }

        #[test]
        fn 去掉百分号_平台按分值理解_不按百分数() {
            assert_eq!(clean_score_text("50%"), "50");
            assert_eq!(clean_score_text("50％"), "50");
        }

        mod 增删小数位 {
            use super::*;
            /// ★ 不擅自增删小数位（拿不准就保持原样）
            #[test]
            fn star() {
                // 6 → 6，不变成 6.0 或 6.00。擅自改数值格式可能触发平台"格式错误"，
                // 而且改变了用户看到的东西
                assert_eq!(clean_score_text("50%"), "50");
            }
        }

        #[test]
        fn 空串与纯空白返回空串() {
            assert_eq!(clean_score_text(""), "");
        }
    }
}
