//! 整卷成绩录入 —— 粘贴文本 → 解析 → 组装成 [`StudentResult`]。
//!
//! 移植自 Electron 版 `src/renderer/paper-entry.ts`。两条纪律：
//!
//! 1. **缺分 ≠ 0 分**：解析时缺分是 `None` 并逐条给出 warning；只有到
//!    [`build_results`] 需要算总分时才取 0 分，且必须标记 `review_requested`
//!    并在评语里写明"未录入"。
//! 2. **非法输入一律报错，绝不静默当 0**：非数字/负数/超满分都进 `errors`，
//!    整行不进入 `students`。
//!
//! 本模块是纯逻辑（不碰文件、不联网）。

use crate::model::{now_ms, GradingDetail, QuestionMeta, StudentResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 试卷的题目定义 —— 整卷录入与聚合共用的最小形状。
///
/// 复用 `model::QuestionMeta`（questionId / type / fullScore）；grade-pipeline
/// 需要的参考答案等扩展字段请使用 `ExamQuestion` / `AutoGradeQuestion`。
pub type PaperQuestion = QuestionMeta;

/// 试卷定义：有序题目列表。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreSheet {
    pub questions: Vec<PaperQuestion>,
}

impl ScoreSheet {
    pub fn new(questions: Vec<PaperQuestion>) -> Self {
        Self { questions }
    }
}

/// 一行学生成绩。`scores[i]` 对应 `questions[i]`，`None` 表示未填。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperEntry {
    pub name: String,
    pub exam_no: String,
    pub scores: Vec<Option<f64>>,
}

/// 解析结果：合法的行照常进 `students`，但错误必须让人看到。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseOutcome {
    pub students: Vec<PaperEntry>,
    /// 必须由调用方展示：有错误的行不会进入 `students`
    pub errors: Vec<String>,
    /// 不阻塞解析的提醒（如"某题未填"）
    pub warnings: Vec<String>,
}

/// 可接受的列分隔符：半角/全角逗号、顿号、制表符。
fn is_separator(c: char) -> bool {
    matches!(c, ',' | '，' | '、' | '\t')
}

/// 表头识别关键字：出现"姓名"或"考号"就认为这一行是表头。
fn has_header_hint(raw: &str) -> bool {
    raw.contains("姓名") || raw.contains("考号")
}

/// 表示"没填"的记号（已 trim）。空串本身也算。
fn is_blank(token: &str) -> bool {
    matches!(
        token.trim(),
        "" | "-" | "—" | "未" | "缺" | "无" | "／" | "/"
    )
}

/// 与 JS `String(number)` 近似的数字显示（整数不带 `.0`）。
fn num_str(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v.is_infinite() {
        return if v > 0.0 {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    if v == 0.0 {
        return "0".to_string();
    }
    format!("{}", v)
}

/// 生成可照抄的示例文本。
///
/// 示例与解析器共用同一套分隔符口径 —— 示例必须能被自己解析成功。
pub fn format_sheet_example(sheet: &ScoreSheet) -> String {
    let ids: Vec<&str> = sheet
        .questions
        .iter()
        .map(|q| q.question_id.as_str())
        .collect();
    let header = format!("姓名,考号,{}", ids.join(","));
    let row1 = format!(
        "张三,001,{}",
        sheet
            .questions
            .iter()
            .map(|q| num_str(q.full_score))
            .collect::<Vec<_>>()
            .join(",")
    );
    let row2 = format!(
        "李四,002,{}",
        sheet
            .questions
            .iter()
            .map(|_| "0")
            .collect::<Vec<_>>()
            .join(",")
    );
    [header, row1, row2].join("\n")
}

/// 解析粘贴的成绩文本。
///
/// 逐行处理并**带上行号**报错；合法行进入 `students`，有错误的行整行丢弃。
pub fn parse_scores_text(text: &str, sheet: &ScoreSheet) -> ParseOutcome {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut students: Vec<PaperEntry> = Vec::new();
    let mut seen_exam_no: HashMap<String, usize> = HashMap::new();
    let q_count = sheet.questions.len();

    // 对应 JS `text.split(/\r?\n/)`：按 \n 切分并去掉行尾 \r
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    for (i, raw) in lines.iter().enumerate() {
        let raw = *raw;
        if raw.trim().is_empty() {
            continue;
        }

        let line_no = i + 1;

        // 表头行：含"姓名"或"考号"就跳过（只在还没有任何学生时）。
        // 不强求列头与题目数量一致 —— 老师常从 Excel 复制。
        if has_header_hint(raw) && students.is_empty() {
            continue;
        }

        let cells: Vec<&str> = raw.split(is_separator).map(|c| c.trim()).collect();
        let name = cells.first().copied().unwrap_or("");
        let exam_no = cells.get(1).copied().unwrap_or("");
        let score_cells: &[&str] = if cells.len() > 2 { &cells[2..] } else { &[] };

        if name.is_empty() {
            errors.push(format!(
                "第 {} 行：没有姓名。没有名字的成绩单没法发下去。",
                line_no
            ));
            continue;
        }
        if exam_no.is_empty() {
            errors.push(format!(
                "第 {} 行（{}）：没有考号。考号是学生身份的唯一可靠标识。",
                line_no, name
            ));
            continue;
        }
        if score_cells.len() != q_count {
            errors.push(format!(
                "第 {} 行（{}）：分数列有 {} 个，试卷定义了 {} 道题，对不上。",
                line_no,
                name,
                score_cells.len(),
                q_count
            ));
            continue;
        }

        // 同考号重复：会让汇总把两个学生混成一个
        if let Some(dup) = seen_exam_no.get(exam_no) {
            errors.push(format!(
                "第 {} 行：考号 {} 在第 {} 行已经出现过，重复考号会让汇总混淆。",
                line_no, exam_no, dup
            ));
            continue;
        }

        let mut scores: Vec<Option<f64>> = Vec::with_capacity(score_cells.len());
        let mut row_bad = false;
        for (k, token) in score_cells.iter().enumerate() {
            let q = &sheet.questions[k];
            let qid = &q.question_id;

            if is_blank(token) {
                scores.push(None);
                warnings.push(format!(
                    "第 {} 行（{}）：{} 未填，将按\"未录入\"记录并标记需复核。",
                    line_no, name, qid
                ));
                continue;
            }

            // 这里**不能**在解析失败时回退成 0：非法输入必须整行报错。
            let v = match token.parse::<f64>() {
                Ok(v) if v.is_finite() => v,
                _ => {
                    errors.push(format!(
                        "第 {} 行（{}）：{} 的分数\"{}\"不是数字。",
                        line_no, name, qid, token
                    ));
                    row_bad = true;
                    break;
                }
            };
            if v < 0.0 {
                errors.push(format!(
                    "第 {} 行（{}）：{} 的分数是负数（{}）。",
                    line_no,
                    name,
                    qid,
                    num_str(v)
                ));
                row_bad = true;
                break;
            }
            if q.full_score > 0.0 && v > q.full_score {
                errors.push(format!(
                    "第 {} 行（{}）：{} 的分数 {} 超过了该题满分 {}。",
                    line_no,
                    name,
                    qid,
                    num_str(v),
                    num_str(q.full_score)
                ));
                row_bad = true;
                break;
            }
            scores.push(Some(v));
        }

        if row_bad {
            continue;
        }

        seen_exam_no.insert(exam_no.to_string(), line_no);
        students.push(PaperEntry {
            name: name.to_string(),
            exam_no: exam_no.to_string(),
            scores,
        });
    }

    ParseOutcome {
        students,
        errors,
        warnings,
    }
}

/// 把成绩单组装成 [`StudentResult`]，时间取 [`now_ms`]。
pub fn build_results(entries: &[PaperEntry], sheet: &ScoreSheet) -> Vec<StudentResult> {
    build_results_with_now(entries, sheet, now_ms)
}

/// 同 [`build_results`]，但由调用方注入时间源（便于测试）。
///
/// 缺分在这里取 0 分（总分必须能算），但必须同时置 `review_requested` 并把
/// "未录入"写进评语，让数据缺口在报表里看得出来。手输分数的 `confidence`
/// 取 1（确定输入，不存在模型不确定性）。
pub fn build_results_with_now<F: FnMut() -> i64>(
    entries: &[PaperEntry],
    sheet: &ScoreSheet,
    mut now: F,
) -> Vec<StudentResult> {
    let at = now();
    entries
        .iter()
        .enumerate()
        .map(|(idx, e)| {
            let details: Vec<GradingDetail> = sheet
                .questions
                .iter()
                .enumerate()
                .map(|(q_idx, q)| {
                    let raw = e.scores.get(q_idx).copied().flatten();
                    let missing = raw.is_none();
                    GradingDetail {
                        question_id: q.question_id.clone(),
                        index: q_idx as i64,
                        kind: q.kind,
                        score: if missing { 0.0 } else { raw.unwrap_or(0.0) },
                        full_score: q.full_score,
                        comment: if missing {
                            "本题分数未录入，按 0 分参与汇总，请补录或确认。".to_string()
                        } else {
                            String::new()
                        },
            // 缺分的题同时标记为"待评"：导出件据此显示「待评」而不是「0」，
            // 否则老师漏录的一题在成绩单上看起来就像学生真的得了 0 分。
            pending: if missing { Some(true) } else { None },
            // 不编造得分点：手工录入没有逐点判定
                        hit_points: Vec::new(),
                        missed_points: Vec::new(),
                        local: None,
                        confidence: if missing { 0.0 } else { 1.0 },
                        review_requested: missing,
                                                adjustments: None,
                        original_score: None,
                    }
                })
                .collect();

            let total: f64 = details.iter().map(|d| d.score).sum();
            let full_total: f64 = details.iter().map(|d| d.full_score).sum();

            StudentResult {
                // 用考号构造；#idx 保证极端情况下（考号被绕过校验后重复）
                // 两个学生的 id 仍不相同。
                submission_id: format!("{}@{}#{}", e.exam_no, now(), idx),
                name: e.name.clone(),
                exam_no: e.exam_no.clone(),
                details,
                total,
                full_total,
                comment: String::new(),
                graded_at: at,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::paper::aggregate;
    use crate::model::QuestionType;

    fn q(id: &str, kind: QuestionType, full_score: f64) -> QuestionMeta {
        QuestionMeta {
            question_id: id.to_string(),
            kind,
            full_score,
        }
    }

    fn sheet_def() -> ScoreSheet {
        ScoreSheet::new(vec![
            q("Q1", QuestionType::Choice, 5.0),
            q("Q2", QuestionType::Short, 10.0),
            q("Q3", QuestionType::Calc, 10.0),
        ])
    }

    fn sheet_with(questions: Vec<QuestionMeta>) -> ScoreSheet {
        ScoreSheet::new(questions)
    }

    /* ══════════════════════════════════════════════ 表头/示例 */

    #[test]
    fn example_is_parseable_by_itself() {
        let ex = format_sheet_example(&sheet_def());
        let r = parse_scores_text(&ex, &sheet_def());
        assert!(r.errors.is_empty(), "errors: {:?}", r.errors);
        assert!(!r.students.is_empty());
    }

    #[test]
    fn example_header_contains_name_exam_no_and_question_ids() {
        let ex = format_sheet_example(&sheet_def());
        assert!(ex.contains("姓名"));
        assert!(ex.contains("考号"));
        assert!(ex.contains("Q1"));
        assert!(ex.contains("Q2"));
    }

    #[test]
    fn example_works_with_empty_question_list() {
        let ex = format_sheet_example(&sheet_with(vec![]));
        assert!(ex.contains("姓名"));
    }

    /* ══════════════════════════════════════════════ 解析 */

    #[test]
    fn missing_scores_parse_as_none_not_zero() {
        let r = parse_scores_text("张三,001,5,,-", &sheet_def());
        assert_eq!(r.students.len(), 1);
        assert_eq!(r.students[0].scores[1], None);
        assert_eq!(r.students[0].scores[2], None);

        let r2 = parse_scores_text("李四,002,5,0,0", &sheet_def());
        assert_eq!(r2.students[0].scores[1], Some(0.0));
    }

    #[test]
    fn missing_scores_produce_warnings() {
        let r = parse_scores_text("张三,001,5,,-", &sheet_def());
        assert!(!r.warnings.is_empty());
        assert!(r.warnings.iter().any(|w| w.contains("Q2")));
        assert!(r.warnings.iter().any(|w| w.contains("Q3")));
    }

    #[test]
    fn normal_row_parses_name_exam_no_and_scores() {
        let r = parse_scores_text("张三,001,5,8,9", &sheet_def());
        assert!(r.errors.is_empty());
        assert_eq!(r.students[0].name, "张三");
        assert_eq!(r.students[0].exam_no, "001");
        assert_eq!(r.students[0].scores, vec![Some(5.0), Some(8.0), Some(9.0)]);
    }

    #[test]
    fn header_row_is_detected_and_skipped() {
        let r = parse_scores_text("姓名,考号,Q1,Q2,Q3\n张三,001,5,8,9", &sheet_def());
        assert_eq!(r.students.len(), 1);
        assert!(r.errors.is_empty());
    }

    #[test]
    fn blank_lines_are_ignored() {
        let r = parse_scores_text("张三,001,5,8,9\n\n   \n李四,002,4,7,8", &sheet_def());
        assert_eq!(r.students.len(), 2);
    }

    #[test]
    fn errors_include_line_number() {
        let r = parse_scores_text("张三,001,5,8,9\n坏行只有一列", &sheet_def());
        assert!(!r.errors.is_empty());
        assert!(r.errors[0].contains("第 2 行"));
    }

    #[test]
    fn score_over_full_score_reports_question_id() {
        let r = parse_scores_text("张三,001,99,8,9", &sheet_def());
        assert!(!r.errors.is_empty());
        assert!(r.errors[0].contains("Q1"));
    }

    #[test]
    fn negative_score_is_error() {
        let r = parse_scores_text("张三,001,-1,8,9", &sheet_def());
        assert!(!r.errors.is_empty());
        assert!(r.students.is_empty());
    }

    #[test]
    fn non_numeric_score_is_error_never_zero() {
        let r = parse_scores_text("张三,001,abc,8,9", &sheet_def());
        assert!(!r.errors.is_empty());
        assert!(r.students.is_empty());
    }

    #[test]
    fn missing_name_is_error() {
        let r = parse_scores_text(",001,5,8,9", &sheet_def());
        assert!(!r.errors.is_empty());
    }

    #[test]
    fn missing_exam_no_is_error() {
        let r = parse_scores_text("张三,,5,8,9", &sheet_def());
        assert!(!r.errors.is_empty());
    }

    #[test]
    fn duplicate_exam_no_is_error_and_names_the_exam_no() {
        let r = parse_scores_text("张三,001,5,8,9\n李四,001,4,7,8", &sheet_def());
        assert!(r.errors.iter().any(|e| e.contains("001")));
        assert_eq!(r.students.len(), 1);
    }

    #[test]
    fn supports_fullwidth_comma_and_dunhao() {
        let r = parse_scores_text("张三，001，5，8，9", &sheet_def());
        assert!(r.errors.is_empty());
        assert_eq!(r.students[0].scores, vec![Some(5.0), Some(8.0), Some(9.0)]);

        let r2 = parse_scores_text("张三、001、5、8、9", &sheet_def());
        assert!(r2.errors.is_empty());
        assert_eq!(r2.students[0].scores, vec![Some(5.0), Some(8.0), Some(9.0)]);
    }

    #[test]
    fn supports_tab_separator() {
        let r = parse_scores_text("张三\t001\t5\t8\t9", &sheet_def());
        assert!(r.errors.is_empty());
        assert_eq!(r.students[0].scores, vec![Some(5.0), Some(8.0), Some(9.0)]);
    }

    #[test]
    fn decimal_scores_are_kept() {
        let r = parse_scores_text("张三,001,4.5,7.5,9.5", &sheet_def());
        assert_eq!(
            r.students[0].scores,
            vec![Some(4.5), Some(7.5), Some(9.5)]
        );
    }

    #[test]
    fn all_blank_text_yields_no_students_and_no_errors() {
        let r = parse_scores_text("", &sheet_def());
        assert!(r.students.is_empty());
        assert!(r.errors.is_empty());
    }

    #[test]
    fn only_errors_means_no_students() {
        let r = parse_scores_text("乱写的行", &sheet_def());
        assert!(r.students.is_empty());
        assert!(!r.errors.is_empty());
    }

    #[test]
    fn score_column_count_mismatch_is_error() {
        let r = parse_scores_text("张三,001,5,8", &sheet_def());
        assert!(!r.errors.is_empty());
        assert!(r.errors[0].contains("分数列有 2 个"));
    }

    /* ══════════════════════════════════════════════ 组装 StudentResult */

    fn entry(name: &str, exam_no: &str, scores: Vec<Option<f64>>) -> PaperEntry {
        PaperEntry {
            name: name.to_string(),
            exam_no: exam_no.to_string(),
            scores,
        }
    }

    #[test]
    fn build_creates_one_detail_per_question_from_sheet() {
        let rs = build_results(&[entry("学生1", "001", vec![Some(5.0), Some(8.0), Some(9.0)])], &sheet_def());
        assert_eq!(rs.len(), 1);
        let ids: Vec<&str> = rs[0].details.iter().map(|d| d.question_id.as_str()).collect();
        assert_eq!(ids, vec!["Q1", "Q2", "Q3"]);
        let kinds: Vec<QuestionType> = rs[0].details.iter().map(|d| d.kind).collect();
        assert_eq!(
            kinds,
            vec![
                QuestionType::Choice,
                QuestionType::Short,
                QuestionType::Calc
            ]
        );
    }

    #[test]
    fn build_totals_equal_sums_of_details() {
        let rs = build_results(&[entry("学生1", "001", vec![Some(5.0), Some(8.0), Some(9.0)])], &sheet_def());
        assert_eq!(rs[0].total, 22.0);
        assert_eq!(rs[0].full_total, 25.0);
    }

    #[test]
    fn build_missing_score_is_zero_but_flagged_for_review() {
        let rs = build_results(
            &[entry("学生1", "001", vec![Some(5.0), None, None])],
            &sheet_def(),
        );
        let d1 = &rs[0].details[1];
        assert_eq!(d1.score, 0.0);
        assert!(d1.review_requested);
        assert!(d1.comment.contains("未录入"));
        assert_eq!(d1.full_score, 10.0);
        assert_eq!(d1.confidence, 0.0);
    }

    #[test]
    fn build_normal_scores_have_no_missing_comment_or_review_flag() {
        let rs = build_results(&[entry("学生1", "001", vec![Some(5.0), Some(8.0), Some(9.0)])], &sheet_def());
        for d in &rs[0].details {
            assert!(!d.review_requested);
            assert!(!d.comment.contains("未录入"));
        }
    }

    #[test]
    fn build_manual_entry_confidence_is_one() {
        let rs = build_results(&[entry("学生1", "001", vec![Some(5.0), Some(8.0), Some(9.0)])], &sheet_def());
        assert_eq!(rs[0].details[0].confidence, 1.0);
    }

    #[test]
    fn build_does_not_fabricate_points() {
        let rs = build_results(&[entry("学生1", "001", vec![Some(5.0), Some(8.0), Some(9.0)])], &sheet_def());
        assert!(rs[0].details[0].hit_points.is_empty());
        assert!(rs[0].details[0].missed_points.is_empty());
    }

    #[test]
    fn build_submission_id_contains_exam_no() {
        let rs = build_results(&[entry("学生1", "2024001", vec![Some(5.0), Some(8.0), Some(9.0)])], &sheet_def());
        assert!(rs[0].submission_id.contains("2024001"));
    }

    #[test]
    fn build_duplicate_exam_no_still_yields_unique_submission_ids() {
        let entries = vec![
            entry("学生1", "A", vec![Some(5.0), Some(8.0), Some(9.0)]),
            entry("学生2", "A", vec![Some(5.0), Some(8.0), Some(9.0)]),
        ];
        let rs = build_results(&entries, &sheet_def());
        assert_ne!(rs[0].submission_id, rs[1].submission_id);
    }

    #[test]
    fn build_uses_injected_clock() {
        let rs = build_results_with_now(
            &[entry("学生1", "001", vec![Some(5.0), Some(8.0), Some(9.0)])],
            &sheet_def(),
            || 12345,
        );
        assert_eq!(rs[0].graded_at, 12345);
        assert_eq!(rs[0].submission_id, "001@12345#0");
    }

    #[test]
    fn build_empty_entries_returns_empty() {
        assert!(build_results(&[], &sheet_def()).is_empty());
    }

    #[test]
    fn build_empty_sheet_yields_no_details() {
        let rs = build_results(&[entry("学生1", "001", vec![])], &sheet_with(vec![]));
        assert!(rs[0].details.is_empty());
        assert_eq!(rs[0].full_total, 0.0);
        assert_eq!(rs[0].total, 0.0);
    }

    /* ══════════════════════════════════════════════ 端到端衔接 */

    #[test]
    fn end_to_end_missing_scores_surface_in_stratified_review_rate() {
        let out = parse_scores_text("张三,001,5,8,9\n李四,002,5,,", &sheet_def());
        let results = build_results(&out.students, &sheet_def());
        let report = aggregate("P1", "T", &results, None);

        assert_eq!(report.stats.count, 2);
        let short = report
            .stats
            .by_type
            .iter()
            .find(|x| x.kind == QuestionType::Short)
            .unwrap();
        // 两人里有一人需复核 → 0.5
        assert_eq!(short.review_rate, 0.5);
    }
}
