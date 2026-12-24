//! 主流网阅平台预设（移植自旧 Electron 版 `src/shared/platform-presets.ts`，Phase B1）。
//!
//! 纯数据 + 域名/ID 匹配：覆盖智学网、好分数/易择、七天网络与通用启发式预设，
//! 提供域名自动识别、默认 URL、题目区/分数框/提交按钮三类**候选选择器链**、
//! 建议节流间隔与适配说明。零 DOM、零网络、零真机，可被 `cargo test` 直接覆盖。
//!
//! ⚠ 边界（诚实标注）：这些选择器是参考旧版逆向/实操整理的**候选**，平台会改版，
//! 不保证当前线上版本命中；真实拾取、跨域 iframe、Canvas 坐标模式、CDP 填分/提交与
//! 端到端阅卷**未在真实浏览器 + 平台账号上验证**。运行时由 `selector`/`locator`/CDP
//! 按唯一性与韧性评分从候选链中选用，全部失效则提示重新拾取/适配（`adapters`、
//! `picker`、`dom_probe`、`auto_orchestrator` 为后续真机切片）。

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectorChains {
    /// 试卷/答题卡展示区候选选择器。
    pub question_area: Vec<String>,
    /// 填分输入框候选选择器。
    pub score_input: Vec<String>,
    /// 提交/保存并下一份按钮候选选择器。
    pub submit_button: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformPreset {
    /// `zhixue` | `haofenshu` | `qitian` | `generic`
    pub id: String,
    pub name: String,
    /// 域名子串匹配表；`generic` 为 `["*"]`。
    pub domain_matches: Vec<String>,
    pub default_url: String,
    pub selectors: SelectorChains,
    /// 平台建议的最低操作间隔（毫秒），降低风控/离焦校验等问题。
    pub default_throttle_ms: u32,
    pub notes: String,
}

fn ss(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn build_presets() -> Vec<PlatformPreset> {
    vec![
        PlatformPreset {
            id: "zhixue".into(),
            name: "智学网".into(),
            domain_matches: ss(&["zhixue.com", "teacher.zhixue.com", "marking.zhixue.com"]),
            default_url: "https://teacher.zhixue.com".into(),
            selectors: SelectorChains {
                question_area: ss(&[
                    "#paper-image",
                    ".marking-img-box img",
                    "img.marking-img",
                    "canvas.paper-canvas",
                    ".question-paper img",
                    "#mainPaperImg",
                ]),
                score_input: ss(&[
                    "input.score-input",
                    "input.mark-input",
                    "#curScore",
                    ".score-wrapper input",
                    "input[name=\"score\"]",
                    "input.total-score",
                ]),
                submit_button: ss(&[
                    "button.btn-submit",
                    ".submit-mark",
                    "#submitScore",
                    ".btn-next-paper",
                    "button.submit-btn",
                    ".action-btn.submit",
                ]),
            },
            default_throttle_ms: 1800,
            notes: "科大讯飞智学网：通常采用多重 iframe 嵌套与受控 input 监听。建议节流 1.8s+。".into(),
        },
        PlatformPreset {
            id: "haofenshu".into(),
            name: "好分数 / 易择阅卷".into(),
            domain_matches: ss(&["haofenshu.com", "yize.com", "mark.haofenshu.com"]),
            default_url: "https://mark.haofenshu.com".into(),
            selectors: SelectorChains {
                question_area: ss(&[
                    ".paper-pic img",
                    "#paperImg",
                    ".answer-sheet img",
                    ".sheet-container img",
                    ".question-box img",
                ]),
                score_input: ss(&[
                    "input.score-ipt",
                    "input.total-score",
                    "input.sub-score",
                    "#txtScore",
                    ".score-input-container input",
                ]),
                submit_button: ss(&[
                    ".btn-submit-score",
                    ".btn-confirm",
                    "#btnNext",
                    ".btn-next-paper",
                    "button.submit-score-btn",
                ]),
            },
            default_throttle_ms: 2000,
            notes: "好分数云阅卷：支持按小题分步打分与总分联动，提交时通常会触发焦点离焦校验。".into(),
        },
        PlatformPreset {
            id: "qitian".into(),
            name: "七天网络".into(),
            domain_matches: ss(&["7net.cc", "7tin.cn", "qitian.com", "mark.7tin.cn"]),
            default_url: "https://www.7net.cc/build/aggregate/index/index.html".into(),
            selectors: SelectorChains {
                question_area: ss(&[
                    "#ModuleMarkingID canvas.lower-canvas",
                    "#paperImage .reviewimg img",
                    "#paperimag img",
                    "#imgPaper",
                    ".paper-box img",
                    "#mainImg",
                ]),
                score_input: ss(&[
                    r#".scoreTitlesContainer input[id^="inputScoreRef_"]"#,
                    r#"#dutailBot input[id^="tbs"]"#,
                    "#txtDFen",
                    "#txtGFen",
                    "#txtScore",
                    "input.input-score",
                ]),
                submit_button: ss(&[
                    "div.scoreSaveContainer > button.saveScoreBtn",
                    "button.saveScoreBtn",
                    "#subfen",
                    "#btnSubmit",
                    ".btn-save-score",
                ]),
            },
            default_throttle_ms: 1800,
            notes: "七天网络 5.0（yj5.7net.cc）：主文档渲染，无 iframe；答题卡在 Fabric.js 双 canvas 上，分数框与提交按钮为 Element Plus 控件。".into(),
        },
        PlatformPreset {
            id: "generic".into(),
            name: "通用 / 其它网阅平台".into(),
            domain_matches: ss(&["*"]),
            default_url: "https://".into(),
            selectors: SelectorChains {
                question_area: ss(&[
                    "img[src*=\"paper\"]",
                    "img[src*=\"marking\"]",
                    ".paper-img",
                    ".marking-img",
                    "canvas",
                ]),
                score_input: ss(&[
                    "input[type=\"number\"]",
                    "input[name*=\"score\"]",
                    "input[class*=\"score\"]",
                    "input[id*=\"score\"]",
                ]),
                submit_button: ss(&[
                    "button[type=\"submit\"]",
                    "button.submit",
                    ".btn-submit",
                    "button:has-text(\"提交\")",
                    "#btnSubmit",
                ]),
            },
            default_throttle_ms: 1500,
            notes: "通用启发式预设，适用于自建系统或小型在线测验平台。".into(),
        },
    ]
}

static PRESETS: OnceLock<Vec<PlatformPreset>> = OnceLock::new();

/// 全部预设（顺序：智学网、好分数、七天、通用；generic 固定在最后作回退）。
pub fn all_presets() -> &'static [PlatformPreset] {
    let v = PRESETS.get_or_init(build_presets);
    &v[..]
}

fn generic_preset(all: &'static [PlatformPreset]) -> &'static PlatformPreset {
    all.iter()
        .find(|p| p.id == "generic")
        .unwrap_or_else(|| &all[all.len() - 1])
}

/// 根据页面 URL 子域匹配最佳预设；空/未知 URL 回退通用。匹配为小写子串包含（与旧版一致，
/// 不做严格 host 边界解析，`zhixue.com` 等裸域也匹配任意含该串的 URL）。
pub fn match_platform_preset(url: &str) -> &'static PlatformPreset {
    let all = all_presets();
    let lower = url.to_lowercase();
    for p in all {
        if p.id == "generic" {
            continue; // 通配 "*" 不参与提前命中，只作最终回退。
        }
        if p.domain_matches.iter().any(|d| lower.contains(d.as_str())) {
            return p;
        }
    }
    generic_preset(all)
}

/// 按预设 ID 检索；未知 ID 回退通用。
pub fn get_platform_preset_by_id(id: &str) -> &'static PlatformPreset {
    let all = all_presets();
    all.iter()
        .find(|p| p.id == id)
        .unwrap_or_else(|| generic_preset(all))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_known_domains_and_subdomains() {
        assert_eq!(match_platform_preset("https://teacher.zhixue.com/mark").id, "zhixue");
        assert_eq!(match_platform_preset("https://marking.zhixue.com/x?a=1").id, "zhixue");
        assert_eq!(match_platform_preset("zhixue.com").id, "zhixue");

        assert_eq!(match_platform_preset("https://mark.haofenshu.com/").id, "haofenshu");
        assert_eq!(match_platform_preset("https://www.yize.com/y").id, "haofenshu");

        assert_eq!(match_platform_preset("https://www.7net.cc/build/x").id, "qitian");
        assert_eq!(match_platform_preset("https://mark.7tin.cn/").id, "qitian");
        assert_eq!(match_platform_preset("https://7tin.cn").id, "qitian");
    }

    #[test]
    fn match_is_case_insensitive() {
        assert_eq!(match_platform_preset("HTTPS://TEACHER.ZHIXUE.COM/").id, "zhixue");
        assert_eq!(match_platform_preset("https://MARK.7TIN.CN/").id, "qitian");
    }

    #[test]
    fn unknown_empty_and_garbage_fall_back_to_generic() {
        assert_eq!(match_platform_preset("https://example.com").id, "generic");
        assert_eq!(match_platform_preset("").id, "generic");
        assert_eq!(match_platform_preset("not-a-url").id, "generic");
        // generic 的 "*" 通配不会提前截走已知平台（已知平台在遍历时先命中并返回）。
        let g = match_platform_preset("https://unknown.cn");
        assert_eq!(g.id, "generic");
        assert!(g.domain_matches.contains(&"*".to_string()));
    }

    #[test]
    fn get_by_id_and_unknown_fallback() {
        assert_eq!(get_platform_preset_by_id("zhixue").name, "智学网");
        assert!(get_platform_preset_by_id("haofenshu").name.contains("好分数"));
        assert!(get_platform_preset_by_id("qitian").name.contains("七天"));
        assert_eq!(get_platform_preset_by_id("generic").id, "generic");
        assert_eq!(get_platform_preset_by_id("does-not-exist").id, "generic");
        assert_eq!(get_platform_preset_by_id("").id, "generic");
    }

    #[test]
    fn preset_data_integrity() {
        let all = all_presets();
        assert_eq!(all.len(), 4);
        let ids: Vec<&str> = all.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["zhixue", "haofenshu", "qitian", "generic"]);

        for p in all {
            assert!(!p.name.is_empty());
            assert!(!p.default_url.is_empty());
            assert!(!p.notes.is_empty());
            assert!(p.default_throttle_ms > 0);
            assert!(!p.selectors.question_area.is_empty());
            assert!(!p.selectors.score_input.is_empty());
            assert!(!p.selectors.submit_button.is_empty());
            if p.id == "generic" {
                assert!(p.domain_matches.contains(&"*".to_string()));
            } else {
                assert!(!p.domain_matches.contains(&"*".to_string()));
                assert!(!p.domain_matches.is_empty());
            }
        }

        let throttle = |id: &str| all.iter().find(|p| p.id == id).unwrap().default_throttle_ms;
        assert_eq!(throttle("zhixue"), 1800);
        assert_eq!(throttle("haofenshu"), 2000);
        assert_eq!(throttle("qitian"), 1800);
        assert_eq!(throttle("generic"), 1500);
    }

    #[test]
    fn selector_chains_sampled_no_misplacement() {
        let z = get_platform_preset_by_id("zhixue");
        assert!(z.selectors.question_area.contains(&"#paper-image".to_string()));
        assert!(z.selectors.score_input.contains(&"input.score-input".to_string()));
        assert!(z.selectors.submit_button.contains(&"button.btn-submit".to_string()));

        let h = get_platform_preset_by_id("haofenshu");
        assert!(h.selectors.score_input.contains(&"#txtScore".to_string()));
        assert!(h.selectors.submit_button.contains(&".btn-submit-score".to_string()));

        let q = get_platform_preset_by_id("qitian");
        assert!(q.selectors.question_area.contains(&"#ModuleMarkingID canvas.lower-canvas".to_string()));
        assert!(q.selectors.score_input.contains(&r#".scoreTitlesContainer input[id^="inputScoreRef_"]"#.to_string()));
        assert!(q.selectors.submit_button.contains(&"div.scoreSaveContainer > button.saveScoreBtn".to_string()));
        assert!(q.notes.contains("canvas"));
        assert!(q.notes.contains("yj5.7net.cc"));

        let g = get_platform_preset_by_id("generic");
        assert!(g.selectors.score_input.contains(&"input[type=\"number\"]".to_string()));
        assert!(g.selectors.submit_button.contains(&"button[type=\"submit\"]".to_string()));
        assert!(g.selectors.question_area.contains(&"canvas".to_string()));
    }

    #[test]
    fn json_contract_is_camel_case() {
        let p = get_platform_preset_by_id("qitian");
        let v = serde_json::to_value(p).expect("serialize");
        assert!(v.get("domainMatches").is_some());
        assert!(v.get("defaultUrl").is_some());
        assert!(v.get("defaultThrottleMs").is_some());
        let sel = v.get("selectors").expect("selectors");
        assert!(sel.get("questionArea").is_some());
        assert!(sel.get("scoreInput").is_some());
        assert!(sel.get("submitButton").is_some());
        assert_eq!(v.get("id").and_then(|x| x.as_str()), Some("qitian"));
    }
}
