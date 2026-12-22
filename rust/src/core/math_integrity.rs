//! 本地四则运算防幻觉对账层（Math Integrity Gate）。
//!
//! 移植自 Electron 版 `src/main/ai/math-integrity.ts`：解析模型输出的加法算式、
//! 校验等式左右自洽、校验小题得分列表求和与总分一致，出现算术幻觉时给出
//! 明确原因、差额与建议分。全部为纯函数。

use crate::model::MathIntegritySummary;

/// 加法算式解析结果（对应 TS `MathExpressionParseResult`）。
#[derive(Debug, Clone, PartialEq)]
pub struct MathExpressionParseResult {
    pub operands: Vec<f64>,
    pub declared_result: f64,
    pub actual_sum: f64,
    pub is_self_consistent: bool,
}

/// JS 的 `Math.round`：对 .5 向 +∞ 取整（Rust `f64::round` 是远离零取整）。
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// JS 的 `Number(s)` 语义中本模块用到的部分：空串为 0，无法解析为 NaN。
fn js_number(s: &str) -> f64 {
    if s.is_empty() {
        0.0
    } else {
        s.parse::<f64>().unwrap_or(f64::NAN)
    }
}

/// JS 数字转字符串（用于拼接与 TS 一致的文案）。
fn js_num(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v == f64::INFINITY {
        "Infinity".to_string()
    } else if v == f64::NEG_INFINITY {
        "-Infinity".to_string()
    } else if v == 0.0 {
        "0".to_string()
    } else {
        format!("{}", v)
    }
}

/// 规范化算术字符串：全角符号、汉字加号/等号、多余空白。
pub fn normalize_math_string(raw: &str) -> String {
    let replaced = raw
        .trim()
        .replace(['＋', '﹢'], "+")
        .replace(['＝', '﹦'], "=")
        .replace("等于", "=")
        .replace(['加', '与'], "+");
    replaced.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 解析如 `"1+2+2+0=5"` 或 `"2+3"` 格式的加法求和表达式。
pub fn parse_math_expression(raw: &str) -> Option<MathExpressionParseResult> {
    let normalized = normalize_math_string(raw);
    if normalized.is_empty() {
        return None;
    }

    let mut left_part: &str = &normalized;
    let mut right_part: Option<&str> = None;

    if normalized.contains('=') {
        let parts: Vec<&str> = normalized.split('=').collect();
        if parts.len() == 2 {
            left_part = parts[0];
            right_part = Some(parts[1]);
        } else {
            return None;
        }
    }

    // 匹配所有加法操作数（支持小数与负数）
    let operand_strs: Vec<&str> = left_part.split('+').filter(|s| !s.is_empty()).collect();
    if operand_strs.is_empty() {
        return None;
    }

    let mut operands: Vec<f64> = Vec::with_capacity(operand_strs.len());
    for s in operand_strs {
        let n = js_number(s);
        if !n.is_finite() {
            return None;
        }
        operands.push(n);
    }

    // 计算浮点求和（防 0.1 + 0.2 = 0.30000000000000004 精度问题）
    let raw_sum: f64 = operands.iter().sum();
    let actual_sum = js_round(raw_sum * 100.0) / 100.0;

    let mut declared_result = actual_sum;
    let mut is_self_consistent = true;

    if let Some(right) = right_part {
        let declared = js_number(right);
        if declared.is_finite() {
            declared_result = declared;
            is_self_consistent = (declared - actual_sum).abs() < 0.001;
        } else {
            is_self_consistent = false;
        }
    }

    Some(MathExpressionParseResult {
        operands,
        declared_result,
        actual_sum,
        is_self_consistent,
    })
}

/// 验证评分的四则运算自洽性（对应 TS `verifyMathIntegrity({ score, subScores, mathExpression })`）。
///
/// 返回模型的 [`MathIntegritySummary`]：`ok` 为对账是否完全通过；
/// 失败时 `reason` 用中文分号（`；`）连接全部失败原因，`suggestedScore` 为
/// 小题列表和（优先）或算式加和，`discrepancy = round((score - suggested) * 100) / 100`。
pub fn verify_math_integrity(
    score: f64,
    sub_scores: Option<&[f64]>,
    math_expression: Option<&str>,
) -> MathIntegritySummary {
    let mut expr_sum: Option<f64> = None;
    let mut sub_sum: Option<f64> = None;
    let mut is_expr_ok = true;
    let mut is_sub_ok = true;
    let mut failure_reasons: Vec<String> = Vec::new();

    // 1. 检验表达式
    if let Some(expr) = math_expression {
        if !expr.trim().is_empty() {
            match parse_math_expression(expr) {
                None => {
                    failure_reasons.push(format!("加法表达式 \"{}\" 格式无法解析", expr));
                    is_expr_ok = false;
                }
                Some(parsed) => {
                    expr_sum = Some(parsed.actual_sum);
                    if !parsed.is_self_consistent {
                        failure_reasons.push(format!(
                            "算术表达式自相矛盾：各小项加和为 {}，但等号右边写为 {}",
                            js_num(parsed.actual_sum),
                            js_num(parsed.declared_result)
                        ));
                        is_expr_ok = false;
                    }
                    if (parsed.actual_sum - score).abs() >= 0.001 {
                        failure_reasons.push(format!(
                            "算式加和 ({}) 与总得分 ({}) 不一致",
                            js_num(parsed.actual_sum),
                            js_num(score)
                        ));
                        is_expr_ok = false;
                    }
                }
            }
        }
    }

    // 2. 检验小题分列表
    if let Some(subs) = sub_scores {
        if !subs.is_empty() {
            let raw_sub_sum: f64 = subs
                .iter()
                .map(|v| if v.is_finite() { *v } else { 0.0 })
                .sum();
            let sub_sum_value = js_round(raw_sub_sum * 100.0) / 100.0;
            sub_sum = Some(sub_sum_value);

            if (sub_sum_value - score).abs() >= 0.001 {
                let joined = subs
                    .iter()
                    .map(|v| js_num(*v))
                    .collect::<Vec<_>>()
                    .join(", ");
                failure_reasons.push(format!(
                    "小题分列表求和 [{}] = {}，与总得分 {} 不一致",
                    joined,
                    js_num(sub_sum_value),
                    js_num(score)
                ));
                is_sub_ok = false;
            }

            if let Some(es) = expr_sum {
                if (sub_sum_value - es).abs() >= 0.001 {
                    failure_reasons.push(format!(
                        "小题列表和 ({}) 与算式加和 ({}) 不一致",
                        js_num(sub_sum_value),
                        js_num(es)
                    ));
                    is_sub_ok = false;
                }
            }
        }
    }

    let ok = is_expr_ok && is_sub_ok;
    let suggested = sub_sum.or(expr_sum);
    let discrepancy = match suggested {
        Some(s) => js_round((score - s) * 100.0) / 100.0,
        None => 0.0,
    };

    MathIntegritySummary {
        ok,
        expr_sum,
        sub_sum,
        total_score: score,
        suggested_score: if ok { None } else { suggested },
        discrepancy,
        reason: if ok {
            None
        } else {
            Some(failure_reasons.join("；"))
        },
    }
}

/* ============================================================ 测试 */

#[cfg(test)]
mod tests {
    use super::*;

    /* -------------------------------------------- normalizeMathString */

    #[test]
    fn normalize_fullwidth_symbols_and_spaces() {
        assert_eq!(normalize_math_string(" 1 ＋ 2 ＝ 3 "), "1+2=3");
        assert_eq!(normalize_math_string("2加3等于5"), "2+3=5");
        assert_eq!(normalize_math_string("1 ﹢ 2 ﹦ 3"), "1+2=3");
        assert_eq!(normalize_math_string("1与2=3"), "1+2=3");
    }

    #[test]
    fn normalize_empty_guard() {
        assert_eq!(normalize_math_string(""), "");
        assert_eq!(normalize_math_string("   "), "");
    }

    /* -------------------------------------------- parseMathExpression */

    #[test]
    fn parse_standard_addition_equation() {
        let res = parse_math_expression("1+2+2+0=5").expect("should parse");
        assert_eq!(res.operands, vec![1.0, 2.0, 2.0, 0.0]);
        assert_eq!(res.declared_result, 5.0);
        assert_eq!(res.actual_sum, 5.0);
        assert!(res.is_self_consistent);
    }

    #[test]
    fn parse_float_addition() {
        let res = parse_math_expression("1.5 + 2.5 = 4.0").expect("should parse");
        assert_eq!(res.operands, vec![1.5, 2.5]);
        assert_eq!(res.actual_sum, 4.0);
        assert!(res.is_self_consistent);
    }

    #[test]
    fn parse_detects_unequal_sides() {
        let res = parse_math_expression("1+2=4").expect("should parse");
        assert_eq!(res.actual_sum, 3.0);
        assert_eq!(res.declared_result, 4.0);
        assert!(!res.is_self_consistent);
    }

    #[test]
    fn parse_supports_expression_without_equals() {
        let res = parse_math_expression("2+3+4").expect("should parse");
        assert_eq!(res.operands, vec![2.0, 3.0, 4.0]);
        assert_eq!(res.actual_sum, 9.0);
        assert!(res.is_self_consistent);
        assert_eq!(res.declared_result, 9.0);
    }

    #[test]
    fn parse_invalid_expressions_return_none() {
        assert!(parse_math_expression("abc").is_none());
        assert!(parse_math_expression("1+abc=3").is_none());
        assert!(parse_math_expression("1=2=3").is_none());
        assert!(parse_math_expression("").is_none());
        assert!(parse_math_expression("=").is_none());
        assert!(parse_math_expression("1+2=").is_some(), "空右侧按 JS Number('')=0 处理");
        let trailing = parse_math_expression("1+2=").unwrap();
        assert_eq!(trailing.declared_result, 0.0);
        assert!(!trailing.is_self_consistent);
    }

    #[test]
    fn parse_negative_and_decimal_precision() {
        let res = parse_math_expression("0.1+0.2=0.3").expect("should parse");
        assert_eq!(res.actual_sum, 0.3);
        assert!(res.is_self_consistent);

        let neg = parse_math_expression("-1+5=4").expect("should parse");
        assert_eq!(neg.operands, vec![-1.0, 5.0]);
        assert_eq!(neg.actual_sum, 4.0);
        assert!(neg.is_self_consistent);

        let bad_right = parse_math_expression("1+2=abc").expect("should parse");
        assert!(!bad_right.is_self_consistent);
    }

    /* --------------------------------------------- verifyMathIntegrity */

    #[test]
    fn verify_passes_when_everything_consistent() {
        let r = verify_math_integrity(5.0, Some(&[1.0, 2.0, 2.0, 0.0]), Some("1+2+2+0=5"));
        assert!(r.ok);
        assert_eq!(r.discrepancy, 0.0);
        assert!(r.reason.is_none());
        assert_eq!(r.expr_sum, Some(5.0));
        assert_eq!(r.sub_sum, Some(5.0));
        assert_eq!(r.total_score, 5.0);
        assert!(r.suggested_score.is_none());
    }

    #[test]
    fn verify_catches_expression_sum_mismatch_with_total() {
        let r = verify_math_integrity(6.0, None, Some("1+2+2+0=5"));
        assert!(!r.ok);
        assert_eq!(r.discrepancy, 1.0);
        assert_eq!(r.suggested_score, Some(5.0));
        assert!(r.reason.as_deref().unwrap().contains("与总得分 (6) 不一致"));
    }

    #[test]
    fn verify_catches_subscore_sum_mismatch_with_total() {
        let r = verify_math_integrity(7.0, Some(&[2.0, 2.0, 2.0]), None);
        assert!(!r.ok);
        assert_eq!(r.sub_sum, Some(6.0));
        assert_eq!(r.suggested_score, Some(6.0));
        assert_eq!(r.discrepancy, 1.0);
        assert!(r
            .reason
            .as_deref()
            .unwrap()
            .contains("小题分列表求和 [2, 2, 2] = 6，与总得分 7 不一致"));
    }

    #[test]
    fn verify_catches_expression_vs_subscore_contradiction() {
        let r = verify_math_integrity(5.0, Some(&[2.0, 3.0]), Some("1+2=3"));
        assert!(!r.ok);
        assert!(r.reason.as_deref().unwrap().contains("不一致"));
        let reason = r.reason.unwrap();
        assert!(reason.contains("算式加和 (3) 与总得分 (5) 不一致"), "{reason}");
        assert!(reason.contains("小题列表和 (5) 与算式加和 (3) 不一致"), "{reason}");
    }

    #[test]
    fn verify_passes_by_default_with_total_only() {
        let r = verify_math_integrity(3.0, None, None);
        assert!(r.ok);
        assert_eq!(r.discrepancy, 0.0);
        assert!(r.reason.is_none());
        assert!(r.suggested_score.is_none());
        assert!(r.expr_sum.is_none());
        assert!(r.sub_sum.is_none());
    }

    #[test]
    fn verify_reports_self_contradictory_expression_and_bad_format() {
        let r = verify_math_integrity(3.0, None, Some("1+2=4"));
        assert!(!r.ok);
        let reason = r.reason.as_deref().unwrap();
        assert!(reason.contains("算术表达式自相矛盾：各小项加和为 3，但等号右边写为 4"), "{reason}");
        assert!(reason.contains("算式加和 (3) 与总得分 (3) 不一致") == false, "{reason}");
        assert_eq!(r.discrepancy, 0.0);

        let r2 = verify_math_integrity(5.0, None, Some("乱写"));
        assert!(!r2.ok);
        assert!(r2.reason.as_deref().unwrap().contains("格式无法解析"));
    }

    #[test]
    fn verify_blank_expression_is_ignored_and_non_finite_sub_scores_count_as_zero() {
        let r = verify_math_integrity(5.0, None, Some("   "));
        assert!(r.ok);

        let r2 = verify_math_integrity(5.0, Some(&[5.0, f64::NAN, f64::INFINITY]), None);
        assert!(r2.ok, "非有限小题分按 0 处理: {:?}", r2);
        assert_eq!(r2.sub_sum, Some(5.0));
    }
}
