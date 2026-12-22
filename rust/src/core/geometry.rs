//! 自动化纯逻辑：坐标换算、回读判定、错误分类、幂等提交状态机、截图裁剪、键位映射、结果汇总与节流。
//!
//! 移植自 Electron 版 `src/main/page/geometry.ts`。三条硬约束：
//! 1. 受控组件只能靠受信任键盘输入（`Input.insertText`），禁用 `el.value = x`
//! 2. OOPIF 的鼠标事件必须在**顶层 target** 派发
//! 3. 顶层视口坐标 = Σ(frameOffset) + frame 内局部坐标

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/* ------------------------------------------------- 约束 3：坐标累加 */

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x, y, width, height }
    }
}

/// 累加 iframe 偏移，算出元素在**顶层视口**中的矩形。
/// `local_rect` 是元素在最内层 frame 视口内的矩形，`frame_rects` 是从外到内每层 iframe 自身的矩形。
pub fn accumulate_offset(local_rect: Rect, frame_rects: &[Rect]) -> Rect {
    let mut dx = 0.0;
    let mut dy = 0.0;
    for r in frame_rects {
        dx += r.x;
        dy += r.y;
    }
    Rect { x: local_rect.x + dx, y: local_rect.y + dy, width: local_rect.width, height: local_rect.height }
}

/// 矩形中心点。JS 的 `Math.round` 对 .5 向正无穷取整，这里用 `floor(x + 0.5)` 保持一致。
pub fn center_of(r: Rect) -> (f64, f64) {
    (js_round(r.x + r.width / 2.0), js_round(r.y + r.height / 2.0))
}

fn js_round(v: f64) -> f64 {
    if !v.is_finite() {
        return v;
    }
    (v + 0.5).floor()
}

pub fn to_top_click_point(local_rect: Rect, frame_rects: &[Rect]) -> (f64, f64) {
    center_of(accumulate_offset(local_rect, frame_rects))
}

/// 判断点是否落在顶层视口内。派发鼠标事件前先拦掉必然失败的操作——
/// 坐标算错时若直接派发，会点到页面别的地方，可能误触发别的按钮（例如误提交）。
pub fn is_point_in_viewport(pt: (f64, f64), viewport: (f64, f64)) -> bool {
    pt.0 >= 0.0 && pt.1 >= 0.0 && pt.0 < viewport.0 && pt.1 < viewport.1
}

/* --------------------------------------------- 约束 1：填分回读判定 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FillVerdict {
    Ok,
    Empty,
    Mismatch,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FillCheck {
    pub verdict: FillVerdict,
    /// 期望写入的值
    pub expected: String,
    /// 回读到的值
    pub actual: Option<String>,
    pub message: String,
}

/// 从 CDP `Runtime.evaluate` 的各种返回形态里取出一个可比较的字符串。
/// 值可能藏在 `value` / `description` / `unserializableValue` 里。
pub fn read_returned_value(result: &serde_json::Value) -> Option<String> {
    use serde_json::Value;
    match result {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Object(obj) => {
            if let Some(v) = obj.get("value") {
                return match v {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    other => Some(other.to_string()),
                };
            }
            if let Some(Value::String(s)) = obj.get("unserializableValue") {
                return Some(s.clone());
            }
            if let Some(Value::String(s)) = obj.get("description") {
                return Some(s.clone());
            }
            None
        }
        other => Some(other.to_string()),
    }
}

/// 判定一次填分是否成功。`unreadable` 优先于 `mismatch`：回读不到值与"填进去了但值不对"
/// 是两种不同的故障，处置也不同（前者要重拾元素）。
pub fn verify_filled_value(expected: &str, actual: Option<&str>) -> FillCheck {
    let Some(actual) = actual else {
        return FillCheck {
            verdict: FillVerdict::Unreadable,
            expected: expected.to_string(),
            actual: None,
            message: "回读不到值：元素可能已被重渲染或从 DOM 中移除，需要重新拾取。".into(),
        };
    };
    if actual.trim().is_empty() {
        return FillCheck {
            verdict: FillVerdict::Empty,
            expected: expected.to_string(),
            actual: Some(actual.to_string()),
            message: "回读为空：写入未生效（受控组件未收到受信任输入事件）。".into(),
        };
    }
    if normalize_numeric(expected) == normalize_numeric(actual) {
        return FillCheck {
            verdict: FillVerdict::Ok,
            expected: expected.to_string(),
            actual: Some(actual.to_string()),
            message: "回读一致。".into(),
        };
    }
    FillCheck {
        verdict: FillVerdict::Mismatch,
        expected: expected.to_string(),
        actual: Some(actual.to_string()),
        message: format!("回读不一致：期望 {expected}，实际 {actual}。"),
    }
}

/// 数值归一化：统一全角、去掉单位与空格，并把 6.0 与 6 视为同一值。
pub fn normalize_numeric(s: &str) -> String {
    let mut t: String = s
        .chars()
        .map(|c| {
            let code = c as u32;
            if (0xFF10..=0xFF19).contains(&code) {
                char::from_u32(code - 0xFEE0).unwrap_or(c)
            } else {
                c
            }
        })
        .collect();
    t = t.replace('．', ".").replace('\u{3000}', "");
    t.retain(|c: char| !c.is_whitespace());
    if t.ends_with('分') || t.ends_with('点') {
        t.pop();
    }
    if let Ok(n) = t.parse::<f64>() {
        // 必须是普通十进制形态，与 JS 的 /^-?\d+(\.\d+)?$/ 一致（排除 1e3、inf、nan）
        let plain = !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-');
        if plain && n.is_finite() {
            return js_number_to_string(n);
        }
    }
    t
}

/// JS 的 `String(number)`：整数值不带小数点。
fn js_number_to_string(n: f64) -> String {
    if n == n.trunc() && n.abs() < 1e21 {
        return format!("{}", n as i64);
    }
    let s = format!("{}", n);
    s
}

/* ------------------------------------------------------- 错误分类 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoErrorKind {
    PickMissing,
    ElementNotFound,
    ValueMismatch,
    ValueUnreadable,
    Timeout,
    SubmitFailed,
    AiFailed,
    PageChanged,
    OutOfViewport,
    Cancelled,
    Unknown,
}

impl AutoErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AutoErrorKind::PickMissing => "PICK_MISSING",
            AutoErrorKind::ElementNotFound => "ELEMENT_NOT_FOUND",
            AutoErrorKind::ValueMismatch => "VALUE_MISMATCH",
            AutoErrorKind::ValueUnreadable => "VALUE_UNREADABLE",
            AutoErrorKind::Timeout => "TIMEOUT",
            AutoErrorKind::SubmitFailed => "SUBMIT_FAILED",
            AutoErrorKind::AiFailed => "AI_FAILED",
            AutoErrorKind::PageChanged => "PAGE_CHANGED",
            AutoErrorKind::OutOfViewport => "OUT_OF_VIEWPORT",
            AutoErrorKind::Cancelled => "CANCELLED",
            AutoErrorKind::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifiedError {
    pub kind: AutoErrorKind,
    /// 是否应当中断整轮（false = 只告警，继续下一份）
    pub fatal: bool,
    pub retryable: bool,
    pub message: String,
    /// 处置建议，直接写进日志
    pub action: String,
}

/// 是否命中规则。`pattern` 里的 `|` 表示"或"，每一段不区分大小写地做子串匹配。
/// 对应 TS 里的 `/A|B|C/i` 形式的正则。
fn hit(s: &str, pattern: &str) -> bool {
    let lower = s.to_lowercase();
    pattern.split('|').any(|alt| lower.contains(&alt.to_lowercase()))
}

/// 把一段错误文本归类，给出是否中断、是否重试与处置建议。规则顺序与 TS 完全一致。
pub fn classify_error(raw: &str) -> ClassifiedError {
    let s = raw;
    let make = |kind, fatal, retryable, action: &str| ClassifiedError {
        kind,
        fatal,
        retryable,
        message: s.to_string(),
        action: action.to_string(),
    };
    // 取消放在最前：/停止/ 是宽匹配，若放在后面会被其它规则先命中。
    if hit(s, "CANCEL|取消|已停止|手动停止") || (s.contains("用户") && s.contains("停止")) {
        return make(AutoErrorKind::Cancelled, false, false, "用户主动停止。已完成进度保留，可断点续跑。");
    }
    if hit(s, "VALUE_MISMATCH") {
        return make(AutoErrorKind::ValueMismatch, false, true, "按 SPEC P2-8 降级为警告并继续，不中断连续阅卷；同时记录该平台/该题型。");
    }
    if hit(s, "VALUE_UNREADABLE|回读不到|写入未生效") {
        return make(
            AutoErrorKind::ValueUnreadable,
            false,
            true,
            "回读不到值或写入未生效。先怀疑拾取元素已被重渲染替换：重新拾取该输入框；若反复出现，检查是否用了受信任输入（Input.insertText）。",
        );
    }
    if hit(s, "ELEMENT_NOT_FOUND|找不到") || (s.contains("元素") && (s.contains("不存在") || s.contains("消失") || s.contains("移除"))) {
        return make(
            AutoErrorKind::ElementNotFound,
            false,
            true,
            "目标元素不存在或已被移除。确认页面是否已跳转/改版；同一坐标连续多次失败应重新拾取。",
        );
    }
    if hit(s, "OUT_OF_VIEWPORT") {
        return make(
            AutoErrorKind::OutOfViewport,
            false,
            false,
            "坐标超出视口，已拦下未派发。请检查是否滚动过页面或 frame 结构变化，需重新拾取。",
        );
    }
    if hit(s, "PICK_MISSING|未拾取") {
        return make(AutoErrorKind::PickMissing, false, false, "分数框/提交按钮尚未拾取。请先在面板完成拾取。");
    }
    if hit(s, "PAGE_CHANGED") || (s.contains("结构") && s.contains("变化")) {
        return make(
            AutoErrorKind::PageChanged,
            true,
            false,
            "页面结构指纹与拾取时不一致（平台改版）。已暂停并保留已完成进度，需重新拾取后再继续。",
        );
    }
    if hit(s, "TIMEOUT|超时") {
        return make(AutoErrorKind::Timeout, false, true, "超时未取得下一份试卷。检查平台是否已无待批作业，或加大下一份等待时间。");
    }
    if hit(s, "SUBMIT|提交失败") {
        return make(AutoErrorKind::SubmitFailed, false, true, "提交失败。按幂等状态机处理：该份标记为失败，可重试；不得重复提交。");
    }
    if hit(s, "AI_|评分失败") {
        return make(AutoErrorKind::AiFailed, false, true, "AI 评分失败。该份跳过填分，只告警不中断；若连续多份失败应检查 API 配置。");
    }
    ClassifiedError {
        kind: AutoErrorKind::Unknown,
        fatal: false,
        retryable: false,
        message: s.to_string(),
        action: "未知错误。已记录原始信息，请附日志排查。".into(),
    }
}

/* --------------------------------------------------- 幂等提交状态机 */

/// `unknown` 与 `failed` 必须分开：`failed` 是点击还没发出就被拦下，重试安全；
/// `unknown` 是点击已经发出但没确认换卷，重试等于二次提交。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SubmitState {
    #[default]
    Idle,
    InFlight,
    Submitted,
    Failed,
    Unknown,
}

/// 结果不明时唯一的出路：由人工确认平台状态后放行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitEvent {
    Start,
    Ok,
    Fail,
    Unknown,
    Reset,
    /// 人工确认后放行：平台实际没有收到这份，可以从头再来
    ManualRelease,
}

pub fn can_submit(state: SubmitState, submission_id: &str, submitted_ids: &BTreeSet<String>) -> bool {
    if matches!(state, SubmitState::InFlight | SubmitState::Submitted | SubmitState::Unknown) {
        return false;
    }
    !submitted_ids.contains(submission_id)
}

/// 状态迁移：只允许合法迁移，非法迁移原样返回旧状态。
pub fn next_submit_state(current: SubmitState, event: SubmitEvent) -> SubmitState {
    use SubmitEvent as E;
    use SubmitState as S;
    match current {
        S::Idle => match event {
            E::Start => S::InFlight,
            _ => S::Idle,
        },
        S::InFlight => match event {
            E::Ok => S::Submitted,
            // 点击前被拦：没发出去，可以重试
            E::Fail => S::Failed,
            // 点击后没确认换卷：结果不明，锁死（不接受 start/reset）
            E::Unknown => S::Unknown,
            _ => S::InFlight,
        },
        S::Submitted => match event {
            E::Reset => S::Idle,
            _ => S::Submitted,
        },
        S::Failed => match event {
            E::Start => S::InFlight,
            E::Reset => S::Idle,
            _ => S::Failed,
        },
        // 只有外部人工放行才允许离开这个状态
        S::Unknown => match event {
            E::ManualRelease => S::Idle,
            _ => S::Unknown,
        },
    }
}

/* -------------------------------------------------- 截图与像素比 */

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DevicePixelClip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

/// 把 CSS 像素矩形换算成设备像素矩形，并先夹进视口。
pub fn to_device_pixel_clip(rect: Rect, device_pixel_ratio: f64, viewport: (f64, f64)) -> DevicePixelClip {
    let scale = if device_pixel_ratio > 0.0 { device_pixel_ratio } else { 1.0 };
    let x = rect.x.clamp(0.0, viewport.0);
    let y = rect.y.clamp(0.0, viewport.1);
    let right = x.max((rect.x + rect.width).min(viewport.0));
    let bottom = y.max((rect.y + rect.height).min(viewport.1));
    DevicePixelClip {
        x: js_round(x * scale),
        y: js_round(y * scale),
        width: js_round((right - x) * scale).max(1.0),
        height: js_round((bottom - y) * scale).max(1.0),
        scale,
    }
}

/* ------------------------------------------------------- 键位映射 */

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    pub code: String,
    pub key_code: u32,
    pub text: Option<String>,
}

/// 取按键的 CDP 参数。数字与字母键按 US 布局推算 keyCode。
pub fn key_info_for_key(key: &str) -> KeyInfo {
    let named = match key {
        "Enter" => Some(("Enter", 13, Some("\r".to_string()))),
        "Tab" => Some(("Tab", 9, None)),
        "Backspace" => Some(("Backspace", 8, None)),
        "Delete" => Some(("Delete", 46, None)),
        "Escape" => Some(("Escape", 27, None)),
        "ArrowLeft" => Some(("ArrowLeft", 37, None)),
        "ArrowUp" => Some(("ArrowUp", 38, None)),
        "ArrowRight" => Some(("ArrowRight", 39, None)),
        "ArrowDown" => Some(("ArrowDown", 40, None)),
        _ => None,
    };
    if let Some((code, kc, text)) = named {
        return KeyInfo { code: code.into(), key_code: kc, text };
    }
    let mut chars = key.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        let upper = ch.to_ascii_uppercase();
        if upper.is_ascii_uppercase() {
            return KeyInfo { code: format!("Key{upper}"), key_code: upper as u32, text: Some(ch.to_string()) };
        }
        if ch.is_ascii_digit() {
            return KeyInfo { code: format!("Digit{ch}"), key_code: ch as u32, text: Some(ch.to_string()) };
        }
        if ch == '.' {
            return KeyInfo { code: "Period".into(), key_code: 190, text: Some(ch.to_string()) };
        }
        if ch == '-' {
            return KeyInfo { code: "Minus".into(), key_code: 189, text: Some(ch.to_string()) };
        }
        return KeyInfo { code: ch.to_string(), key_code: 0, text: Some(ch.to_string()) };
    }
    KeyInfo { code: key.into(), key_code: 0, text: None }
}

/* ------------------------------------------------ 单份隔离与续跑 */

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperOutcome {
    pub submission_id: String,
    pub ok: bool,
    pub error_kind: Option<AutoErrorKind>,
    /// 已提交则记入幂等集合
    pub submitted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub submitted: usize,
    pub fatal_kinds: Vec<AutoErrorKind>,
    /// 续跑时应跳过的 submissionId
    pub completed_ids: Vec<String>,
    pub failed_ids: Vec<String>,
}

/// 汇总一轮运行的结果，并算出可续跑的起点。单份隔离：一份失败不影响其他份，不做短路。
pub fn summarize_run(outcomes: &[PaperOutcome]) -> RunSummary {
    let mut completed_ids = Vec::new();
    let mut failed_ids = Vec::new();
    let mut submitted = 0;
    let mut fatal_kinds: BTreeSet<AutoErrorKind> = BTreeSet::new();

    for o in outcomes {
        if o.ok {
            completed_ids.push(o.submission_id.clone());
            if o.submitted {
                submitted += 1;
            }
        } else {
            failed_ids.push(o.submission_id.clone());
            if let Some(kind) = o.error_kind {
                if classify_error(kind.as_str()).fatal {
                    fatal_kinds.insert(kind);
                }
            }
        }
    }

    RunSummary {
        total: outcomes.len(),
        succeeded: completed_ids.len(),
        failed: failed_ids.len(),
        submitted,
        fatal_kinds: fatal_kinds.into_iter().collect(),
        completed_ids,
        failed_ids,
    }
}

impl PartialOrd for AutoErrorKind {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for AutoErrorKind {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

/* ------------------------------------------------------- 节流计算 */

/// 计算两次操作之间的实际等待时长：加减 ±jitter 的抖动，降低被风控识别为机器人的概率。
pub fn throttled_delay(base_ms: u64, jitter: f64, mut rng: impl FnMut() -> f64) -> u64 {
    let clamped = jitter.clamp(0.0, 0.5);
    if base_ms == 0 {
        return 0;
    }
    let factor = 1.0 + (rng() * 2.0 - 1.0) * clamped;
    js_round(base_ms as f64 * factor).max(0.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn accumulate_without_iframe_returns_as_is() {
        let r = Rect::new(10.0, 20.0, 30.0, 40.0);
        assert_eq!(accumulate_offset(r, &[]), r);
    }

    #[test]
    fn accumulate_single_iframe_adds_its_offset() {
        let r = Rect::new(10.0, 20.0, 30.0, 40.0);
        let out = accumulate_offset(r, &[Rect::new(100.0, 50.0, 800.0, 600.0)]);
        assert_eq!((out.x, out.y, out.width, out.height), (110.0, 70.0, 30.0, 40.0));
    }

    #[test]
    fn accumulate_two_nested_iframes_layer_by_layer() {
        let r = Rect::new(10.0, 20.0, 30.0, 40.0);
        let out = accumulate_offset(r, &[Rect::new(100.0, 50.0, 800.0, 600.0), Rect::new(5.0, 15.0, 400.0, 300.0)]);
        assert_eq!((out.x, out.y), (115.0, 85.0));
        assert_eq!((out.width, out.height), (30.0, 40.0), "尺寸取最内层");
    }

    #[test]
    fn accumulate_negative_and_fractional_offsets() {
        let r = Rect::new(10.0, 20.0, 30.0, 40.0);
        let out = accumulate_offset(r, &[Rect::new(-40.0, -5.0, 800.0, 600.0)]);
        assert_eq!((out.x, out.y), (-30.0, 15.0));
        let out = accumulate_offset(r, &[Rect::new(0.5, 0.25, 800.0, 600.0)]);
        assert_eq!((out.x, out.y), (10.5, 20.25), "小数偏移不被取整");
    }

    #[test]
    fn center_of_rect_rounds_like_js() {
        assert_eq!(center_of(Rect::new(0.0, 0.0, 10.0, 20.0)), (5.0, 10.0));
        assert_eq!(center_of(Rect::new(0.0, 0.0, 5.0, 5.0)), (3.0, 3.0), "2.5 取整为 3（JS Math.round）");
        let pt = to_top_click_point(Rect::new(10.0, 20.0, 30.0, 40.0), &[Rect::new(100.0, 50.0, 800.0, 600.0)]);
        assert_eq!(pt, (125.0, 90.0));
    }

    #[test]
    fn point_in_viewport() {
        assert!(is_point_in_viewport((0.0, 0.0), (1280.0, 720.0)));
        assert!(is_point_in_viewport((1279.9, 719.9), (1280.0, 720.0)));
        assert!(!is_point_in_viewport((1280.0, 10.0), (1280.0, 720.0)));
        assert!(!is_point_in_viewport((-1.0, 10.0), (1280.0, 720.0)), "宁可什么都不做，也不要点错");
        assert!(!is_point_in_viewport((10.0, 720.0), (1280.0, 720.0)));
    }

    #[test]
    fn read_returned_value_handles_remote_object_shapes() {
        assert_eq!(read_returned_value(&json!("6")), Some("6".into()));
        assert_eq!(read_returned_value(&json!(6)), Some("6".into()));
        assert_eq!(read_returned_value(&json!(true)), Some("true".into()));
        assert_eq!(read_returned_value(&json!(null)), None);
        assert_eq!(read_returned_value(&json!({"value": 5})), Some("5".into()));
        assert_eq!(read_returned_value(&json!({"value": null})), None);
        assert_eq!(read_returned_value(&json!({"unserializableValue": "NaN"})), Some("NaN".into()));
        assert_eq!(read_returned_value(&json!({"description": "HTMLInputElement"})), Some("HTMLInputElement".into()));
        assert_eq!(read_returned_value(&json!({"value": {"a": 1}})), Some("{\"a\":1}".into()));
        assert_eq!(read_returned_value(&json!({})), None);
    }

    #[test]
    fn normalize_numeric_treats_harmless_differences_as_equal() {
        assert_eq!(normalize_numeric("6"), normalize_numeric("6.0"));
        assert_eq!(normalize_numeric(" 6 "), "6");
        assert_eq!(normalize_numeric("6分"), "6");
        assert_eq!(normalize_numeric("６．５"), "6.5");
        assert_eq!(normalize_numeric("  6 分 "), "6");
        assert_eq!(normalize_numeric("abc"), "abc");
        assert_eq!(normalize_numeric(" abc "), "abc");
        assert_ne!(normalize_numeric("6"), normalize_numeric("7"));
    }

    #[test]
    fn verify_filled_value_distinguishes_four_outcomes() {
        assert_eq!(verify_filled_value("8", Some("8")).verdict, FillVerdict::Ok);
        assert_eq!(verify_filled_value("8.0", Some(" 8 ")).verdict, FillVerdict::Ok);
        assert_eq!(verify_filled_value("8", None).verdict, FillVerdict::Unreadable);
        assert_eq!(verify_filled_value("8", Some("")).verdict, FillVerdict::Empty);
        assert_eq!(verify_filled_value("8", Some("   ")).verdict, FillVerdict::Empty, "纯空白算 empty 而非 mismatch");
        assert_eq!(verify_filled_value("8", Some("9")).verdict, FillVerdict::Mismatch);
        assert!(verify_filled_value("8", Some("9")).message.contains("期望 8"));
    }

    #[test]
    fn classify_error_decides_fatal_and_retryable() {
        let c = classify_error("VALUE_MISMATCH: 期望 8，实际 9");
        assert_eq!(c.kind, AutoErrorKind::ValueMismatch);
        assert!(!c.fatal && c.retryable);

        let c = classify_error("PAGE_CHANGED: 结构指纹不一致");
        assert_eq!(c.kind, AutoErrorKind::PageChanged);
        assert!(c.fatal && !c.retryable, "平台改版必须重拾");

        let c = classify_error("OUT_OF_VIEWPORT");
        assert_eq!(c.kind, AutoErrorKind::OutOfViewport);
        assert!(!c.retryable, "重试也没用");

        assert_eq!(classify_error("PICK_MISSING: 未拾取分数框").kind, AutoErrorKind::PickMissing);
        assert_eq!(classify_error("ELEMENT_NOT_FOUND: 元素已消失").kind, AutoErrorKind::ElementNotFound);
        assert_eq!(classify_error("VALUE_UNREADABLE: 回读不到值").kind, AutoErrorKind::ValueUnreadable);

        let c = classify_error("TIMEOUT: 等待超时");
        assert_eq!(c.kind, AutoErrorKind::Timeout);
        assert!(c.retryable);

        let c = classify_error("AI_FAILED: 评分失败");
        assert_eq!(c.kind, AutoErrorKind::AiFailed);
        assert!(!c.fatal, "AI 失败不中断轮次");

        assert_eq!(classify_error("用户点击了停止").kind, AutoErrorKind::Cancelled);
        assert_eq!(classify_error("CANCELLED").kind, AutoErrorKind::Cancelled);
        assert_eq!(classify_error("平台停止响应").kind, AutoErrorKind::Unknown, "不能被误判为用户取消");

        let c = classify_error("随便一段话");
        assert_eq!(c.kind, AutoErrorKind::Unknown);
        assert_eq!(c.message, "随便一段话");
        assert_eq!(classify_error("").kind, AutoErrorKind::Unknown, "空输入不抛异常");
    }

    #[test]
    fn can_submit_refuses_duplicates_and_uncertain_states() {
        let mut done = BTreeSet::new();
        assert!(can_submit(SubmitState::Idle, "a", &done));
        done.insert("a".to_string());
        assert!(!can_submit(SubmitState::Idle, "a", &done), "同一份已提交过，不许再提交");
        assert!(!can_submit(SubmitState::InFlight, "b", &done), "进行中不许再次提交");
        assert!(!can_submit(SubmitState::Submitted, "b", &done));
        assert!(!can_submit(SubmitState::Unknown, "b", &done), "结果不明一律不允许再提交");
        assert!(can_submit(SubmitState::Failed, "b", &done), "点击前失败可重试");
    }

    #[test]
    fn next_submit_state_allows_only_legal_transitions() {
        use SubmitEvent as E;
        use SubmitState as S;
        assert_eq!(next_submit_state(S::Idle, E::Start), S::InFlight);
        assert_eq!(next_submit_state(S::InFlight, E::Ok), S::Submitted);
        assert_eq!(next_submit_state(S::InFlight, E::Fail), S::Failed);
        assert_eq!(next_submit_state(S::Idle, E::Ok), S::Idle, "非法迁移不改状态");
        assert_eq!(next_submit_state(S::InFlight, E::Start), S::InFlight);
        assert_eq!(next_submit_state(S::Submitted, E::Reset), S::Idle);
        assert_eq!(next_submit_state(S::Failed, E::Start), S::InFlight);
        assert_eq!(next_submit_state(S::Failed, E::Reset), S::Idle);
    }

    #[test]
    fn unknown_state_is_permanently_locked_until_manual_release() {
        use SubmitEvent as E;
        use SubmitState as S;
        assert_eq!(next_submit_state(S::InFlight, E::Unknown), S::Unknown);
        for ev in [E::Start, E::Reset, E::Ok, E::Fail, E::Unknown] {
            assert_eq!(next_submit_state(S::Unknown, ev), S::Unknown, "{ev:?} 不应改变 unknown");
        }
        assert_eq!(next_submit_state(S::Unknown, E::ManualRelease), S::Idle);
    }

    #[test]
    fn device_pixel_clip_scales_and_clamps() {
        let c = to_device_pixel_clip(Rect::new(10.0, 20.0, 30.0, 40.0), 1.0, (1280.0, 720.0));
        assert_eq!((c.x, c.y, c.width, c.height), (10.0, 20.0, 30.0, 40.0));
        let c = to_device_pixel_clip(Rect::new(10.0, 20.0, 30.0, 40.0), 2.0, (1280.0, 720.0));
        assert_eq!((c.x, c.y, c.width, c.height), (20.0, 40.0, 60.0, 80.0));
        let c = to_device_pixel_clip(Rect::new(10.0, 20.0, 30.0, 40.0), 0.0, (1280.0, 720.0));
        assert_eq!(c.scale, 1.0, "非法 dpr 回退为 1");
        let c = to_device_pixel_clip(Rect::new(-50.0, 700.0, 30.0, 40.0), 1.0, (1280.0, 720.0));
        assert_eq!((c.x, c.y, c.width, c.height), (0.0, 700.0, 1.0, 20.0), "越界被夹进视口");
        let c = to_device_pixel_clip(Rect::new(5000.0, 5000.0, 30.0, 40.0), 1.0, (1280.0, 720.0));
        assert_eq!((c.width, c.height), (1.0, 1.0), "完全在视口外仍至少 1×1");
    }

    #[test]
    fn key_info_for_key_maps_us_layout() {
        assert_eq!(key_info_for_key("Enter"), KeyInfo { code: "Enter".into(), key_code: 13, text: Some("\r".into()) });
        assert_eq!(key_info_for_key("Backspace").key_code, 8);
        let k = key_info_for_key("5");
        assert_eq!((k.code.as_str(), k.key_code), ("Digit5", 53));
        assert_eq!(k.text.as_deref(), Some("5"));
        let k = key_info_for_key("a");
        assert_eq!((k.code.as_str(), k.key_code, k.text.as_deref()), ("KeyA", 65, Some("a")));
        assert_eq!(key_info_for_key(".").key_code, 190);
        assert_eq!(key_info_for_key("F13").key_code, 0, "未知键不抛异常");
    }

    #[test]
    fn summarize_run_isolates_failures_and_supports_resume() {
        let outcomes = vec![
            PaperOutcome { submission_id: "1".into(), ok: true, error_kind: None, submitted: true },
            PaperOutcome { submission_id: "2".into(), ok: false, error_kind: Some(AutoErrorKind::ValueMismatch), submitted: false },
            PaperOutcome { submission_id: "3".into(), ok: true, error_kind: None, submitted: false },
            PaperOutcome { submission_id: "4".into(), ok: false, error_kind: Some(AutoErrorKind::PageChanged), submitted: false },
        ];
        let s = summarize_run(&outcomes);
        assert_eq!((s.total, s.succeeded, s.failed), (4, 2, 2), "一份失败不影响其他份");
        assert_eq!(s.completed_ids, vec!["1".to_string(), "3".to_string()], "续跑只处理未完成的");
        assert_eq!(s.failed_ids, vec!["2".to_string(), "4".to_string()]);
        assert_eq!(s.submitted, 1, "已成功但未提交的不计入 submitted");
        assert_eq!(s.fatal_kinds, vec![AutoErrorKind::PageChanged]);
        assert_eq!(summarize_run(&[]).total, 0);
    }

    #[test]
    fn throttled_delay_stays_in_range() {
        assert_eq!(throttled_delay(1000, 0.0, || 0.99), 1000, "jitter=0 时精确等于基准");
        assert_eq!(throttled_delay(0, 0.2, || 0.5), 0);
        let lo = throttled_delay(1000, 0.2, || 0.0);
        let hi = throttled_delay(1000, 0.2, || 1.0);
        assert_eq!((lo, hi), (800, 1200), "±20% 区间");
        let hi = throttled_delay(1000, 5.0, || 1.0);
        assert_eq!(hi, 1500, "jitter 被限制在 0.5 以内");
        assert!(throttled_delay(1000, 0.5, || 1.0) >= 0);
    }
}
