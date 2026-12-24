//! 拾取编排与改版检测（纯逻辑，无 CDP、无窗口依赖）。
//!
//! 移植自 Electron 版 `src/main/page/picker.ts`，对齐其坐标累加、
//! 拾取校验、协议校验、URL 档案键与结构指纹漂移检测。
//!
//! framePath 的设计取舍：
//!   用 `0 > 2 > 1` 这种序号路径而不是易变的 frameId，配合结构指纹做失效检测。
//!
//! 诚实边界：
//! - 本模块只覆盖纯计算层；真实浏览器元素拾取、CDP `Page.getFrameTree`
//!   与 `frameId` 映射仍需在真机 Chrome/Edge + 阅卷平台上验证。
//! - 尚未接入 `ui/panels/browser.rs` 运行前自动改版拦截流程。

use crate::core::geometry::{accumulate_offset, is_point_in_viewport, Rect};
pub use crate::core::selector::selector_still_valid;
use crate::core::selector::{structure_fingerprint, PageDom};
use crate::model::{now_ms, PickKind, PickMode, PickResult, SelectorCandidateLite};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use url::Url;

/* --------------------------------------------------------- 原始上报与上下文 */

/// 页面上报的原始拾取数据（对应 TS 的 `RawPagePick` / `PickReport`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawPagePick {
    pub kind: PickKind,
    pub selector: String,
    pub local_x: f64,
    pub local_y: f64,
    pub width: f64,
    pub height: f64,
    pub tag: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<SelectorCandidateLite>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<i64>,
}

pub type PickReport = RawPagePick;

#[derive(Debug, Clone, PartialEq)]
pub struct PickContext {
    pub window_id: i64,
    /// 从顶层到该 frame 的序号路径，顶层为空
    pub frame_path: Vec<i64>,
    /// 每层 iframe 相对其父 frame 的矩形，从外到内
    pub frame_rects: Vec<Rect>,
    /// 顶层视口尺寸，用于越界拦截
    pub viewport: (f64, f64),
    /// 该 frame 是否跨域
    pub cross_origin: bool,
}

fn js_round_i64(v: f64) -> f64 {
    if !v.is_finite() {
        return v;
    }
    (v + 0.5).floor()
}

/// 把页面上报的原始拾取结果换算成最终 [`PickResult`]。
///
/// 关键：`local_x / local_y` 是元素相对所在 frame 视口的坐标，
/// 必须经 [`accumulate_offset`] 累加各层 iframe 偏移才是顶层坐标。
pub fn build_pick_result(raw: &RawPagePick, ctx: &PickContext) -> PickResult {
    let local_rect = Rect::new(raw.local_x, raw.local_y, raw.width, raw.height);
    let top_rect = accumulate_offset(local_rect, &ctx.frame_rects);
    let top_x = js_round_i64(top_rect.x + top_rect.width / 2.0);
    let top_y = js_round_i64(top_rect.y + top_rect.height / 2.0);

    let candidates = raw.candidates.as_ref().and_then(|list| {
        if list.is_empty() {
            None
        } else {
            Some(
                list.iter()
                    .map(|c| SelectorCandidateLite {
                        kind: c.kind.clone(),
                        selector: c.selector.clone(),
                        score: c.score,
                    })
                    .collect::<Vec<_>>(),
            )
        }
    });

    let selector = if !raw.selector.is_empty() {
        Some(raw.selector.clone())
    } else {
        candidates
            .as_ref()
            .and_then(|v| v.first())
            .map(|c| c.selector.clone())
    };

    PickResult {
        kind: raw.kind,
        mode: PickMode::Element,
        top_x,
        top_y,
        local_x: raw.local_x,
        local_y: raw.local_y,
        frame_path: ctx.frame_path.clone(),
        selector,
        candidates,
        width: raw.width,
        height: raw.height,
        tag: Some(raw.tag.clone()),
        in_iframe: !ctx.frame_path.is_empty(),
        picked_at: now_ms(),
    }
}

/// 坐标模式（Canvas 平台）：无选择器，只有一组持久化的坐标。
pub fn build_coordinate_pick(
    kind: PickKind,
    local_x: f64,
    local_y: f64,
    ctx: &PickContext,
) -> PickResult {
    let local_rect = Rect::new(local_x, local_y, 0.0, 0.0);
    let top_rect = accumulate_offset(local_rect, &ctx.frame_rects);

    PickResult {
        kind,
        mode: PickMode::Coordinate,
        top_x: js_round_i64(top_rect.x),
        top_y: js_round_i64(top_rect.y),
        local_x,
        local_y,
        frame_path: ctx.frame_path.clone(),
        selector: None,
        candidates: None,
        width: 0.0,
        height: 0.0,
        tag: Some("#canvas".to_string()),
        in_iframe: !ctx.frame_path.is_empty(),
        picked_at: now_ms(),
    }
}

/* --------------------------------------------------------- 校验 */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PickProblemLevel {
    Ok,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickProblem {
    pub level: PickProblemLevel,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickKindProblem {
    pub kind: PickKind,
    pub level: PickProblemLevel,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

impl PickKindProblem {
    fn from_problem(kind: PickKind, p: PickProblem) -> Self {
        Self {
            kind,
            level: p.level,
            code: p.code,
            message: p.message,
            action: p.action,
        }
    }
}

/// 由谁按下"提交"：拾取了合法提交按钮由软件点，否则由平台自动保存/提交。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubmitMode {
    Software,
    Platform,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickSetValidation {
    pub ready: bool,
    pub submit_mode: SubmitMode,
    pub problems: Vec<PickKindProblem>,
}

/// 校验单个拾取结果是否可用。
///
/// 越界坐标在派发任何鼠标事件前拦下，避免误点到其他控件（例如提交按钮）。
pub fn validate_pick(pick: &PickResult, viewport: (f64, f64)) -> PickProblem {
    if !is_point_in_viewport((pick.top_x, pick.top_y), viewport) {
        return PickProblem {
            level: PickProblemLevel::Error,
            code: "OUT_OF_VIEWPORT".to_string(),
            message: format!(
                "目标坐标 ({}, {}) 在视口 {}×{} 之外。",
                pick.top_x, pick.top_y, viewport.0, viewport.1
            ),
            action: Some("页面可能已滚动或 frame 结构变化。未派发任何鼠标事件，请重新拾取。".to_string()),
        };
    }

    if pick.mode == PickMode::Element && pick.selector.as_deref().unwrap_or("").is_empty() {
        return PickProblem {
            level: PickProblemLevel::Warn,
            code: "NO_SELECTOR".to_string(),
            message: "元素模式下未取得选择器，只能依赖坐标定位。".to_string(),
            action: Some("页面改版后坐标会失效且无法自动检测。建议重新拾取，或在面板中确认切换为坐标模式。".to_string()),
        };
    }

    if pick.width == 0.0 || pick.height == 0.0 {
        return PickProblem {
            level: PickProblemLevel::Warn,
            code: "ZERO_SIZE".to_string(),
            message: "拾取到的目标尺寸为 0，可能是隐藏元素或坐标模式。".to_string(),
            action: Some("若该元素应为可见输入框，请重新拾取；坐标模式可忽略此提示。".to_string()),
        };
    }

    PickProblem {
        level: PickProblemLevel::Ok,
        code: "OK".to_string(),
        message: "拾取结果可用。".to_string(),
        action: None,
    }
}

/// 校验一整套拾取是否齐全且自洽。
///
/// 必填项只有「分数输入框」；「提交按钮」可选（缺失时发 `Info` 并切回 `Platform` 模式，
/// 避免静默不提交让用户误以为已提交）；「题目区域」可选。
pub fn validate_pick_set(
    picks: &HashMap<PickKind, PickResult>,
    viewport: (f64, f64),
) -> PickSetValidation {
    let mut problems = Vec::new();

    for kind in [PickKind::ScoreInput, PickKind::SubmitButton, PickKind::QuestionRegion] {
        let Some(pick) = picks.get(&kind) else {
            match kind {
                PickKind::ScoreInput => problems.push(PickKindProblem {
                    kind,
                    level: PickProblemLevel::Error,
                    code: "PICK_MISSING".to_string(),
                    message: format!("{}尚未拾取。", label_of(kind)),
                    action: Some("自动运行前必须完成该项拾取。".to_string()),
                }),
                PickKind::SubmitButton => problems.push(PickKindProblem {
                    kind,
                    level: PickProblemLevel::Info,
                    code: "SUBMIT_BY_PLATFORM".to_string(),
                    message: "未拾取提交按钮。".to_string(),
                    action: Some(
                        "软件将只填分、不点提交，由平台自己的保存/提交流程生效。若需要软件代点提交，请补拾取提交按钮。"
                            .to_string(),
                    ),
                }),
                PickKind::QuestionRegion => {}
            }
            continue;
        };
        problems.push(PickKindProblem::from_problem(kind, validate_pick(pick, viewport)));
    }

    let ready = !problems.iter().any(|p| p.level == PickProblemLevel::Error);
    let submit_error = problems
        .iter()
        .any(|p| p.kind == PickKind::SubmitButton && p.level == PickProblemLevel::Error);
    let submit_mode = if picks.contains_key(&PickKind::SubmitButton) && !submit_error {
        SubmitMode::Software
    } else {
        SubmitMode::Platform
    };

    PickSetValidation {
        ready,
        submit_mode,
        problems,
    }
}

pub fn label_of(kind: PickKind) -> &'static str {
    kind.label()
}

fn kind_from_str(s: &str) -> Option<PickKind> {
    match s {
        "questionRegion" => Some(PickKind::QuestionRegion),
        "scoreInput" => Some(PickKind::ScoreInput),
        "submitButton" => Some(PickKind::SubmitButton),
        _ => None,
    }
}

/* ------------------------------------------- 跨进程上报的协议校验 */

/// 判断一个 JSON 值是否是合法的拾取上报。
///
/// 显式报出具体哪个字段不对，避免形状漂移导致静默丢弃。
pub fn parse_pick_report(input: &Value) -> Result<PickReport, String> {
    let Some(obj) = input.as_object() else {
        let ty = match input {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        return Err(format!("上报不是对象（收到 {ty}）"));
    };

    let kind_val = obj.get("kind").unwrap_or(&Value::Null);
    let kind = kind_val
        .as_str()
        .and_then(kind_from_str)
        .ok_or_else(|| format!("kind 非法或缺失（收到 {kind_val}）"))?;

    let read_finite = |key: &str| -> Result<f64, String> {
        let v = obj.get(key).unwrap_or(&Value::Null);
        match v.as_f64() {
            Some(n) if n.is_finite() => Ok(n),
            _ => Err(format!("{key} 不是有限数值（收到 {v}）")),
        }
    };

    let local_x = read_finite("localX")?;
    let local_y = read_finite("localY")?;
    let width = read_finite("width")?;
    let height = read_finite("height")?;

    let tag = obj
        .get("tag")
        .and_then(Value::as_str)
        .ok_or_else(|| "tag 缺失".to_string())?
        .to_string();

    // selector 允许为空字符串（坐标模式），但必须是字符串类型
    let selector = obj
        .get("selector")
        .and_then(Value::as_str)
        .ok_or_else(|| "selector 缺失或不是字符串".to_string())?
        .to_string();

    let text = obj
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let candidates = obj.get("candidates").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(|item| serde_json::from_value::<SelectorCandidateLite>(item.clone()).ok())
            .collect::<Vec<_>>()
    });

    let frame_id = obj
        .get("frameId")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n as i64);

    Ok(PickReport {
        kind,
        selector,
        local_x,
        local_y,
        width,
        height,
        tag,
        text,
        candidates,
        frame_id,
    })
}

/// 把上报来源的 `frame_id` 换算成 `frame_path`。
///
/// 查不到时**显式返回 `Err`**，绝不兜底成空路径 `[]`——兜底会把 iframe 内局部坐标
/// 当成顶层坐标使用，导致无声点错位置。
pub fn frame_path_from_frame_id(
    frame_id: Option<i64>,
    by_frame_id: &HashMap<String, Vec<i64>>,
) -> Result<Vec<i64>, String> {
    let Some(id) = frame_id else {
        return Err("上报里没有可用的 frameId，无法确定拾取来源。请重新拾取。".to_string());
    };
    let key = id.to_string();
    let Some(path) = by_frame_id.get(&key) else {
        return Err(format!(
            "在 frameTree 里找不到 frameId={id} 对应的 frame（树里共 {} 个）。\
             可能原因：① 页面刚跳转、frame 树已重建；② 上报的 frameId 与 CDP frame.id 不是同一编号体系。\
             请重新拾取；若持续出现请把这条日志反馈给开发者。",
            by_frame_id.len()
        ));
    };
    Ok(path.clone())
}

/// 推导拾取档案的存储 key（`origin + pathname`）。
///
/// 丢掉 query 与 hash，保留 origin 与 path。对于 `about:blank` / `blob:` / `data:`
/// 等 `origin == "null"` 的特殊 URL 与无法解析的串，退回原串避免彼此覆盖。
pub fn profile_key_for_url(url: &str) -> String {
    let trimmed = url.trim();
    match Url::parse(trimmed) {
        Ok(u) => {
            let origin = u.origin().ascii_serialization();
            if origin == "null" || origin.is_empty() {
                trimmed.to_string()
            } else {
                format!("{origin}{}", u.path())
            }
        }
        Err(_) => trimmed.to_string(),
    }
}

/* --------------------------------------------------- 失效检测 */

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PickProfile {
    #[serde(default)]
    pub picks: HashMap<PickKind, PickResult>,
    /// 拾取时的页面结构指纹
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub picked_at: i64,
}

/// 指纹变化时需要重新拾取的告警。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftReport {
    pub changed: bool,
    pub details: Vec<String>,
    pub action: String,
}

/// 对比当前页面与拾取时的结构指纹。
pub fn detect_drift(profile: &PickProfile, current_fingerprint: &str) -> DriftReport {
    if profile.fingerprint.is_empty() {
        return DriftReport {
            changed: false,
            details: vec!["拾取档案未记录结构指纹（旧版本数据）。".to_string()],
            action: "无法自动检测改版。建议重新拾取一次以启用检测。".to_string(),
        };
    }

    if profile.fingerprint == current_fingerprint {
        return DriftReport {
            changed: false,
            details: vec![],
            action: String::new(),
        };
    }

    let details = diff_fingerprint(&profile.fingerprint, current_fingerprint);
    DriftReport {
        changed: true,
        details,
        action: "页面结构与拾取时不一致（平台可能已改版）。已暂停自动运行并保留已完成进度；请重新拾取后再继续。"
            .to_string(),
    }
}

fn parse_fingerprint(s: &str) -> HashMap<&str, &str> {
    let mut m = HashMap::new();
    for part in s.split(';') {
        if part.is_empty() {
            continue;
        }
        if let Some(idx) = part.find(':') {
            m.insert(&part[..idx], &part[idx + 1..]);
        }
    }
    m
}

fn label_of_key(key: &str) -> &str {
    match key {
        "scoreInput" => "分数输入框",
        "submitButton" => "提交按钮",
        "questionRegion" => "题目区域",
        other => other,
    }
}

/// 逐项对比指纹字符串，指出具体哪一项变了。
pub fn diff_fingerprint(before: &str, after: &str) -> Vec<String> {
    let a = parse_fingerprint(before);
    let b = parse_fingerprint(after);
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    keys.extend(a.keys().copied());
    keys.extend(b.keys().copied());

    let mut out = Vec::new();
    for k in keys {
        let va = a.get(k).copied();
        let vb = b.get(k).copied();
        let label = label_of_key(k);
        match (va, vb) {
            (None, Some(_)) => out.push(format!("{label}：拾取时不存在的目标现在出现了")),
            (Some(_), None) => out.push(format!("{label}：目标已消失（选择器失效）")),
            (Some("MISSING"), _) => out.push(format!("{label}：拾取时即未命中")),
            (_, Some("MISSING")) => out.push(format!("{label}：现在无法命中（选择器失效）")),
            (Some(x), Some(y)) if x != y => out.push(format!("{label}：元素属性变化")),
            _ => {}
        }
    }

    if out.is_empty() {
        vec!["结构指纹变化，但未能定位到具体差异（可能是页面顺序变化）。".to_string()]
    } else {
        out
    }
}

/// 计算当前页面的结构指纹（复用 [`structure_fingerprint`]）。
pub fn fingerprint_of(
    selections: &HashMap<PickKind, Option<String>>,
    dom: Option<&dyn PageDom>,
) -> String {
    let mut normalized = BTreeMap::new();
    for (k, v) in selections {
        let key = match k {
            PickKind::QuestionRegion => "questionRegion",
            PickKind::ScoreInput => "scoreInput",
            PickKind::SubmitButton => "submitButton",
        };
        normalized.insert(key.to_string(), v.clone());
    }
    structure_fingerprint(&normalized, dom)
}

/* --------------------------------------------------------- 单元测试 */

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VP: (f64, f64) = (1280.0, 800.0);

    fn ctx(frame_path: Vec<i64>, frame_rects: Vec<Rect>) -> PickContext {
        PickContext {
            window_id: 1,
            frame_path,
            frame_rects,
            viewport: VP,
            cross_origin: false,
        }
    }

    fn raw(selector: &str, local_x: f64, local_y: f64, width: f64, height: f64) -> RawPagePick {
        RawPagePick {
            kind: PickKind::ScoreInput,
            selector: selector.to_string(),
            local_x,
            local_y,
            width,
            height,
            tag: "input".to_string(),
            text: String::new(),
            candidates: None,
            frame_id: None,
        }
    }

    fn mk_pick(kind: PickKind, mode: PickMode, top_x: f64, top_y: f64, selector: Option<&str>, w: f64, h: f64) -> PickResult {
        PickResult {
            kind,
            mode,
            top_x,
            top_y,
            local_x: top_x,
            local_y: top_y,
            frame_path: vec![],
            selector: selector.map(str::to_string),
            candidates: None,
            width: w,
            height: h,
            tag: Some("input".to_string()),
            in_iframe: false,
            picked_at: 1_700_000_000_000,
        }
    }

    #[test]
    fn build_pick_result_offsets_and_candidates() {
        let top = build_pick_result(&raw("#score", 100.0, 50.0, 120.0, 30.0), &ctx(vec![], vec![]));
        assert_eq!((top.top_x, top.top_y), (160.0, 65.0));
        assert!(!top.in_iframe);
        assert!(top.candidates.is_none());

        let one = build_pick_result(
            &raw("#score", 10.0, 20.0, 100.0, 40.0),
            &ctx(vec![0], vec![Rect::new(300.0, 150.0, 800.0, 600.0)]),
        );
        assert_eq!((one.top_x, one.top_y), (360.0, 190.0));
        assert!(one.in_iframe);
        assert_eq!(one.local_x, 10.0);

        let two = build_pick_result(
            &raw("#score", 5.0, 5.0, 60.0, 24.0),
            &ctx(
                vec![1, 0],
                vec![Rect::new(100.0, 50.0, 900.0, 700.0), Rect::new(20.0, 30.0, 400.0, 300.0)],
            ),
        );
        assert_eq!((two.top_x, two.top_y), (155.0, 97.0));
        assert_eq!(two.frame_path, vec![1, 0]);

        let mut with_cand = raw("", 0.0, 0.0, 10.0, 10.0);
        with_cand.candidates = Some(vec![
            SelectorCandidateLite { kind: "role".into(), selector: "role=button[name=\"提交\"]".into(), score: 100.0 },
            SelectorCandidateLite { kind: "css".into(), selector: ".btn".into(), score: 30.0 },
        ]);
        let r_cand = build_pick_result(&with_cand, &ctx(vec![], vec![]));
        assert_eq!(r_cand.selector.as_deref(), Some("role=button[name=\"提交\"]"));
        assert_eq!(r_cand.candidates.as_ref().map(Vec::len), Some(2));
        assert!(build_pick_result(&raw("", 0.0, 0.0, 10.0, 10.0), &ctx(vec![], vec![])).selector.is_none());
    }

    #[test]
    fn build_coordinate_pick_accumulates_offsets() {
        let r = build_coordinate_pick(
            PickKind::ScoreInput,
            200.0,
            300.0,
            &ctx(vec![0], vec![Rect::new(10.0, 20.0, 100.0, 100.0)]),
        );
        assert_eq!(r.mode, PickMode::Coordinate);
        assert_eq!((r.top_x, r.top_y), (210.0, 320.0));
        assert!(r.selector.is_none());
        assert_eq!((r.width, r.height), (0.0, 0.0));
    }

    #[test]
    fn validate_pick_checks_viewport_selector_and_size() {
        assert_eq!(
            validate_pick(&mk_pick(PickKind::ScoreInput, PickMode::Element, 100.0, 100.0, Some("#s"), 100.0, 20.0), VP).level,
            PickProblemLevel::Ok
        );
        let out = validate_pick(&mk_pick(PickKind::ScoreInput, PickMode::Element, 2000.0, 100.0, Some("#s"), 100.0, 20.0), VP);
        assert_eq!(out.level, PickProblemLevel::Error);
        assert_eq!(out.code, "OUT_OF_VIEWPORT");
        assert!(out.action.as_deref().unwrap_or("").contains("未派发"));

        assert_eq!(
            validate_pick(&mk_pick(PickKind::ScoreInput, PickMode::Element, -1.0, 100.0, Some("#s"), 100.0, 20.0), VP).code,
            "OUT_OF_VIEWPORT"
        );
        assert_eq!(
            validate_pick(&mk_pick(PickKind::ScoreInput, PickMode::Element, 100.0, 100.0, None, 100.0, 20.0), VP).code,
            "NO_SELECTOR"
        );
        assert_eq!(
            validate_pick(&mk_pick(PickKind::ScoreInput, PickMode::Element, 100.0, 100.0, Some("#s"), 0.0, 0.0), VP).code,
            "ZERO_SIZE"
        );
        assert_ne!(
            validate_pick(&mk_pick(PickKind::ScoreInput, PickMode::Coordinate, 100.0, 100.0, None, 0.0, 0.0), VP).code,
            "NO_SELECTOR"
        );
    }

    #[test]
    fn validate_pick_set_handles_optional_submit_and_errors() {
        let mut only_q = HashMap::new();
        only_q.insert(PickKind::QuestionRegion, mk_pick(PickKind::QuestionRegion, PickMode::Element, 100.0, 100.0, Some("#q"), 100.0, 50.0));
        let r1 = validate_pick_set(&only_q, VP);
        assert!(!r1.ready);
        assert!(r1.problems.iter().any(|p| p.kind == PickKind::ScoreInput && p.code == "PICK_MISSING"));

        let mut only_score = HashMap::new();
        only_score.insert(PickKind::ScoreInput, mk_pick(PickKind::ScoreInput, PickMode::Element, 100.0, 100.0, Some("#s"), 100.0, 20.0));
        let r2 = validate_pick_set(&only_score, VP);
        assert!(r2.ready);
        assert_eq!(r2.submit_mode, SubmitMode::Platform);
        assert!(r2.problems.iter().any(|p| p.code == "SUBMIT_BY_PLATFORM" && p.level == PickProblemLevel::Info));

        let mut both = only_score.clone();
        both.insert(PickKind::SubmitButton, mk_pick(PickKind::SubmitButton, PickMode::Element, 200.0, 200.0, Some("#b"), 80.0, 30.0));
        let r3 = validate_pick_set(&both, VP);
        assert!(r3.ready);
        assert_eq!(r3.submit_mode, SubmitMode::Software);

        let mut bad_submit = only_score;
        bad_submit.insert(PickKind::SubmitButton, mk_pick(PickKind::SubmitButton, PickMode::Element, 5000.0, 200.0, Some("#b"), 80.0, 30.0));
        let r4 = validate_pick_set(&bad_submit, VP);
        assert!(!r4.ready);
        assert_eq!(r4.submit_mode, SubmitMode::Platform);
    }

    #[test]
    fn profile_key_strips_query_hash_and_guards_opaque_origins() {
        let a = profile_key_for_url("https://p.example/grade?taskId=1&_t=111#q3");
        let b = profile_key_for_url("https://p.example/grade?taskId=2&_t=999#q7");
        assert_eq!(a, b);
        assert_eq!(a, "https://p.example/grade");
        assert_ne!(
            profile_key_for_url("https://p.example/grade/taskA"),
            profile_key_for_url("https://p.example/grade/taskB")
        );
        assert_ne!(
            profile_key_for_url("http://p.example/x"),
            profile_key_for_url("https://p.example/x")
        );
        assert_ne!(
            profile_key_for_url("https://p.example:8443/x"),
            profile_key_for_url("https://p.example/x")
        );
        assert_eq!(profile_key_for_url("https://p.example"), "https://p.example/");

        let blank = profile_key_for_url("about:blank");
        let bad = profile_key_for_url("not a url at all");
        let blob = profile_key_for_url("blob:https://p.example/abc");
        assert_eq!(blank, "about:blank");
        assert_ne!(blank, bad);
        assert_ne!(blank, blob);
        for k in [&blank, &bad, &blob] {
            assert!(!k.starts_with("null"));
        }
    }

    #[test]
    fn parse_pick_report_and_frame_path_strict() {
        let valid = json!({
            "kind": "scoreInput",
            "selector": "#score",
            "localX": 10,
            "localY": 20,
            "width": 100,
            "height": 30,
            "tag": "input",
            "text": "得分",
            "frameId": 7
        });
        let report = parse_pick_report(&valid).expect("应解析成功");
        assert_eq!(report.kind, PickKind::ScoreInput);
        assert_eq!(report.frame_id, Some(7));

        assert!(parse_pick_report(&json!(null)).unwrap_err().contains("null"));
        assert!(parse_pick_report(&json!({"kind": "nope"})).unwrap_err().contains("kind"));
        assert!(parse_pick_report(&json!({"kind": "scoreInput", "localX": "x"})).unwrap_err().contains("localX"));
        assert!(parse_pick_report(&json!({"kind": "scoreInput", "localX": 1, "localY": 2, "width": 3, "height": 4})).unwrap_err().contains("tag"));

        let mut map = HashMap::new();
        map.insert("7".to_string(), vec![0, 2]);
        assert_eq!(frame_path_from_frame_id(Some(7), &map).unwrap(), vec![0, 2]);
        assert!(frame_path_from_frame_id(None, &map).is_err());
        assert!(frame_path_from_frame_id(Some(99), &map).unwrap_err().contains("frameId=99"));
    }

    #[test]
    fn detect_drift_and_diff_fingerprint() {
        let p = |fp: &str| PickProfile {
            picks: HashMap::new(),
            fingerprint: fp.to_string(),
            url: "https://platform/grade".to_string(),
            picked_at: 0,
        };

        let same = detect_drift(&p("scoreInput:input|x=1"), "scoreInput:input|x=1");
        assert!(!same.changed);
        assert!(same.details.is_empty());

        let old = detect_drift(&p(""), "anything");
        assert!(!old.changed);
        assert!(old.action.contains("重新拾取"));

        let missing = detect_drift(
            &p("scoreInput:input|id=s;submitButton:button|id=b"),
            "scoreInput:input|id=s;submitButton:MISSING",
        );
        assert!(missing.changed);
        let joined = missing.details.join("");
        assert!(joined.contains("无法命中"));
        assert!(joined.contains("提交按钮"));

        assert_eq!(diff_fingerprint("a:1;b:2", "a:1"), vec!["b：目标已消失（选择器失效）"]);
        assert_eq!(diff_fingerprint("a:1", "a:1;b:2"), vec!["b：拾取时不存在的目标现在出现了"]);
        assert!(diff_fingerprint("scoreInput:input|type=number", "scoreInput:input|type=text").join("").contains("属性变化"));
        assert!(diff_fingerprint("a:MISSING", "a:MISSING").join("").contains("拾取时即未命中"));
        assert!(diff_fingerprint("scoreInput:1", "").join("").contains("分数输入框"));
    }
}
