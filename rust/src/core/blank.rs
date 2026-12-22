//! 空白卷检测（照片导入路径）—— 渲染层与主进程共用的纯逻辑。
//!
//! 迁移自 Electron 版 `src/shared/blank-paper.ts`。判定规则必须只有一份实现，
//! 否则两条导入路径迟早会在阈值上漂移。

use serde::{Deserialize, Serialize};

/// 图片灰度统计（由薄绑定算出，本模块只做判定）。
///
/// 为什么不直接复用 quality 的 PNG 压缩字节比：那个对截图成立（近空白页 PNG
/// 压得极小），对手机拍的照片失效——JPEG 无论内容几乎都压到相近体积。
/// 照片路径需要像素统计。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrayStats {
    /// 0..255 平均灰度
    pub mean: f64,
    /// 灰度标准差：0 = 完全均匀（全白/全黑/纯色）
    pub std_dev: f64,
    /// 参与统计的采样像素数，必须 > 0
    pub samples: usize,
}

/// 空白卷判定的标准差上限（0..255 灰度尺度）。
///
/// ⚠ **未标定的经验值**（与 `0.75` 置信度阈值同性质）：真实答卷照片即使空着
/// 也有纸张纹理、光照渐变、边角阴影，实测 sd 通常 ≥ 15；纯噪点扫描件 sd 约
/// 2~6。6 是保守取值——只拦"几乎纯色"的图，不确定时宁可放行（识别后走复核
/// 队列），不误杀真实答卷。标定需要真实答卷照片样本（BLOCKERS.md 的教师依赖）。
pub const BLANK_STDDEV_MAX: f64 = 6.0;

/// 三态判定结果。与 `CheckState` 同纪律：
/// - `blank`：统计量可信且几乎无内容（不调 API）
/// - `usable`：有内容（照常送识别）
/// - `unknown`：统计量缺失/非法（不猜；放行送识别，由识别结果与复核队列兜底）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlankVerdict {
    Blank,
    Usable,
    Unknown,
}

impl BlankVerdict {
    /// 与 TS 字符串字面量一致的取值：`blank` / `usable` / `unknown`。
    pub fn as_str(self) -> &'static str {
        match self {
            BlankVerdict::Blank => "blank",
            BlankVerdict::Usable => "usable",
            BlankVerdict::Unknown => "unknown",
        }
    }
}

/// 判定一张照片是否"没有内容"，供批量导入在**调视觉模型之前**拦截。
///
/// 为什么必须在 API 之前：空白页送去识别，模型要么编造答案（花钱买假分），
/// 要么返回全空（还得靠提示词约束才不至于猜）——两种都比"本地直接判空"差。
/// 判为 `blank` 的图**跳过 API 调用**，直接标记待人工确认。
///
/// `None` 对应 TS 的 `null`：统计量缺失/非法一律 `unknown`，"没测"绝不冒充"测过"。
pub fn classify_blank_paper(stats: Option<&GrayStats>) -> BlankVerdict {
    let Some(stats) = stats else {
        return BlankVerdict::Unknown;
    };
    if !stats.mean.is_finite() || !stats.std_dev.is_finite() || stats.samples == 0 {
        return BlankVerdict::Unknown;
    }
    // 严格小于：正好压在阈值上的图按"有内容"处理（边界放行，宁可多花一次识别）
    if stats.std_dev < BLANK_STDDEV_MAX {
        BlankVerdict::Blank
    } else {
        BlankVerdict::Usable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(mean: f64, std_dev: f64, samples: usize) -> GrayStats {
        GrayStats {
            mean,
            std_dev,
            samples,
        }
    }

    fn verdict(mean: f64, std_dev: f64, samples: usize) -> BlankVerdict {
        classify_blank_paper(Some(&stats(mean, std_dev, samples)))
    }

    /* ── 迁移自 tests/quality.test.ts 的 classifyBlankPaper 用例 ── */

    #[test]
    fn all_white_page_is_blank() {
        // 全白页判 blank：不调 API，直接拦下
        assert_eq!(verdict(254.0, 0.5, 50000), BlankVerdict::Blank);
    }

    #[test]
    fn all_black_page_is_blank() {
        // 全黑页（镜头盖/压黑）也判 blank —— 判据是"无内容"，不是"是不是白纸"
        assert_eq!(verdict(3.0, 0.0, 50000), BlankVerdict::Blank);
    }

    #[test]
    fn real_answer_photo_is_usable() {
        // 真实答卷照片（有字迹/纹理/光照渐变）判 usable
        assert_eq!(
            verdict(205.0, 45.0, 50000),
            BlankVerdict::Usable
        );
        assert_eq!(
            verdict(180.0, 18.0, 50000),
            BlankVerdict::Usable
        );
    }

    #[test]
    fn threshold_boundary_is_strictly_less_than() {
        // 阈值边界：严格小于判 blank，正好压线放行（宁可多花一次识别）
        assert_eq!(verdict(250.0, 5.9, 50000), BlankVerdict::Blank);
        assert_eq!(verdict(250.0, 6.0, 50000), BlankVerdict::Usable);
        assert_eq!(verdict(250.0, 6.1, 50000), BlankVerdict::Usable);
    }

    #[test]
    fn missing_or_invalid_stats_are_unknown() {
        // 统计量缺失/非法一律 unknown —— "没测"绝不冒充"测过"，放行走复核兜底
        assert_eq!(classify_blank_paper(None), BlankVerdict::Unknown);
        assert_eq!(
            verdict(f64::NAN, 10.0, 100),
            BlankVerdict::Unknown
        );
        assert_eq!(
            verdict(200.0, f64::NAN, 100),
            BlankVerdict::Unknown
        );
        assert_eq!(verdict(200.0, 10.0, 0), BlankVerdict::Unknown);
    }

    #[test]
    fn infinite_stats_are_unknown() {
        // JS Number.isFinite 对 Infinity 同样为 false，Rust is_finite 对齐
        assert_eq!(
            verdict(f64::INFINITY, 10.0, 100),
            BlankVerdict::Unknown
        );
        assert_eq!(
            verdict(200.0, f64::NEG_INFINITY, 100),
            BlankVerdict::Unknown
        );
    }

    #[test]
    fn input_is_not_modified() {
        // 不改入参（GrayStats 为 Copy，值语义天然满足；此处仍按 TS 一样断言快照不变）
        let input = GrayStats {
            mean: 250.0,
            std_dev: 5.0,
            samples: 100,
        };
        let snapshot = input;
        let _ = classify_blank_paper(Some(&input));
        assert_eq!(input, snapshot);
    }

    /* ── 补充：阈值常量与 serde 形状 ── */

    #[test]
    fn threshold_constant_matches_spec() {
        assert_eq!(BLANK_STDDEV_MAX, 6.0);
    }

    #[test]
    fn verdict_as_str_and_serde_match_ts_literals() {
        assert_eq!(BlankVerdict::Blank.as_str(), "blank");
        assert_eq!(BlankVerdict::Usable.as_str(), "usable");
        assert_eq!(BlankVerdict::Unknown.as_str(), "unknown");
        assert_eq!(serde_json::to_string(&BlankVerdict::Blank).unwrap(), "\"blank\"");
        assert_eq!(
            serde_json::to_string(&BlankVerdict::Usable).unwrap(),
            "\"usable\""
        );
        assert_eq!(
            serde_json::to_string(&BlankVerdict::Unknown).unwrap(),
            "\"unknown\""
        );
    }

    #[test]
    fn gray_stats_serde_uses_camel_case() {
        let g = GrayStats {
            mean: 254.0,
            std_dev: 0.5,
            samples: 50000,
        };
        let v = serde_json::to_value(g).unwrap();
        assert_eq!(v["mean"], 254.0);
        assert_eq!(v["stdDev"], 0.5);
        assert_eq!(v["samples"], 50000);
        let back: GrayStats = serde_json::from_value(v).unwrap();
        assert_eq!(back, g);
    }
}
