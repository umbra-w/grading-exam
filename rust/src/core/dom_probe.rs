//! 页面探测（DOM probe）—— 生成只读脚本并解析页面回传的精简 JSON。
//!
//! 移植自 Electron 版 `src/main/page/dom-probe.ts`，直接复用 `core::adapters`
//! 中的选择器真源与 `stable_image_key` / `snapshot_of` / `max_score_from_onkeydown`。
//!
//! 安全约束：
//! - 生成的注入脚本**严格只读**（不含 `click(`、`insertText`、`.value =`、`dispatchEvent`、`focus(`）
//! - 每个候选选择器都包在 `try/catch` 内，避免平台改版引发语法错直接炸掉整段脚本
//!
//! 2026-12-26：Edge 实测七天回评页与 5.0 评阅记录。仅做页面识别，未写入评分。

use crate::core::adapters::{
    max_score_from_onkeydown, snapshot_of, stable_image_key, PaperSnapshot, ScoreUnit,
    PlatformAdapter, Qitian5Adapter, QITIAN5_SELECTORS, QITIAN_REVIEW_SELECTORS, QITIAN_SELECTORS,
};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeSelectors {
    pub image: Vec<&'static str>,
    pub score_input: Vec<&'static str>,
    pub submit: Vec<&'static str>,
    pub max_score_attr: Option<&'static str>,
}

/// 平台标识 → 只读探测选择器；未知平台返回 `None`（不猜）。
pub fn selectors_of(adapter_id: &str) -> Option<ProbeSelectors> {
    match adapter_id {
        "qitian" => Some(ProbeSelectors {
            image: vec![QITIAN_SELECTORS.answer_image],
            score_input: vec![QITIAN_SELECTORS.score_input],
            submit: vec![QITIAN_SELECTORS.submit],
            max_score_attr: Some("onkeydown"),
        }),
        "qitian-review" => Some(ProbeSelectors {
            image: vec![QITIAN_REVIEW_SELECTORS.answer_image],
            score_input: vec![QITIAN_REVIEW_SELECTORS.score_input],
            submit: vec![],
            max_score_attr: Some("onkeydown"),
        }),
        "qitian5" => Some(ProbeSelectors {
            image: vec![QITIAN5_SELECTORS.answer_canvas],
            score_input: vec![QITIAN5_SELECTORS.score_input],
            submit: vec![QITIAN5_SELECTORS.submit],
            max_score_attr: None,
        }),
        _ => None,
    }
}

/// 生成只读注入脚本。每个候选选择器独立 `try/catch`。
pub fn build_probe_script(selectors: &ProbeSelectors) -> String {
    let sel_json = serde_json::json!({
        "image": selectors.image,
        "badge": (selectors.image == [QITIAN5_SELECTORS.answer_canvas]).then_some(QITIAN5_SELECTORS.question_id_badge),
        "scoreInput": selectors.score_input,
        "submit": selectors.submit,
        "maxAttr": selectors.max_score_attr.unwrap_or(""),
    })
    .to_string();

    format!(
        r#"(() => {{
  const S = {sel_json};
  const q = (list) => {{
    const out = [];
    for (const s of list) {{ try {{ out.push(...document.querySelectorAll(s)); }} catch (e) {{}} }}
    return out;
  }};
  const visible = (el) => {{
    const r = el.getBoundingClientRect();
    if (!r || r.width <= 0 || r.height <= 0) return false;
    const st = getComputedStyle(el);
    return st.display !== 'none' && st.visibility !== 'hidden';
  }};
  const images = q(S.image).filter(visible);
  const badge = S.badge && images.some(el => el.tagName === 'CANVAS' && el.width && el.height)
    ? q([S.badge]).find(visible)?.textContent?.trim() : undefined;
  const units = q(S.scoreInput)
    .filter((el) => el.type !== 'hidden' && visible(el))
    .map((el) => ({{
      id: el.id || '',
      maxAttr: S.maxAttr ? (el.getAttribute(S.maxAttr) || '') : '',
    }}));
  return JSON.stringify({{
    url: location.href,
    images: images.map((el) => ({{ src: el.currentSrc || el.src || el.getAttribute('href') || '' }})),
    canvasBadge: badge,
    units,
    hasSubmit: q(S.submit).length > 0,
  }});
}})()"#
    )
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeImageRaw {
    #[serde(default)]
    pub src: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeUnitRaw {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub max_attr: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub images: Vec<ProbeImageRaw>,
    #[serde(default)]
    pub canvas_badge: Option<String>,
    #[serde(default)]
    pub units: Vec<ProbeUnitRaw>,
    #[serde(default)]
    pub has_submit: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedProbe {
    pub detected: bool,
    pub paper: Option<PaperSnapshot>,
    pub units: Vec<ScoreUnit>,
    pub problems: Vec<String>,
    pub page_url: String,
}

/// 解析页面回传的 JSON。
///
/// - 批改页默认要求三特征（图 + 分数框 + 提交按钮）；回评页等只读页传 `require_submit = false`。
/// - 图片键自动去签名；满分读不到给 `None`（不猜）。
pub fn parse_probe_result(
    raw: &str,
    expected_url_host: Option<&str>,
    require_submit: bool,
) -> ParsedProbe {
    let data: ProbeResult = match serde_json::from_str(raw) {
        Ok(d) => d,
        Err(e) => {
            return ParsedProbe {
                detected: false,
                paper: None,
                units: vec![],
                problems: vec![format!("页面回传不是合法 JSON：{e}")],
                page_url: String::new(),
            };
        }
    };

    let mut problems = Vec::new();
    let page_url = data.url;
    if let Some(expected_host) = expected_url_host.filter(|h| !h.is_empty()) {
        if !page_url.is_empty() {
            match Url::parse(&page_url) {
                Ok(u) => {
                    if u.host_str() != Some(expected_host) {
                        problems.push(format!("页面已跳转到 {page_url}（可能掉登录），不做自动化"));
                    }
                }
                Err(_) => {
                    problems.push(format!("页面 URL 无法解析：{page_url}"));
                }
            }
        }
    }

    let image_keys: Vec<Option<String>> = data
        .images
        .iter()
        .map(|img| stable_image_key(&img.src))
        .collect();
    // 5.0 评阅记录用 Canvas，没有图片 URL。沿用 Qitian5Adapter 的试题 ID，
    // 仅用于识别当前记录，提交前的截图比对仍由提交守卫执行。
    let paper = snapshot_of(&image_keys).or_else(|| {
        let url = Url::parse(&page_url).ok()?;
        if data.images.is_empty() || !Qitian5Adapter.matches(&url) {
            return None;
        }
        let badge = data.canvas_badge.as_deref()?.trim();
        let (label, id) = badge.split_once([':', '：'])?;
        if label.trim() != "试题ID" || id.trim().is_empty() {
            return None;
        }
        snapshot_of(&[Some(format!("qitian5:{badge}"))])
    });

    let units: Vec<ScoreUnit> = data
        .units
        .iter()
        .map(|u| ScoreUnit {
            id: u.id.clone(),
            label: String::new(),
            max_score: if u.max_attr.is_empty() {
                None
            } else {
                max_score_from_onkeydown(Some(&u.max_attr))
            },
        })
        .collect();

    let has_submit = data.has_submit;
    let detected = problems.is_empty() && paper.is_some() && !units.is_empty() && (has_submit || !require_submit);

    if paper.is_none() {
        problems.push("页面上没有可见的答题图（未加载完、已换卷，或不是批改页）".to_string());
    }
    if units.is_empty() {
        problems.push("页面上没有可见的分数输入框".to_string());
    }
    if require_submit && !has_submit {
        problems.push("页面上找不到提交按钮".to_string());
    }

    ParsedProbe {
        detected,
        paper,
        units,
        problems,
        page_url,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGNED_A: &str = "https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/abc.jpg?x-oss-process=image/auto-orient,0/crop,x_1205,y_383,w_909,h_368&OSSAccessKeyId=K1&Expires=111&Signature=aaa";
    const SIGNED_B: &str = "https://yjimage.oss-cn-hangzhou.aliyuncs.com/4311004/abc.jpg?x-oss-process=image/auto-orient,0/crop,x_1205,y_383,w_909,h_368&OSSAccessKeyId=K1&Expires=222&Signature=bbb";

    fn payload(url: &str, images: Vec<&str>, units: Vec<(&str, &str)>, has_submit: bool) -> String {
        serde_json::json!({
            "url": url,
            "images": images.into_iter().map(|s| serde_json::json!({ "src": s })).collect::<Vec<_>>(),
            "units": units.into_iter().map(|(id, attr)| serde_json::json!({ "id": id, "maxAttr": attr })).collect::<Vec<_>>(),
            "hasSubmit": has_submit,
        })
        .to_string()
    }

    #[test]
    fn selectors_registry_and_readonly_script() {
        let sel = selectors_of("qitian").expect("qitian 应已登记");
        assert!(selectors_of("qitian-review").is_some());
        assert!(selectors_of("nope").is_none());

        let script = build_probe_script(&sel);
        assert!(script.contains("#paperImage"));
        assert!(script.contains("tbs"));
        assert!(script.contains("#subfen"));
        assert!(script.contains("catch"));
        for bad in ["click(", "insertText", ".value =", "dispatchEvent", "focus("] {
            assert!(!script.contains(bad), "只读脚本不得包含 {bad}");
        }
    }

    #[test]
    fn parse_probe_detects_three_features_and_strips_signature() {
        let p = payload(
            "https://yj.7net.cc/Review?km=%E7%94%9F%E7%89%A9&th=20",
            vec![SIGNED_A],
            vec![("tbs1", "inputByKey(event,0,1,12)")],
            true,
        );
        let r = parse_probe_result(&p, Some("yj.7net.cc"), true);
        assert!(r.detected);
        assert!(r.problems.is_empty());
        assert_eq!(r.units.len(), 1);
        assert_eq!(r.units[0].max_score, Some(12.0));

        let pb = payload("https://yj.7net.cc/Review", vec![SIGNED_B], vec![("tbs1", "")], true);
        let rb = parse_probe_result(&pb, None, true);
        assert_eq!(r.paper.unwrap().identity, rb.paper.unwrap().identity);
        assert!(rb.units[0].max_score.is_none());
    }

    #[test]
    fn qitian5_canvas_requires_marking_route_visible_paper_and_id() {
        let script = build_probe_script(&selectors_of("qitian5").unwrap());
        assert!(script.contains(QITIAN5_SELECTORS.question_id_badge));
        let mut raw = serde_json::json!({
            "url": "https://yj5.7net.cc/#/marking",
            "images": [{"src": ""}], "canvasBadge": "试题ID: 1234",
            "units": [{"id":"inputScoreRef_1"}], "hasSubmit": true
        });
        let parse = |r: &serde_json::Value| parse_probe_result(&r.to_string(), Some("yj5.7net.cc"), true);
        let first = parse(&raw);
        assert!(first.detected);
        raw["canvasBadge"] = "试题ID：5678".into();
        assert_ne!(first.paper.unwrap().identity, parse(&raw).paper.unwrap().identity);
        for (key, value) in [
            ("images", serde_json::json!([])),
            ("canvasBadge", "试题ID: ".into()),
            ("canvasBadge", "状态：已完成".into()),
            ("canvasBadge", serde_json::Value::Null),
            ("url", "https://yj5.7net.cc/#/home".into()),
            ("url", "https://www.7net.cc/#/marking".into()),
        ] {
            let mut missing = raw.clone();
            missing[key] = value;
            assert!(!parse(&missing).detected);
        }
    }

    #[test]
    fn parse_probe_rejects_missing_features_redirect_and_bad_json() {
        let no_img = parse_probe_result(&payload("https://yj.7net.cc/Review", vec![], vec![("tbs1", "")], true), None, true);
        assert!(!no_img.detected);
        assert!(no_img.problems.join("|").contains("答题图"));

        let no_unit = parse_probe_result(&payload("https://yj.7net.cc/Review", vec![SIGNED_A], vec![], true), None, true);
        assert!(!no_unit.detected);
        assert!(no_unit.problems.join("|").contains("分数输入框"));

        let no_sub = parse_probe_result(&payload("https://yj.7net.cc/Review", vec![SIGNED_A], vec![("tbs1", "")], false), None, true);
        assert!(!no_sub.detected);
        assert!(no_sub.problems.join("|").contains("提交按钮"));

        let review_ok = parse_probe_result(&payload("https://yj.7net.cc/record", vec![SIGNED_A], vec![("txtDFen", "")], false), None, false);
        assert!(review_ok.detected);
        assert!(!review_ok.problems.join("|").contains("提交按钮"));

        let review_no_img = parse_probe_result(&payload("https://yj.7net.cc/record", vec![], vec![("txtDFen", "")], false), None, false);
        assert!(!review_no_img.detected);

        let redirect = parse_probe_result(&payload("https://www.7net.cc/login", vec![SIGNED_A], vec![("tbs1", "")], true), Some("yj.7net.cc"), true);
        assert!(!redirect.detected);
        assert!(redirect.problems.join("|").contains("跳转"));

        let bad = parse_probe_result("not json", None, true);
        assert!(!bad.detected);
        assert!(bad.problems.join("|").contains("合法 JSON"));
    }
}
