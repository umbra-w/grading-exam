//! 平台适配包契约、工具与注册表（只读纯逻辑，对齐旧 `src/shared/adapters/`）。
//!
//! 覆盖：
//! - `types.ts`：`ScoreUnit`、`PaperSnapshot`、`SubmitCheck`、`PlatformAdapter` trait、
//!   `stable_image_key`、`snapshot_of`、`max_score_from_onkeydown`、`parse_score`、`is_visible`
//! - `qitian.ts`：七天网络 `/Review` 批改页适配（`QITIAN_SELECTORS`）
//! - `qitian-review.ts`：七天网络 `/record` 回评页只读适配（`QITIAN_REVIEW_SELECTORS`）
//! - `index.ts`：`list_adapters`、`resolve_adapter`（无兜底、多包命中显式报错）
//!
//! 诚实边界：
//! - 选择器来自旧版 2026-12-06 勘测记录，平台可能已改版；真实网页探测与端到端
//!   填分/提交尚未在真机 Chrome/Edge + 平台账号上验证。
//! - 声明式适配包 `declarative.ts` 与 `adapter-bridge.ts` 留待后续切片按需移植。

use crate::core::selector::{ElRef, PageDom};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::OnceLock;
use url::Url;

/* ------------------------------------------------------------------ 契约 */

/// 一个可写入的评分单元（输入框、给分按钮、contenteditable 都归一成这个）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreUnit {
    /// 稳定标识：DOM id 优先；没有 id 时用生成的位置键（如 `tbs:2`）
    pub id: String,
    /// 人读标签，取不到时为空串
    pub label: String,
    /// 平台标称满分；读不到给 `None`（不猜）
    pub max_score: Option<f64>,
}

/// 当前页面上的一份答卷（图片集合 + 稳定身份）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperSnapshot {
    /// 去签名后的图片键，顺序保留
    pub image_keys: Vec<String>,
    /// 对 `image_keys` 排序去重后的 JSON，用于"同一份卷"比较
    pub identity: String,
}

/// 提交前的只读校验结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitCheck {
    pub ok: bool,
    /// 不通过的具体原因，逐条可读
    pub reasons: Vec<String>,
    /// 各评分单元的当前值；空串/非法值记为 `None`
    pub values: Vec<Option<f64>>,
}

/// 平台适配包只读契约。
pub trait PlatformAdapter: Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    /// 只有命中才算这个平台；近似域名必须为 `false`（防串台）
    fn matches(&self, url: &Url) -> bool;
    /// 批改页特征是否齐备
    fn detect(&self, dom: &dyn PageDom) -> bool;
    /// 题目级唯一键（同一题换学生不变），取不到返回 `None`
    fn read_task_key(&self, url: &Url, dom: &dyn PageDom) -> Option<String>;
    /// 当前答卷快照；页面还没加载完返回 `None`
    fn read_paper(&self, dom: &dyn PageDom) -> Option<PaperSnapshot>;
    /// 当前可写入的评分单元
    fn read_score_units(&self, dom: &dyn PageDom) -> Vec<ScoreUnit>;
    /// 提交前只读校验
    fn check_submit(&self, dom: &dyn PageDom, expected: &PaperSnapshot) -> SubmitCheck;
}

/* ------------------------------------------------------------------ 工具 */

/// 图片稳定键：去掉会抖动的签名/缓存参数，保留 `x-oss-process` 中的非签名裁切/变换指令。
pub fn stable_image_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = Url::parse(trimmed).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }

    static OSS_OP_RE: OnceLock<Regex> = OnceLock::new();
    let op_re = OSS_OP_RE.get_or_init(|| {
        Regex::new(r"(?i)^(image/)?(auto-orient|crop|resize|rotate|quality|format)(,|$)")
            .expect("valid oss op regex")
    });

    let mut kept_ops = Vec::new();
    for (k, v) in url.query_pairs() {
        if k == "x-oss-process" {
            for part in v.split('/').map(str::trim) {
                if op_re.is_match(part) {
                    kept_ops.push(part.to_string());
                }
            }
            break;
        }
    }

    let origin = url.origin().ascii_serialization();
    if origin == "null" || origin.is_empty() {
        return None;
    }
    if kept_ops.is_empty() {
        Some(format!("{origin}{}", url.path()))
    } else {
        let val = kept_ops.join("/");
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        ser.append_pair("x-oss-process", &val);
        Some(format!("{origin}{}?{}", url.path(), ser.finish()))
    }
}

/// 从图片键列表生成快照；一张都没有返回 `None`（区分"未加载"与"空列表"）。
pub fn snapshot_of<S: AsRef<str>>(image_keys: &[Option<S>]) -> Option<PaperSnapshot> {
    let keys: Vec<String> = image_keys
        .iter()
        .filter_map(|opt| opt.as_ref().map(|s| s.as_ref()))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if keys.is_empty() {
        return None;
    }
    let unique_sorted: Vec<&str> = keys
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let identity = serde_json::to_string(&unique_sorted).unwrap_or_default();
    Some(PaperSnapshot {
        image_keys: keys,
        identity,
    })
}

/// 解析 `inputByKey(event, i, n, max)` 里的满分；不执行页面代码，只读属性文本。
pub fn max_score_from_onkeydown(handler: Option<&str>) -> Option<f64> {
    let h = handler?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"\binputByKey\s*\(\s*event\s*,\s*\d+\s*,\s*\d+\s*,\s*(\d+(?:\.\d+)?)\s*\)")
            .expect("valid inputByKey regex")
    });
    let caps = re.captures(h)?;
    let n: f64 = caps.get(1)?.as_str().parse().ok()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

/// 分数文本 → 数字；只接受纯数值（`"8/10"`、`"6分"`、空串一律 `None`，不猜）。
pub fn parse_score(raw: &str) -> Option<f64> {
    let s = raw.trim();
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^\d+(?:\.\d+)?$").expect("valid score regex"));
    if !re.is_match(s) {
        return None;
    }
    let n: f64 = s.parse().ok()?;
    n.is_finite().then_some(n)
}

/// 可见性判定：rect 非零且 `display != none`、`visibility != hidden/collapse`。
pub fn is_visible(dom: &dyn PageDom, el: ElRef) -> bool {
    let rect = dom.bounding_rect(el);
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return false;
    }
    let st = dom.computed_style(el);
    st.display != "none" && st.visibility != "hidden" && st.visibility != "collapse"
}

fn query_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn query_all_ok(dom: &dyn PageDom, selector: &str) -> Vec<ElRef> {
    dom.query_all(selector).unwrap_or_default()
}

/* ----------------------------------------------------------- 七天网络批改页 */

pub struct QitianSelectors {
    pub answer_image: &'static str,
    pub score_area: &'static str,
    pub score_input: &'static str,
    pub submit: &'static str,
    pub review_image: &'static str,
    pub review_pager: &'static str,
}

pub const QITIAN_SELECTORS: QitianSelectors = QitianSelectors {
    answer_image: "#paperImage .reviewimg img",
    score_area: "#dutailBot",
    score_input: r#"#dutailBot input[id^="tbs"]"#,
    submit: "#subfen",
    review_image: "img.papimg",
    review_pager: "input.pageNum",
};

fn is_legacy_qitian_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    h.ends_with("7net.cc") || h.ends_with("qt7.cn") || h.ends_with("qt7.net")
}

pub struct QitianAdapter;

impl PlatformAdapter for QitianAdapter {
    fn id(&self) -> &'static str {
        "qitian"
    }

    fn name(&self) -> &'static str {
        "七天网络"
    }

    fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        if !is_legacy_qitian_host(host) {
            return false;
        }
        // 新版 yj5 DOM 不同，不误命中
        if host.to_ascii_lowercase().starts_with("yj5.") {
            return false;
        }
        // /record 归 qitian-review，避免多包命中冲突
        url.path() == "/Review"
    }

    fn detect(&self, dom: &dyn PageDom) -> bool {
        let has_image = !query_all_ok(dom, QITIAN_SELECTORS.answer_image).is_empty();
        let has_input = !query_all_ok(dom, QITIAN_SELECTORS.score_input).is_empty();
        let has_submit = !query_all_ok(dom, QITIAN_SELECTORS.submit).is_empty();
        has_image && has_input && has_submit
    }

    fn read_task_key(&self, url: &Url, _dom: &dyn PageDom) -> Option<String> {
        let km = query_param(url, "km").filter(|s| !s.is_empty())?;
        let th = query_param(url, "th").filter(|s| !s.is_empty())?;
        let yj_type = query_param(url, "yjType")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "yj".to_string());
        Some(format!("qitian|{yj_type}|{km}|{th}"))
    }

    fn read_paper(&self, dom: &dyn PageDom) -> Option<PaperSnapshot> {
        let keys: Vec<Option<String>> = query_all_ok(dom, QITIAN_SELECTORS.answer_image)
            .into_iter()
            .filter(|el| is_visible(dom, *el))
            .map(|el| {
                let src = dom.attr(el, "src").unwrap_or_default();
                stable_image_key(&src)
            })
            .collect();
        snapshot_of(&keys)
    }

    fn read_score_units(&self, dom: &dyn PageDom) -> Vec<ScoreUnit> {
        let mut units = Vec::new();
        for el in query_all_ok(dom, QITIAN_SELECTORS.score_input) {
            if dom.attr(el, "type").as_deref() == Some("hidden") || !is_visible(dom, el) {
                continue;
            }
            let id = dom
                .attr(el, "id")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("tbs:{}", units.len() + 1));
            let max_score = max_score_from_onkeydown(dom.attr(el, "onkeydown").as_deref());
            units.push(ScoreUnit {
                id,
                label: String::new(),
                max_score,
            });
        }
        units
    }

    fn check_submit(&self, dom: &dyn PageDom, expected: &PaperSnapshot) -> SubmitCheck {
        let mut reasons = Vec::new();
        match self.read_paper(dom) {
            None => reasons.push("页面上没有可见的答题图（可能还在加载，或已换卷）".to_string()),
            Some(paper) if paper.identity != expected.identity => {
                reasons.push("答题图已变化：当前页不是评分时的那份卷".to_string());
            }
            _ => {}
        }

        let units = self.read_score_units(dom);
        if units.is_empty() {
            reasons.push("没有找到任何分数输入框".to_string());
        }

        let mut values = Vec::with_capacity(units.len());
        for unit in &units {
            let raw = dom
                .element_by_id(&unit.id)
                .map(|el| dom.input_value(el))
                .unwrap_or_default();
            let value = parse_score(&raw);
            values.push(value);
            let name = if unit.label.is_empty() {
                unit.id.as_str()
            } else {
                unit.label.as_str()
            };
            match value {
                None => reasons.push(format!("{name} 的分数为空或不是纯数值（读到「{raw}」）")),
                Some(v) => {
                    if v < 0.0 {
                        reasons.push(format!("{name} 的分数为负（{v}）"));
                    }
                    if let Some(max) = unit.max_score {
                        if v > max {
                            reasons.push(format!("{name} 的分数 {v} 超过满分 {max}"));
                        }
                    }
                }
            }
        }

        match dom.query_first(QITIAN_SELECTORS.submit).ok().flatten() {
            None => reasons.push("找不到提交按钮 #subfen".to_string()),
            Some(el) if dom.is_disabled(el) => reasons.push("提交按钮处于禁用状态".to_string()),
            _ => {}
        }

        SubmitCheck {
            ok: reasons.is_empty(),
            reasons,
            values,
        }
    }
}

/* ----------------------------------------------------------- 七天网络回评页 */

pub struct QitianReviewSelectors {
    pub answer_image: &'static str,
    pub score_input: &'static str,
    pub submit: &'static str,
}

pub const QITIAN_REVIEW_SELECTORS: QitianReviewSelectors = QitianReviewSelectors {
    answer_image: "#paperimag img",
    score_input: "#txtDFen, #txtGFen",
    submit: "",
};

pub struct QitianReviewAdapter;

impl PlatformAdapter for QitianReviewAdapter {
    fn id(&self) -> &'static str {
        "qitian-review"
    }

    fn name(&self) -> &'static str {
        "七天网络（回评只读）"
    }

    fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
            return false;
        };
        (host == "yj.7net.cc" || host == "yj5.7net.cc") && url.path() == "/record"
    }

    fn detect(&self, dom: &dyn PageDom) -> bool {
        let has_image = !query_all_ok(dom, QITIAN_REVIEW_SELECTORS.answer_image).is_empty();
        let has_score = !query_all_ok(dom, QITIAN_REVIEW_SELECTORS.score_input).is_empty();
        has_image && has_score
    }

    fn read_task_key(&self, url: &Url, _dom: &dyn PageDom) -> Option<String> {
        let km = query_param(url, "km").filter(|s| !s.is_empty())?;
        let th = query_param(url, "th").filter(|s| !s.is_empty())?;
        let yj_type = query_param(url, "yjType")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "yj".to_string());
        Some(format!("qitian-review|{yj_type}|{km}|{th}"))
    }

    fn read_paper(&self, dom: &dyn PageDom) -> Option<PaperSnapshot> {
        let keys: Vec<Option<String>> = query_all_ok(dom, QITIAN_REVIEW_SELECTORS.answer_image)
            .into_iter()
            .filter(|el| is_visible(dom, *el))
            .map(|el| {
                let src = dom.attr(el, "src").unwrap_or_default();
                stable_image_key(&src)
            })
            .collect();
        snapshot_of(&keys)
    }

    fn read_score_units(&self, dom: &dyn PageDom) -> Vec<ScoreUnit> {
        let mut units = Vec::new();
        for el in query_all_ok(dom, QITIAN_REVIEW_SELECTORS.score_input) {
            if dom.attr(el, "type").as_deref() == Some("hidden") || !is_visible(dom, el) {
                continue;
            }
            let id = dom
                .attr(el, "id")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("score:{}", units.len() + 1));
            let label = match id.as_str() {
                "txtDFen" => "评阅得分".to_string(),
                "txtGFen" => "给分".to_string(),
                other => other.to_string(),
            };
            let max_score = max_score_from_onkeydown(dom.attr(el, "onkeydown").as_deref());
            units.push(ScoreUnit {
                id,
                label,
                max_score,
            });
        }
        units
    }

    fn check_submit(&self, dom: &dyn PageDom, expected: &PaperSnapshot) -> SubmitCheck {
        let paper = self.read_paper(dom);
        let units = self.read_score_units(dom);
        let values = units
            .iter()
            .map(|u| {
                dom.element_by_id(&u.id)
                    .and_then(|el| parse_score(&dom.input_value(el)))
            })
            .collect();
        let mut reasons = vec!["回评页是只读查看，不支持提交（要提交请到待阅卷的批改页）".to_string()];
        match paper {
            None => reasons.push("读不到答题图".to_string()),
            Some(p) if p.identity != expected.identity => {
                reasons.push("答题图已变化：当前页不是评分时的那份卷".to_string());
            }
            _ => {}
        }
        SubmitCheck {
            ok: false,
            reasons,
            values,
        }
    }
}

/* ------------------------------------------------------- 七天网络 5.0（yj5） */

/// 2026-12-25 在 `yj5.7net.cc/#/marking`（已评阅记录回看视图，只读探测）确认的选择器。
/// ⚠ 待阅卷态的真实填分与提交尚未验证。
pub struct Qitian5Selectors {
    pub answer_canvas: &'static str,
    pub score_input: &'static str,
    pub submit: &'static str,
    pub question_id_badge: &'static str,
}

pub const QITIAN5_SELECTORS: Qitian5Selectors = Qitian5Selectors {
    answer_canvas: "#ModuleMarkingID canvas.lower-canvas",
    score_input: r#".scoreTitlesContainer input[id^="inputScoreRef_"]"#,
    submit: "div.scoreSaveContainer > button.saveScoreBtn",
    question_id_badge: "div.id-container",
};

fn hash_query_param(url: &Url, name: &str) -> Option<String> {
    let frag = url.fragment()?;
    let q = frag.split_once('?')?.1;
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

pub struct Qitian5Adapter;

impl PlatformAdapter for Qitian5Adapter {
    fn id(&self) -> &'static str {
        "qitian5"
    }

    fn name(&self) -> &'static str {
        "七天网络 5.0"
    }

    fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
            return false;
        };
        if host != "yj5.7net.cc" {
            return false;
        }
        url.fragment()
            .is_some_and(|f| f.starts_with("/marking"))
    }

    fn detect(&self, dom: &dyn PageDom) -> bool {
        let has_canvas = !query_all_ok(dom, QITIAN5_SELECTORS.answer_canvas).is_empty();
        let has_input = !query_all_ok(dom, QITIAN5_SELECTORS.score_input).is_empty();
        let has_submit = !query_all_ok(dom, QITIAN5_SELECTORS.submit).is_empty();
        has_canvas && has_input && has_submit
    }

    fn read_task_key(&self, url: &Url, _dom: &dyn PageDom) -> Option<String> {
        let exam_guid = hash_query_param(url, "examGuid").filter(|s| !s.is_empty())?;
        let tz = hash_query_param(url, "tz").filter(|s| !s.is_empty())?;
        let km = hash_query_param(url, "km").unwrap_or_default();
        Some(format!("qitian5|{exam_guid}|{km}|{tz}"))
    }

    fn read_paper(&self, dom: &dyn PageDom) -> Option<PaperSnapshot> {
        // 5.0 用 Fabric.js canvas 绘制题图，DOM 中无 img src；用试题 ID 徽章作为身份占位，
        // 真正的卷面内容锁应以截图指纹为准（submit_guard 闸门 1）。
        let badge = dom
            .query_first(QITIAN5_SELECTORS.question_id_badge)
            .ok()
            .flatten()
            .map(|el| dom.text_content(el).trim().to_string())
            .filter(|s| !s.is_empty())?;
        snapshot_of(&[Some(format!("qitian5:{badge}"))])
    }

    fn read_score_units(&self, dom: &dyn PageDom) -> Vec<ScoreUnit> {
        let mut units = Vec::new();
        for el in query_all_ok(dom, QITIAN5_SELECTORS.score_input) {
            if !is_visible(dom, el) {
                continue;
            }
            let id = dom
                .attr(el, "id")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("inputScoreRef:{}", units.len() + 1));
            units.push(ScoreUnit {
                id,
                label: String::new(),
                max_score: None,
            });
        }
        units
    }

    fn check_submit(&self, dom: &dyn PageDom, expected: &PaperSnapshot) -> SubmitCheck {
        let mut reasons = Vec::new();
        match self.read_paper(dom) {
            None => reasons.push("读不到试题 ID 徽章（div.id-container）".to_string()),
            Some(paper) if paper.identity != expected.identity => {
                reasons.push("试题 ID 已变化：当前页不是评分时的那份卷".to_string());
            }
            _ => {}
        }
        let units = self.read_score_units(dom);
        if units.is_empty() {
            reasons.push("没有找到任何分数输入框".to_string());
        }
        let mut values = Vec::with_capacity(units.len());
        for unit in &units {
            let raw = dom
                .element_by_id(&unit.id)
                .map(|el| dom.input_value(el))
                .unwrap_or_default();
            let value = parse_score(&raw);
            values.push(value);
            if value.is_none() {
                reasons.push(format!("{} 的分数为空或不是纯数值（读到「{raw}」）", unit.id));
            }
        }
        match dom.query_first(QITIAN5_SELECTORS.submit).ok().flatten() {
            None => reasons.push("找不到提交按钮 button.saveScoreBtn".to_string()),
            Some(el) if dom.is_disabled(el) => reasons.push("提交按钮处于禁用状态".to_string()),
            _ => {}
        }
        SubmitCheck {
            ok: reasons.is_empty(),
            reasons,
            values,
        }
    }
}

/* ---------------------------------------------------------------- 注册表 */

pub static QITIAN_ADAPTER: QitianAdapter = QitianAdapter;
pub static QITIAN_REVIEW_ADAPTER: QitianReviewAdapter = QitianReviewAdapter;
pub static QITIAN5_ADAPTER: Qitian5Adapter = Qitian5Adapter;

static ADAPTERS: [&'static dyn PlatformAdapter; 3] =
    [&QITIAN5_ADAPTER, &QITIAN_REVIEW_ADAPTER, &QITIAN_ADAPTER];

pub fn list_adapters() -> &'static [&'static dyn PlatformAdapter] {
    &ADAPTERS
}

/// URL → 唯一适配包。没有命中时返回 `Ok(None)`（绝不兜底到最后一个包）；
/// 多包同时命中时返回 `Err`（暴露域名划分漏洞）。
pub fn resolve_adapter(url: &Url) -> Result<Option<&'static dyn PlatformAdapter>, String> {
    let hits: Vec<&'static dyn PlatformAdapter> =
        ADAPTERS.iter().copied().filter(|a| a.matches(url)).collect();
    if hits.len() > 1 {
        let ids = hits.iter().map(|a| a.id()).collect::<Vec<_>>().join(", ");
        return Err(format!(
            "多个适配包同时命中 {}：{ids}（域名划分冲突）",
            url.as_str()
        ));
    }
    Ok(hits.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_image_key_strips_signature_and_keeps_crop() {
        let a = "https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/abc.jpg?x-oss-process=image/auto-orient,0/crop,x_1205,y_383,w_909,h_368&OSSAccessKeyId=K1&Expires=111&Signature=aaa";
        let b = "https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/abc.jpg?x-oss-process=image/auto-orient,0/crop,x_1205,y_383,w_909,h_368&OSSAccessKeyId=K1&Expires=222&Signature=bbb";
        let c = "https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/abc.jpg?x-oss-process=image/crop,x_1,y_2,w_3,h_4&Signature=ccc";
        assert_eq!(stable_image_key(a), stable_image_key(b));
        assert_ne!(stable_image_key(a), stable_image_key(c));
        assert!(stable_image_key("javascript:alert(1)").is_none());
        assert!(stable_image_key("").is_none());
    }

    #[test]
    fn snapshot_score_and_max_helpers() {
        assert!(snapshot_of::<String>(&[]).is_none());
        let s1 = snapshot_of(&[Some("b"), Some("a"), Some("a")]).unwrap();
        let s2 = snapshot_of(&[Some("a"), Some("b")]).unwrap();
        assert_eq!(s1.identity, s2.identity);
        assert_eq!(s1.identity, r#"["a","b"]"#);

        assert_eq!(max_score_from_onkeydown(Some("inputByKey(event,0,1,12)")), Some(12.0));
        assert_eq!(max_score_from_onkeydown(Some("inputByKey(event,0,1,7.5)")), Some(7.5));
        assert_eq!(max_score_from_onkeydown(Some("other()")), None);
        assert_eq!(max_score_from_onkeydown(None), None);

        assert_eq!(parse_score("8.5"), Some(8.5));
        assert_eq!(parse_score(" 12 "), Some(12.0));
        assert_eq!(parse_score("8/10"), None);
        assert_eq!(parse_score("6分"), None);
        assert_eq!(parse_score(""), None);
    }

    #[test]
    fn resolve_adapter_is_mutually_exclusive_and_never_falls_back() {
        let review = Url::parse("https://yj.7net.cc/Review?km=%E7%94%9F%E7%89%A9&th=20").unwrap();
        let record = Url::parse("https://yj.7net.cc/record?km=%E7%94%9F%E7%89%A9&th=20").unwrap();
        let yj5_review = Url::parse("https://yj5.7net.cc/Review").unwrap();
        let yj5_record = Url::parse("https://yj5.7net.cc/record").unwrap();
        let yj5_marking = Url::parse("https://yj5.7net.cc/#/marking?examGuid=abc&km=%E7%94%9F%E7%89%A9&tz=137").unwrap();
        let unknown = Url::parse("https://example.com/Review").unwrap();

        assert_eq!(resolve_adapter(&review).unwrap().unwrap().id(), "qitian");
        assert_eq!(resolve_adapter(&record).unwrap().unwrap().id(), "qitian-review");
        assert!(resolve_adapter(&yj5_review).unwrap().is_none());
        assert_eq!(resolve_adapter(&yj5_record).unwrap().unwrap().id(), "qitian-review");
        assert_eq!(resolve_adapter(&yj5_marking).unwrap().unwrap().id(), "qitian5");
        assert_eq!(
            QITIAN5_ADAPTER.read_task_key(&yj5_marking, &DummyDom).as_deref(),
            Some("qitian5|abc|生物|137")
        );
        assert!(resolve_adapter(&unknown).unwrap().is_none());
    }

    struct DummyDom;
    impl PageDom for DummyDom {
        fn query_all(&self, _: &str) -> Result<Vec<ElRef>, crate::core::selector::SelectorError> { Ok(vec![]) }
        fn matches(&self, _: ElRef, _: &str) -> Result<bool, crate::core::selector::SelectorError> { Ok(false) }
        fn tag_name(&self, _: ElRef) -> String { String::new() }
        fn attr(&self, _: ElRef, _: &str) -> Option<String> { None }
        fn text_content(&self, _: ElRef) -> String { String::new() }
        fn parent(&self, _: ElRef) -> Option<ElRef> { None }
        fn children(&self, _: ElRef) -> Vec<ElRef> { vec![] }
        fn element_by_id(&self, _: &str) -> Option<ElRef> { None }
        fn bounding_rect(&self, _: ElRef) -> crate::core::selector::BoundingRect { crate::core::selector::BoundingRect { width: 0.0, height: 0.0 } }
        fn computed_style(&self, _: ElRef) -> crate::core::selector::ComputedStyle { crate::core::selector::ComputedStyle { display: String::new(), visibility: String::new() } }
        fn input_value(&self, _: ElRef) -> String { String::new() }
        fn is_disabled(&self, _: ElRef) -> bool { false }
        fn title(&self) -> String { String::new() }
    }
}
