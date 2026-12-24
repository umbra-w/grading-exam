//! 韧性选择器候选 —— 纯决策核心（移植自旧 Electron 版 `src/shared/locator.ts`）。
//!
//! 旧模块分两半：
//! 1. **纯评分 / 选择 / 指纹**（本文件）：候选类型、Playwright 官方优先级基准分、
//!    韧性扣分、文本归一化、选择器转义、CSS 可解析判定、主候选选择、稳定指纹。
//!    全部是字符串/枚举纯函数，零网络、零 DOM、零真机，可被 `cargo test` 直接钉死——
//!    “排序对不对”从运行时问题变成纯函数问题，这是抗改版多候选的核心取舍。
//! 2. **DOM 取名 / 候选生成**（旧 `accessibleName / labelText / implicitRole /
//!    roleSelector / selectorCandidates / cssFallback`）：强依赖真实页面
//!    （`ownerDocument / closest('label') / querySelectorAll / textContent / CSS.escape`）。
//!    在 Rust + 外部 Chrome/Edge + 原生 CDP 架构下，这层属于**页面侧注入脚本 /
//!    `selector.rs` 的 `PageDom` 与 `build_*_script` 基础设施 + CDP 薄绑定**，
//!    真机拾取/平台适配端到端 **⚠ 未在真实浏览器与阅卷平台验证**（需真机 + 账号）。
//!    本文件不提供假 DOM 实现；页面侧回传候选后，统一用这里的评分/选择/指纹决策。
//!
//! 参考：Playwright Locators（role / label / testid / placeholder / text / CSS 优先级）。

use serde::{Deserialize, Serialize};

/// 候选定位方式（韧性从高到低的典型顺序见 [`BASE_SCORE`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CandidateKind {
    Role,
    Label,
    Placeholder,
    Text,
    Testid,
    Id,
    Attr,
    Css,
}

impl CandidateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateKind::Role => "role",
            CandidateKind::Label => "label",
            CandidateKind::Placeholder => "placeholder",
            CandidateKind::Text => "text",
            CandidateKind::Testid => "testid",
            CandidateKind::Id => "id",
            CandidateKind::Attr => "attr",
            CandidateKind::Css => "css",
        }
    }
}

/// 一个选择器候选。`score` 由 [`score_candidate`] 按 kind/selector 重算（构造时可填 0）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectorCandidate {
    pub kind: CandidateKind,
    pub selector: String,
    pub score: i32,
}

/// 各定位方式基准分（Playwright 官方推荐优先级；扣分见 [`score_candidate`]）。
pub const BASE_SCORE: [i32; 8] = [100, 92, 88, 80, 70, 60, 50, 30];

fn base(kind: CandidateKind) -> i32 {
    // 显式映射：CandidateKind 的声明顺序与 Playwright 优先级顺序不完全一致，
    // 不能用 `BASE_SCORE[kind as usize]` 索引（会让 Placeholder/Text/Testid 串档）。
    match kind {
        CandidateKind::Role => 100,
        CandidateKind::Label => 92,
        CandidateKind::Testid => 88,
        CandidateKind::Placeholder => 80,
        CandidateKind::Text => 70,
        CandidateKind::Id => 60,
        CandidateKind::Attr => 50,
        CandidateKind::Css => 30,
    }
}

/// 与 Playwright 一致的文本归一化：连续空白（含换行/Tab/全角空格）合并为单个空格并去首尾。
pub fn normalize_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 选择器值转义：反斜杠与双引号（顺序：先反斜杠）。
pub fn escape_attr(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// role/name 等带显示名的选择器值：转义后包进双引号（`name="..."` 的值部分）。
pub fn escape_name(s: &str) -> String {
    format!("\"{}\"", escape_attr(s))
}

fn has_substr_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

/// 连续 ASCII 十六进制字符段长度是否达到 `min_len`（疑似 uuid / 内容 hash）。
fn has_hex_run_at_least(sel: &str, min_len: usize) -> bool {
    let mut run = 0usize;
    for c in sel.chars() {
        if c.is_ascii_hexdigit() {
            run += 1;
            if run >= min_len {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// `-` 或 `_` 后紧跟 4 位及以上数字（疑似构建自增序号 / `btn-1234`、`_12345`）。
fn has_incremental_suffix(sel: &str) -> bool {
    let chars: Vec<char> = sel.chars().collect();
    let mut i = 0usize;
    while i + 1 < chars.len() {
        if (chars[i] == '-' || chars[i] == '_') && chars[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            let mut n = 0usize;
            while j < chars.len() && chars[j].is_ascii_digit() {
                n += 1;
                j += 1;
            }
            if n >= 4 {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// 构建产物 / styled-components 类名：`.css-*`、`.sc-*`、`.jsx-*`、`.styled-*`
/// 或 `.Xxxx-<6+hex>` 这类每次构建都变的 hash 类。
fn has_built_class(sel_lower: &str) -> bool {
    if sel_lower.contains(".css-")
        || sel_lower.contains(".sc-")
        || sel_lower.contains(".jsx-")
        || sel_lower.contains(".styled-")
    {
        return true;
    }
    // `.button-a1b2c3` / `.x-7f2a91`：点分段后 `名字-连续hex(>=6)`。
    for segment in sel_lower.split('.').skip(1) {
        let mut parts = segment.splitn(2, '-');
        let name = parts.next().unwrap_or("");
        let hash = parts.next().unwrap_or("");
        if !name.is_empty()
            && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && hash.chars().take_while(|c| c.is_ascii_hexdigit()).count() >= 6
        {
            return true;
        }
    }
    false
}

/// 计算候选韧性分（可低于 0，上界 100、下界 -50）。
///
/// 两个独立维度：[`CandidateKind`] 决定基准分；`depth` 是真实 DOM 路径深度
/// （每层 -6，6 层封顶；纯评分/无 DOM 调用传 0，不扣深度以保证不同 kind 可比）。
pub fn score_candidate(kind: CandidateKind, selector: &str, depth: u32) -> i32 {
    let mut s = base(kind);
    let sel = selector;

    if depth > 0 {
        s -= (depth.min(6) as i32) * 6;
    }

    // 结构位置依赖：插入兄弟/层级节点就错位。
    if sel.contains(":nth-child")
        || sel.contains(":nth-of-type")
        || sel.contains(":first-child")
        || sel.contains(":last-child")
    {
        s -= 25;
    }

    let lower = sel.to_lowercase();
    if has_built_class(&lower) {
        s -= 20;
    }

    // role 候选：可访问名是其价值所在。
    if kind == CandidateKind::Role {
        let mut name = "";
        let key = "[name=\"";
        if let Some(p) = sel.find(key) {
            let rest = &sel[p + key.len()..];
            if let Some(end) = rest.find('"') {
                name = &rest[..end];
            }
        }
        if name.is_empty() {
            s -= 40; // 无名 role 只能靠标签名区分，几乎没用
        } else if name.chars().count() > 40 {
            s -= 8; // 长文案易被改动或截断
        }
    }

    // 业务写死的 name/id 相对稳，但动态 hash / 自增 id 不可信。
    if kind == CandidateKind::Id || kind == CandidateKind::Attr {
        if has_hex_run_at_least(sel, 8) {
            s -= 40; // 疑似 uuid / 内容 hash，几乎每次构建都变
        }
        if has_incremental_suffix(sel) {
            s -= 15; // 疑似自增序号 / 时间戳后缀
        }
    }

    s.clamp(-50, 100)
}

/// 只有 CSS 系候选能直接 querySelector；role=/label=/text=/placeholder= 是 Playwright
/// 语法，传给 querySelector 会抛异常，捕获后当“不命中”就是静默失效，必须分开。
pub fn is_css_resolvable(kind: CandidateKind) -> bool {
    matches!(
        kind,
        CandidateKind::Css | CandidateKind::Id | CandidateKind::Attr | CandidateKind::Testid
    )
}

/// 选主候选（展示 / 持久化 / 结构指纹）。输入应已按 score 降序；本函数不重排，
/// 与旧版 `pool[0]` 一致。`css_only` 用于不支持 role 解析的运行环境 / 结构指纹。
pub fn primary_selector<'a>(
    cands: &'a [SelectorCandidate],
    css_only: bool,
) -> Option<&'a SelectorCandidate> {
    cands
        .iter()
        .filter(|c| !css_only || is_css_resolvable(c.kind))
        .next()
}

/// 候选列表稳定指纹（`kind:selector` 以 `;` 连接），用于结构漂移比对。
pub fn candidates_fingerprint(cands: &[SelectorCandidate]) -> String {
    cands
        .iter()
        .map(|c| format!("{}:{}", c.kind.as_str(), c.selector))
        .collect::<Vec<_>>()
        .join(";")
}

/* =================================================================== */
#[cfg(test)]
mod tests {
    use super::*;

    fn cand(kind: CandidateKind, sel: &str) -> SelectorCandidate {
        SelectorCandidate { kind, selector: sel.to_string(), score: 0 }
    }

    #[test]
    fn normalize_whitespace_like_playwright() {
        assert_eq!(normalize_text("  a   b\tc\n d\u{3000}e "), "a b c d e");
        assert_eq!(normalize_text("\n 提交  答卷 \r\n"), "提交 答卷");
        assert_eq!(normalize_text(""), "");
    }

    #[test]
    fn official_priority_order_and_all_beat_css_fallback() {
        let role = score_candidate(CandidateKind::Role, "role=button[name=\"提交答卷\"]", 1);
        let label = score_candidate(CandidateKind::Label, "label=\"分数\"", 1);
        let testid = score_candidate(CandidateKind::Testid, "[data-testid=\"score-input\"]", 1);
        let ph = score_candidate(CandidateKind::Placeholder, "placeholder=\"请输入\"", 1);
        let text = score_candidate(CandidateKind::Text, "text=提交", 1);
        let id = score_candidate(CandidateKind::Id, "#score-input", 1);
        let attr = score_candidate(CandidateKind::Attr, "[name=\"score\"]", 1);
        let css = score_candidate(CandidateKind::Css, "button.primary", 3);

        assert!(role > label && label > testid && testid > ph && ph > text && text > id && id > attr);
        assert!(attr > css, "官方推荐定位都应高于深路径 CSS 兜底: {attr} vs {css}");
        assert_eq!(role, 94); // 100 - depth6，有名不扣
        assert!(role <= 100);
    }

    #[test]
    fn unnamed_role_heavily_penalized_and_long_name_slightly() {
        let named = score_candidate(CandidateKind::Role, "role=button[name=\"提交\"]", 1);
        let unnamed = score_candidate(CandidateKind::Role, "role=button", 1);
        assert_eq!(named - unnamed, 40, "无名 role 重罚 40");
        assert!(unnamed < named);

        let long = "a".repeat(41);
        let long_sel = format!("role=button[name=\"{}\"]", long);
        let long_score = score_candidate(CandidateKind::Role, &long_sel, 1);
        assert_eq!(named - long_score, 8, "超长可访问名扣 8");
    }

    #[test]
    fn structural_and_built_class_penalties() {
        let nth = score_candidate(CandidateKind::Css, "div > :nth-child(2)", 0);
        assert_eq!(nth, 5); // 30 - 25
        let built1 = score_candidate(CandidateKind::Css, ".css-1a2b3c", 0);
        let built2 = score_candidate(CandidateKind::Css, ".Button-a1b2c3", 0);
        assert_eq!(built1, 10); // 30 - 20
        assert_eq!(built2, 10);
    }

    #[test]
    fn dynamic_id_and_incremental_suffix_penalized() {
        let stable = score_candidate(CandidateKind::Id, "#submit-btn", 1);
        let hashed = score_candidate(CandidateKind::Id, "#a1b2c3d4e5", 1);
        let incr = score_candidate(CandidateKind::Id, "#btn-1234", 1);
        assert_eq!(stable, 54); // 60 - 6，无动态特征
        assert_eq!(hashed, 14); // 54 - 40 uuid/hash
        assert_eq!(incr, 39); // 54 - 15 自增序号
        assert!(hashed < 30, "hash id 应掉到低分区: {hashed}");
    }

    #[test]
    fn depth_zero_keeps_kinds_comparable_and_clamps() {
        // depth=0 不扣深度：不同 kind 基准分可比。
        assert_eq!(score_candidate(CandidateKind::Text, "text=x", 0), 70);
        // 极差叠加允许负分但不低于 -50；上界 100。
        let worst = score_candidate(CandidateKind::Css, ":nth-child(1).css-aaaaaa-[0-9a-f]{6,}", 0);
        assert!(worst >= -50 && worst < 0, "worst={worst}");
        assert_eq!(score_candidate(CandidateKind::Role, "role=button[name=\"ok\"]", 0), 100);
    }

    #[test]
    fn escaping_quotes_and_backslashes() {
        assert_eq!(escape_attr("a\"b\\c"), "a\\\"b\\\\c");
        let name = escape_name("提交\"x");
        assert!(name.starts_with('"') && name.ends_with('"'));
        assert!(name.contains("\\\""));
    }

    #[test]
    fn css_resolvable_partition() {
        use CandidateKind::*;
        for k in [Css, Id, Attr, Testid] {
            assert!(is_css_resolvable(k), "{k:?} 应可 CSS 解析");
        }
        for k in [Role, Label, Placeholder, Text] {
            assert!(!is_css_resolvable(k), "{k:?} 是 Playwright 语法，不能当 CSS 传 querySelector");
        }
    }

    #[test]
    fn primary_selector_default_and_css_only_and_empty() {
        let cands = vec![
            cand(CandidateKind::Role, "role=button[name=\"提交\"]"),
            cand(CandidateKind::Label, "label=\"分数\""),
            cand(CandidateKind::Css, "button.primary"),
        ];
        assert_eq!(primary_selector(&cands, false).unwrap().kind, CandidateKind::Role);
        let css = primary_selector(&cands, true).unwrap();
        assert_eq!(css.kind, CandidateKind::Css, "cssOnly 跳过 role/label");
        assert!(primary_selector(&[], false).is_none());
    }

    #[test]
    fn fingerprint_stable_and_changes_with_selector_or_text() {
        let a = vec![cand(CandidateKind::Id, "#a"), cand(CandidateKind::Text, "text=提交")];
        let fp1 = candidates_fingerprint(&a);
        assert_eq!(fp1, "id:#a;text:text=提交");
        assert_eq!(fp1, candidates_fingerprint(&a));

        let mut b = a.clone();
        b[0].selector = "#b".to_string();
        assert_ne!(fp1, candidates_fingerprint(&b), "属性变化指纹变");

        let mut c = a.clone();
        c[1].selector = "text=提交答卷".to_string();
        assert_ne!(fp1, candidates_fingerprint(&c), "仅文案变化也改变指纹（文案最常被改）");
    }
}
