//! 导出 —— 把 [`PaperReport`] 落成 Excel（.xlsx）/ Markdown。
//!
//! 移植自 Electron 版 `src/main/io/export.ts`。分两层：
//! - [`build_workbook_rows`] / [`build_markdown`] 等是纯函数（可单测）；
//! - [`export_excel`] / [`export_markdown`] 只负责写盘。
//!
//! 两个已知坑照旧处理：
//! 1. 只出 `.xlsx`，不出 CSV（UTF-8 CSV 在中文 Windows 的 Excel 里会乱码）；
//! 2. 列宽按显示宽度估算，CJK 与全角字符算 2。

use crate::model::{PaperReport, PaperStats, QuestionType, StudentResult};
use chrono::{Datelike, Local, Timelike};
use rust_xlsxwriter::{Color, DocProperties, ExcelDateTime, Format, FormatAlign, Workbook};
use std::path::{Path, PathBuf};

/// 置信度低于该值（或待评）的题目需要复核。
pub const REVIEW_CONFIDENCE_THRESHOLD: f64 = 0.75;

/// 明细表表头（顺序即 Excel 列顺序 / [`DetailRow::cells`] 的顺序）。
pub const DETAIL_HEADERS: [&str; 11] = [
    "姓名", "考号", "题号", "题型", "满分", "得分", "得分点", "失分点", "评语", "置信度", "需复核",
];

/* ------------------------------------------------------------ 纯函数层 */

/// 一个单元格的显示宽度：CJK 与全角字符算 2，其余算 1。
pub fn display_width(s: &str) -> usize {
    let mut w = 0usize;
    for ch in s.chars() {
        let code = ch as u32;
        let wide = (0x1100..=0x115f).contains(&code) // 韩文字母
            || (0x2e80..=0xa4cf).contains(&code) // CJK 部首、假名、汉字
            || (0xac00..=0xd7a3).contains(&code) // 韩文音节
            || (0xf900..=0xfaff).contains(&code) // CJK 兼容汉字
            || (0xfe30..=0xfe6f).contains(&code) // CJK 兼容形式
            || (0xff00..=0xff60).contains(&code) // 全角形式
            || (0xffe0..=0xffe6).contains(&code);
        w += if wide { 2 } else { 1 };
    }
    w
}

/// 根据表头与数据行算一个合适的列宽（单位约等于"字符数"）。
pub fn column_width(header: &str, cells: &[String], min: usize, max: usize) -> usize {
    let widest = cells
        .iter()
        .map(|c| display_width(c))
        .fold(display_width(header), usize::max);
    max.min(min.max(widest + 2))
}

/// 使用 TS 版默认上下限（8~60）的列宽。
pub fn default_column_width(header: &str, cells: &[String]) -> usize {
    column_width(header, cells, 8, 60)
}

/// 明细表的一行（扁平化，便于 Excel 与 Markdown 共用）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailRow {
    pub name: String,
    pub exam_no: String,
    pub question_id: String,
    pub question_type: String,
    pub full_score: String,
    pub score: String,
    pub hit_points: String,
    pub missed_points: String,
    pub comment: String,
    pub confidence: String,
    pub needs_review: String,
}

impl DetailRow {
    /// 按 [`DETAIL_HEADERS`] 顺序返回各列文本。
    pub fn cells(&self) -> [&str; 11] {
        [
            &self.name,
            &self.exam_no,
            &self.question_id,
            &self.question_type,
            &self.full_score,
            &self.score,
            &self.hit_points,
            &self.missed_points,
            &self.comment,
            &self.confidence,
            &self.needs_review,
        ]
    }
}

/// 题型的中文显示名（对应 `QuestionType::label`）。
pub fn type_label(kind: QuestionType) -> &'static str {
    kind.label()
}

/// 题型字符串 → 中文显示名；不认识的类型原样返回（对齐 TS `typeLabel`）。
pub fn type_label_str(t: &str) -> String {
    match t {
        "choice" => "选择".to_string(),
        "judge" => "判断".to_string(),
        "fill" => "填空".to_string(),
        "short" => "简答".to_string(),
        "calc" => "计算".to_string(),
        "essay" => "论述".to_string(),
        other => other.to_string(),
    }
}

/// 与 JS `String(number)` 对齐的数字文本（整数不带 `.0`）。
fn js_num_str(v: f64) -> String {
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

/// 把报告摊平成明细行：每个学生每题一行；没有明细的学生留一行占位。
///
/// 待评题（`pending == true`）的得分写成"待评"而不是 0 分；置信度低于
/// 0.75 或待评时"需复核"列写"是"。
pub fn build_workbook_rows(report: &PaperReport) -> Vec<DetailRow> {
    let mut rows: Vec<DetailRow> = Vec::new();
    for s in &report.results {
        if s.details.is_empty() {
            // 允许"只统计没明细"的情况（例如只导总分），但要留一行占位，
            // 否则这个学生在明细表里会凭空消失
            rows.push(DetailRow {
                name: s.name.clone(),
                exam_no: s.exam_no.clone(),
                question_id: "—".to_string(),
                question_type: "—".to_string(),
                full_score: js_num_str(s.full_total),
                score: js_num_str(s.total),
                hit_points: String::new(),
                missed_points: String::new(),
                comment: s.comment.clone(),
                confidence: String::new(),
                needs_review: String::new(),
            });
            continue;
        }
        for d in &s.details {
            let pending = d.pending.unwrap_or(false);
            let needs_review = pending || d.confidence < REVIEW_CONFIDENCE_THRESHOLD;
            rows.push(DetailRow {
                name: s.name.clone(),
                exam_no: s.exam_no.clone(),
                question_id: d.question_id.clone(),
                question_type: type_label(d.kind).to_string(),
                full_score: js_num_str(d.full_score),
                score: if pending {
                    "待评".to_string()
                } else {
                    js_num_str(d.score)
                },
                hit_points: d.hit_points.join("；"),
                missed_points: d.missed_points.join("；"),
                comment: d.comment.clone(),
                // 置信度写出来而不是判断后只给个"低"字
                confidence: format!("{:.2}", d.confidence),
                needs_review: if needs_review {
                    "是".to_string()
                } else {
                    String::new()
                },
            });
        }
    }
    rows
}

/// 与 JS `new Date(ms).toLocaleString('zh-CN')` 对齐：本地时区 `y/M/d HH:mm:ss`。
fn format_generated_at(ms: i64) -> String {
    match chrono::DateTime::from_timestamp_millis(ms) {
        Some(dt) => {
            let local = dt.with_timezone(&Local);
            format!(
                "{}/{}/{} {:02}:{:02}:{:02}",
                local.year(),
                local.month(),
                local.day(),
                local.hour(),
                local.minute(),
                local.second()
            )
        }
        None => "—".to_string(),
    }
}

/// 生成 Markdown 报告：数据问题（空答卷、总分越界、混合满分）写进报告本身。
pub fn build_markdown(report: &PaperReport) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("# {} 阅卷报告", report.paper_title));
    lines.push(String::new());
    lines.push(format!(
        "生成时间：{}",
        format_generated_at(report.generated_at)
    ));
    lines.push(String::new());

    let st = &report.stats;
    lines.push("## 总览".to_string());
    lines.push(String::new());
    lines.push("| 指标 | 值 |".to_string());
    lines.push("|---|---|".to_string());
    lines.push(format!("| 参考人数 | {} |", st.count));
    lines.push(format!("| 平均分 | {} |", fmt_num(st.average, 2)));
    lines.push(format!("| 最高分 | {} |", fmt_num(st.max, 0)));
    lines.push(format!("| 最低分 | {} |", fmt_num(st.min, 0)));
    lines.push(format!("| 及格率 | {} |", fmt_pct(st.pass_rate)));
    lines.push(String::new());

    // ★ 数据问题必须写进导出文件本身：文件会被转发、存档、当依据。
    let warnings = stats_warnings(st);
    if !warnings.is_empty() {
        lines.push("> ⚠️ **本报告的数据存在问题，下列数字仅供参考：**".to_string());
        lines.push(">".to_string());
        for w in &warnings {
            lines.push(format!("> - {}", w));
        }
        lines.push(String::new());
    }

    if !st.by_type.is_empty() {
        lines.push("## 分层统计（按题型）".to_string());
        lines.push(String::new());
        lines.push(
            "> 客观题是确定性比对，主观题是统计一致性，两类**不合并**为一个准确率。".to_string(),
        );
        lines.push(String::new());
        lines.push("| 题型 | 题次数 | 平均得分率 | 需复核率 |".to_string());
        lines.push("|---|---|---|---|".to_string());
        for t in &st.by_type {
            lines.push(format!(
                "| {} | {} | {} | {} |",
                type_label(t.kind),
                t.count,
                fmt_pct(t.avg_score_rate),
                fmt_pct(Some(t.review_rate))
            ));
        }
        lines.push(String::new());
    }

    if !st.distribution.is_empty() {
        lines.push("## 分数分布".to_string());
        lines.push(String::new());
        for b in &st.distribution {
            // 用方块做简易柱状图：纯数字列表看不出分布形状
            lines.push(format!(
                "- {}：{} {} 人",
                b.bucket,
                "█".repeat(b.count.min(50)),
                b.count
            ));
        }
        lines.push(String::new());
    }

    if !st.loss_ranking.is_empty() {
        lines.push("## 高频失分点".to_string());
        lines.push(String::new());
        lines.push("| 失分点 | 次数 |".to_string());
        lines.push("|---|---|".to_string());
        for l in &st.loss_ranking {
            lines.push(format!("| {} | {} |", l.point, l.count));
        }
        lines.push(String::new());
    }

    lines.push("## 学生明细".to_string());
    lines.push(String::new());
    for s in &report.results {
        if s.details.is_empty() {
            continue;
        }
        lines.push(format!(
            "### {}（{}）　总分 {} / {}",
            s.name,
            s.exam_no,
            js_num_str(s.total),
            js_num_str(s.full_total)
        ));
        lines.push(String::new());
        lines.push("| 题号 | 题型 | 得分 | 满分 | 得分点 | 失分点 |".to_string());
        lines.push("|---|---|---|---|---|---|".to_string());
        for d in &s.details {
            let hit = if d.hit_points.is_empty() {
                "—".to_string()
            } else {
                d.hit_points.join("；")
            };
            let miss = if d.missed_points.is_empty() {
                "—".to_string()
            } else {
                d.missed_points.join("；")
            };
            // 待评不能写成 0 分（导出件会被当作成绩依据）
            let score_cell = if d.pending.unwrap_or(false) {
                "待评".to_string()
            } else {
                js_num_str(d.score)
            };
            lines.push(format!(
                "| {} | {} | {} | {} | {} | {} |",
                d.question_id,
                type_label(d.kind),
                score_cell,
                js_num_str(d.full_score),
                hit,
                miss
            ));
        }
        lines.push(String::new());
    }

    lines.join("\n")
}

/// 需要人工处理（低置信度或待评）的学生（用于导出时提示）。
pub fn low_confidence_students(report: &PaperReport, threshold: f64) -> Vec<StudentResult> {
    report
        .results
        .iter()
        .filter(|s| {
            s.details
                .iter()
                .any(|d| d.pending.unwrap_or(false) || d.confidence < threshold)
        })
        .cloned()
        .collect()
}

/* ---------------------------------------------------- 空值与数据问题的呈现 */

/// 数字：`None` / 非有限值 → 「—」。**不要**用 0 代替，那会被读成"真的是 0"。
pub fn fmt_num(v: Option<f64>, digits: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.*}", digits, x),
        _ => "—".to_string(),
    }
}

/// 比例：`None` / 非有限值 → 「—」；0 仍然显示 `0.0%`（那是一个真实的值）。
pub fn fmt_pct(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.1}%", x * 100.0),
        _ => "—".to_string(),
    }
}

/// 把统计里的数据问题翻译成人能看懂的一句话。
pub fn stats_warnings(st: &PaperStats) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if st.count == 0 {
        out.push("还没有任何答卷，所有统计指标为空。".to_string());
    }
    if !st.number_valid {
        out.push("存在总分超出 [0, 满分] 的答卷（可能漏改或重复计分），平均值不可信。".to_string());
    }
    if st.mixed_full_score {
        out.push(format!(
            "本次答卷的满分不一致，统计以满分 {} 为基准，混合满分的汇总仅供参考。",
            js_num_str(st.full_total)
        ));
    }
    if st.count > 0 && st.pass_rate.is_none() {
        out.push("没有可用的满分信息，无法计算及格率。".to_string());
    }
    out
}

/* ---------------------------------------------------------- 薄绑定层 */

fn xlsx_err<E: std::fmt::Display>(e: E) -> String {
    format!("写入 Excel 失败：{}", e)
}

fn round_to_2(v: f64) -> f64 {
    if !v.is_finite() {
        return v;
    }
    format!("{:.2}", v).parse::<f64>().unwrap_or(v)
}

/// 写 Excel 文件（仅 `.xlsx`，不出 CSV）。
///
/// 工作表：`阅卷明细`（始终）、`班级总览`（始终）、`分层统计`
/// （仅当有题型分层数据时）。成功返回写入的路径。
pub fn export_excel(report: &PaperReport, out_path: &Path) -> Result<PathBuf, String> {
    let rows = build_workbook_rows(report);
    let st: &PaperStats = &report.stats;

    let mut workbook = Workbook::new();
    let mut props = DocProperties::new().set_author("Grading_exam");
    if let Ok(dt) = ExcelDateTime::from_timestamp(report.generated_at / 1000) {
        props = props.set_creation_datetime(&dt);
    }
    workbook.set_properties(&props);

    let header_format = Format::new()
        .set_bold()
        .set_align(FormatAlign::Center)
        .set_align(FormatAlign::VerticalCenter);
    let red_bold = Format::new()
        .set_bold()
        .set_font_color(Color::RGB(0x991B1B));
    let red = Format::new().set_font_color(Color::RGB(0x991B1B));

    // Sheet 1：阅卷明细
    {
        let ws = workbook.add_worksheet();
        ws.set_name("阅卷明细").map_err(xlsx_err)?;

        for (c, h) in DETAIL_HEADERS.iter().enumerate() {
            ws.write_string_with_format(0, c as u16, *h, &header_format)
                .map_err(xlsx_err)?;
            let cells: Vec<String> = rows.iter().map(|r| r.cells()[c].to_string()).collect();
            let width = default_column_width(h, &cells);
            ws.set_column_width(c as u16, width as f64).map_err(xlsx_err)?;
        }

        for (r, row) in rows.iter().enumerate() {
            let rr = (r + 1) as u32;
            for (c, cell) in row.cells().iter().enumerate() {
                // 「需复核」列高亮，让教师一眼找到要看的行
                if c == 10 && *cell == "是" {
                    ws.write_string_with_format(rr, c as u16, *cell, &red_bold)
                        .map_err(xlsx_err)?;
                } else {
                    ws.write_string(rr, c as u16, *cell).map_err(xlsx_err)?;
                }
            }
        }

        // 冻结首行 + 自动筛选
        ws.set_freeze_panes(1, 0).map_err(xlsx_err)?;
        ws.autofilter(0, 0, 0, (DETAIL_HEADERS.len() - 1) as u16)
            .map_err(xlsx_err)?;
    }

    // Sheet 2：班级总览
    {
        let ws = workbook.add_worksheet();
        ws.set_name("班级总览").map_err(xlsx_err)?;
        ws.set_column_width(0, 16.0).map_err(xlsx_err)?;
        ws.set_column_width(1, 20.0).map_err(xlsx_err)?;
        ws.write_string_with_format(0, 0, "指标", &header_format)
            .map_err(xlsx_err)?;
        ws.write_string_with_format(0, 1, "值", &header_format)
            .map_err(xlsx_err)?;

        let mut r: u32 = 1;
        ws.write_string(r, 0, "试卷").map_err(xlsx_err)?;
        ws.write_string(r, 1, report.paper_title.as_str())
            .map_err(xlsx_err)?;
        r += 1;

        ws.write_string(r, 0, "参考人数").map_err(xlsx_err)?;
        ws.write_number(r, 1, st.count as f64).map_err(xlsx_err)?;
        r += 1;

        // null → 「—」：写成 0 会被 Excel 读成真实数字并参与后续计算
        ws.write_string(r, 0, "平均分").map_err(xlsx_err)?;
        match st.average {
            Some(v) if v.is_finite() => {
                ws.write_number(r, 1, round_to_2(v)).map_err(xlsx_err)?;
            }
            _ => {
                ws.write_string(r, 1, "—").map_err(xlsx_err)?;
            }
        }
        r += 1;

        ws.write_string(r, 0, "最高分").map_err(xlsx_err)?;
        match st.max {
            Some(v) if v.is_finite() => {
                ws.write_number(r, 1, v).map_err(xlsx_err)?;
            }
            _ => {
                ws.write_string(r, 1, "—").map_err(xlsx_err)?;
            }
        }
        r += 1;

        ws.write_string(r, 0, "最低分").map_err(xlsx_err)?;
        match st.min {
            Some(v) if v.is_finite() => {
                ws.write_number(r, 1, v).map_err(xlsx_err)?;
            }
            _ => {
                ws.write_string(r, 1, "—").map_err(xlsx_err)?;
            }
        }
        r += 1;

        ws.write_string(r, 0, "及格率").map_err(xlsx_err)?;
        match st.pass_rate {
            Some(v) if v.is_finite() => {
                ws.write_string(r, 1, format!("{:.1}%", v * 100.0))
                    .map_err(xlsx_err)?;
            }
            _ => {
                ws.write_string(r, 1, "—").map_err(xlsx_err)?;
            }
        }
        r += 1;

        ws.write_string(r, 0, "满分基准").map_err(xlsx_err)?;
        if st.full_total > 0.0 {
            ws.write_number(r, 1, st.full_total).map_err(xlsx_err)?;
        } else {
            ws.write_string(r, 1, "—").map_err(xlsx_err)?;
        }
        r += 1;

        // 数据问题写进「班级总览」底部，随文件一起走
        let warns = stats_warnings(st);
        if !warns.is_empty() {
            r += 1; // 空一行
            ws.write_string_with_format(r, 0, "⚠️ 数据问题", &red_bold)
                .map_err(xlsx_err)?;
            ws.write_string(r, 1, "").map_err(xlsx_err)?;
            r += 1;
            for w in &warns {
                ws.write_string(r, 0, "").map_err(xlsx_err)?;
                ws.write_string_with_format(r, 1, w.as_str(), &red)
                    .map_err(xlsx_err)?;
                r += 1;
            }
        }
    }

    // Sheet 3：分层统计 —— 客观题与主观题分开看，不合并成一个准确率
    if !st.by_type.is_empty() {
        let ws = workbook.add_worksheet();
        ws.set_name("分层统计").map_err(xlsx_err)?;
        let headers = ["题型", "题次数", "平均得分率", "需复核率"];
        let widths = [12.0, 10.0, 14.0, 14.0];
        for (c, h) in headers.iter().enumerate() {
            ws.write_string_with_format(0, c as u16, *h, &header_format)
                .map_err(xlsx_err)?;
            ws.set_column_width(c as u16, widths[c]).map_err(xlsx_err)?;
        }
        for (i, t) in st.by_type.iter().enumerate() {
            let rr = (i + 1) as u32;
            ws.write_string(rr, 0, type_label(t.kind)).map_err(xlsx_err)?;
            ws.write_number(rr, 1, t.count as f64).map_err(xlsx_err)?;
            ws.write_string(rr, 2, fmt_pct(t.avg_score_rate))
                .map_err(xlsx_err)?;
            ws.write_string(rr, 3, fmt_pct(Some(t.review_rate)))
                .map_err(xlsx_err)?;
        }
    }

    workbook.save(out_path).map_err(xlsx_err)?;
    Ok(out_path.to_path_buf())
}

/// 写 Markdown 报告（UTF-8），成功返回写入的路径。
pub fn export_markdown(report: &PaperReport, out_path: &Path) -> Result<PathBuf, String> {
    let md = build_markdown(report);
    std::fs::write(out_path, md.as_bytes())
        .map_err(|e| format!("写入 Markdown 失败：{}", e))?;
    Ok(out_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::paper::aggregate;
    use crate::core::paper::aggregate_with_now;
    use crate::model::GradingDetail;
    use std::io::Read;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn mk_detail(p: impl FnOnce(&mut GradingDetail)) -> GradingDetail {
        let mut d = GradingDetail {
            question_id: "Q1".to_string(),
            index: 0,
            kind: QuestionType::Short,
            score: 6.0,
            full_score: 10.0,
            comment: String::new(),
            hit_points: Vec::new(),
            missed_points: Vec::new(),
            local: None,
            confidence: 0.9,
            review_requested: false,
            pending: None,
            adjustments: None,
            original_score: None,
        };
        p(&mut d);
        d
    }

    fn mk_student(
        submission_id: &str,
        name: &str,
        exam_no: &str,
        total: Option<f64>,
        full_total: Option<f64>,
        details: Vec<GradingDetail>,
    ) -> StudentResult {
        let sum_score: f64 = details.iter().map(|x| x.score).sum();
        let sum_full: f64 = details.iter().map(|x| x.full_score).sum();
        StudentResult {
            submission_id: submission_id.to_string(),
            name: name.to_string(),
            exam_no: exam_no.to_string(),
            details,
            total: total.unwrap_or(sum_score),
            full_total: full_total.unwrap_or(sum_full),
            comment: String::new(),
            graded_at: 1_700_000_000_000,
        }
    }

    fn report_with(
        results: Vec<StudentResult>,
        generated_at: i64,
    ) -> crate::model::PaperReport {
        aggregate_with_now("P1", "第一次月考", &results, None, generated_at)
    }

    fn simple_student() -> StudentResult {
        mk_student("S1", "张三", "001", None, None, vec![mk_detail(|_| {})])
    }

    fn normal_report() -> crate::model::PaperReport {
        report_with(
            vec![
                mk_student(
                    "S1",
                    "张三",
                    "001",
                    None,
                    None,
                    vec![mk_detail(|d| d.missed_points = vec!["单位".into()])],
                ),
                mk_student("S2", "李四", "002", None, None, vec![mk_detail(|_| {})]),
            ],
            1_700_000_000_000,
        )
    }

    /* ══════════════════════════════════════════════ 空值呈现 */

    #[test]
    fn fmt_null_renders_dash_not_zero() {
        assert_eq!(fmt_num(None, 2), "—");
        assert_eq!(fmt_pct(None), "—");
    }

    #[test]
    fn fmt_nan_and_infinity_render_dash() {
        assert_eq!(fmt_num(Some(f64::NAN), 2), "—");
        assert_eq!(fmt_pct(Some(f64::INFINITY)), "—");
        assert_eq!(fmt_num(Some(f64::NEG_INFINITY), 0), "—");
    }

    #[test]
    fn fmt_zero_is_a_real_value() {
        assert_eq!(fmt_num(Some(0.0), 2), "0.00");
        assert_eq!(fmt_pct(Some(0.0)), "0.0%");
    }

    #[test]
    fn fmt_normal_numbers_by_digits() {
        assert_eq!(fmt_num(Some(83.456), 2), "83.46");
        assert_eq!(fmt_num(Some(83.456), 0), "83");
        assert_eq!(fmt_pct(Some(0.625)), "62.5%");
    }

    /* ══════════════════════════════════════════════ 数据问题提示 */

    #[test]
    fn stats_warnings_clean_report_has_none() {
        let stats = aggregate("P1", "T", &[simple_student()], None).stats;
        assert!(stats_warnings(&stats).is_empty());
    }

    #[test]
    fn stats_warnings_empty_report_says_no_papers() {
        let stats = aggregate("P1", "T", &[], None).stats;
        let w = stats_warnings(&stats);
        assert!(w.iter().any(|x| x.contains("还没有任何答卷")));
    }

    #[test]
    fn stats_warnings_invalid_scores_say_average_untrusted() {
        let stats = aggregate(
            "P1",
            "T",
            &[mk_student("S1", "张三", "001", Some(120.0), Some(100.0), vec![])],
            None,
        )
        .stats;
        let w = stats_warnings(&stats);
        assert!(w.iter().any(|x| x.contains("平均值不可信")));
    }

    #[test]
    fn stats_warnings_mixed_full_score_names_baseline() {
        let stats = aggregate(
            "P1",
            "T",
            &[
                mk_student("A", "甲", "001", Some(90.0), Some(100.0), vec![]),
                mk_student("B", "乙", "002", Some(9.0), Some(10.0), vec![]),
                mk_student("C", "丙", "003", Some(80.0), Some(100.0), vec![]),
            ],
            None,
        )
        .stats;
        let w = stats_warnings(&stats);
        assert!(w.iter().any(|x| x.contains("满分不一致")));
        assert!(w.iter().any(|x| x.contains("100")));
    }

    /* ══════════════════════════════════════════════ Markdown 报告 */

    #[test]
    fn markdown_contains_title_time_and_overview() {
        let md = build_markdown(&normal_report());
        assert!(md.contains("第一次月考 阅卷报告"));
        assert!(md.contains("生成时间："));
        assert!(md.contains("## 总览"));
        assert!(md.contains("参考人数"));
        assert!(md.contains("| 参考人数 | 2 |"));
    }

    #[test]
    fn markdown_contains_distribution_and_loss_ranking() {
        let md = build_markdown(&normal_report());
        assert!(md.contains("## 分数分布"));
        assert!(md.contains("## 高频失分点"));
        assert!(md.contains("单位"));
    }

    #[test]
    fn markdown_contains_stratified_and_not_merged_note() {
        let md = build_markdown(&normal_report());
        assert!(md.contains("## 分层统计"));
        assert!(md.contains("不合并"));
    }

    #[test]
    fn markdown_empty_report_warns_and_uses_dash_not_zero() {
        let empty = aggregate("P1", "没导过的卷", &[], None);
        let md = build_markdown(&empty);
        assert!(md.contains("还没有任何答卷"));
        assert!(md.contains("—"));
        assert!(!md.contains("| 平均分 | 0.00 |"));
    }

    #[test]
    fn markdown_bad_data_gets_warning_block() {
        let bad = report_with(
            vec![mk_student(
                "S1",
                "张三",
                "001",
                Some(120.0),
                Some(100.0),
                vec![mk_detail(|_| {})],
            )],
            1_700_000_000_000,
        );
        let md = build_markdown(&bad);
        assert!(md.contains("⚠️"));
        assert!(md.contains("仅供参考"));
    }

    #[test]
    fn markdown_normal_report_has_no_warning_block() {
        let md = build_markdown(&normal_report());
        assert!(!md.contains("⚠️"));
    }

    #[test]
    fn markdown_lists_student_details() {
        let md = build_markdown(&normal_report());
        assert!(md.contains("张三"));
        assert!(md.contains("李四"));
        assert!(md.contains("## 学生明细"));
        assert!(md.contains("### 张三（001）　总分 6 / 10"));
    }

    /* ══════════════════════════════════════════════ 明细行 */

    #[test]
    fn workbook_rows_one_row_per_question() {
        let r = report_with(
            vec![mk_student(
                "S1",
                "张三",
                "001",
                None,
                None,
                vec![
                    mk_detail(|d| d.question_id = "Q1".into()),
                    mk_detail(|d| d.question_id = "Q2".into()),
                ],
            )],
            1_700_000_000_000,
        );
        let rows = build_workbook_rows(&r);
        assert_eq!(rows.len(), 2);
        let ids: Vec<&str> = rows.iter().map(|x| x.question_id.as_str()).collect();
        assert_eq!(ids, vec!["Q1", "Q2"]);
    }

    #[test]
    fn workbook_rows_student_with_only_total_gets_placeholder_row() {
        let r = report_with(
            vec![mk_student("S1", "张三", "001", None, None, vec![])],
            1_700_000_000_000,
        );
        let rows = build_workbook_rows(&r);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].question_id, "—");
        assert_eq!(rows[0].question_type, "—");
        assert_eq!(rows[0].full_score, "0");
        assert_eq!(rows[0].score, "0");
    }

    #[test]
    fn workbook_rows_low_confidence_is_marked_for_review() {
        let r = report_with(
            vec![mk_student(
                "S1",
                "张三",
                "001",
                None,
                None,
                vec![mk_detail(|d| d.confidence = 0.5)],
            )],
            1_700_000_000_000,
        );
        let rows = build_workbook_rows(&r);
        assert_eq!(rows[0].needs_review, "是");
        assert_eq!(rows[0].confidence, "0.50");
    }

    #[test]
    fn workbook_rows_type_is_chinese() {
        let r = report_with(
            vec![mk_student(
                "S1",
                "张三",
                "001",
                None,
                None,
                vec![mk_detail(|d| d.kind = QuestionType::Choice)],
            )],
            1_700_000_000_000,
        );
        let rows = build_workbook_rows(&r);
        assert_eq!(rows[0].question_type, "选择");
    }

    #[test]
    fn workbook_rows_pending_score_is_not_zero() {
        let r = report_with(
            vec![mk_student(
                "S1",
                "张三",
                "001",
                None,
                None,
                vec![mk_detail(|d| {
                    d.pending = Some(true);
                    d.confidence = 1.0;
                })],
            )],
            1_700_000_000_000,
        );
        let rows = build_workbook_rows(&r);
        assert_eq!(rows[0].score, "待评");
        assert_eq!(rows[0].needs_review, "是");
        let md = build_markdown(&r);
        assert!(md.contains("| Q1 | 简答 | 待评 | 10 |"));
    }

    #[test]
    fn detail_row_cells_follow_header_order() {
        let r = normal_report();
        let row = &build_workbook_rows(&r)[0];
        let cells = row.cells();
        assert_eq!(cells.len(), DETAIL_HEADERS.len());
        assert_eq!(cells[0], "张三");
        assert_eq!(cells[1], "001");
        assert_eq!(cells[2], "Q1");
        assert_eq!(cells[3], "简答");
        assert_eq!(cells[4], "10");
        assert_eq!(cells[5], "6");
        assert_eq!(cells[6], "");
        assert_eq!(cells[7], "单位");
        assert_eq!(cells[8], "");
        assert_eq!(cells[9], "0.90");
        assert_eq!(cells[10], "");
    }

    /* ══════════════════════════════════════════════ 列宽与显示宽度 */

    #[test]
    fn display_width_counts_cjk_as_two() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("张三"), 4);
        assert_eq!(display_width("A中"), 3);
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn column_width_applies_min_and_max() {
        assert_eq!(column_width("姓名", &["张三".to_string()], 8, 60), 8);
        assert_eq!(
            column_width("h", &["x".repeat(80)], 8, 60),
            60
        );
        // 6 个 CJK 字符 = 12 + 2 = 14
        assert_eq!(column_width("h", &["一二三四五六".to_string()], 8, 60), 14);
        assert_eq!(default_column_width("姓名", &["张三".to_string()]), 8);
    }

    #[test]
    fn unknown_type_label_is_passed_through() {
        assert_eq!(type_label_str("choice"), "选择");
        assert_eq!(type_label_str("short"), "简答");
        assert_eq!(type_label_str("unknown"), "unknown");
        assert_eq!(type_label(QuestionType::Calc), "计算");
    }

    /* ══════════════════════════════════════════════ 写盘（临时目录） */

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "grading-exam-{}-{}-{}-{}",
                tag,
                std::process::id(),
                crate::model::now_ms(),
                n
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn export_markdown_writes_utf8_file_and_returns_path() {
        let dir = TempDir::new("md");
        let out = dir.path.join("report.md");
        let report = normal_report();
        let returned = export_markdown(&report, &out).unwrap();
        assert_eq!(returned, out);
        let bytes = std::fs::read(&out).unwrap();
        let content = String::from_utf8(bytes).unwrap();
        assert_eq!(content, build_markdown(&report));
        assert!(content.contains("张三"));
        assert!(content.contains("## 总览"));
    }

    #[test]
    fn export_excel_writes_three_sheet_workbook() {
        let dir = TempDir::new("xlsx");
        let out = dir.path.join("report.xlsx");
        let report = normal_report();
        let returned = export_excel(&report, &out).unwrap();
        assert_eq!(returned, out);
        let bytes = std::fs::read(&out).unwrap();
        // xlsx 是 zip 包
        assert_eq!(&bytes[0..2], b"PK");

        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        names.sort();
        assert!(names.iter().any(|n| n == "xl/workbook.xml"));
        assert!(names.iter().any(|n| n == "xl/sharedStrings.xml"));
        // 3 张表
        let sheet_count = names
            .iter()
            .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
            .count();
        assert_eq!(sheet_count, 3);

        let mut workbook_xml = String::new();
        archive
            .by_name("xl/workbook.xml")
            .unwrap()
            .read_to_string(&mut workbook_xml)
            .unwrap();
        for sheet in ["阅卷明细", "班级总览", "分层统计"] {
            assert!(workbook_xml.contains(sheet), "missing sheet {sheet}");
        }

        let mut shared = String::new();
        archive
            .by_name("xl/sharedStrings.xml")
            .unwrap()
            .read_to_string(&mut shared)
            .unwrap();
        for text in ["张三", "考号", "简答", "60.0%", "第一次月考", "及格率"] {
            assert!(shared.contains(text), "missing shared string {text}");
        }

        let mut sheet1 = String::new();
        archive
            .by_name("xl/worksheets/sheet1.xml")
            .unwrap()
            .read_to_string(&mut sheet1)
            .unwrap();
        // 冻结首行 + 自动筛选
        assert!(sheet1.contains("ySplit=\"1\""));
        assert!(sheet1.contains("<autoFilter"));
    }

    #[test]
    fn export_excel_omits_stratified_sheet_when_no_by_type() {
        let dir = TempDir::new("xlsx2");
        let out = dir.path.join("empty.xlsx");
        let report = aggregate("P1", "空卷", &[], None);
        export_excel(&report, &out).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut workbook_xml = String::new();
        archive
            .by_name("xl/workbook.xml")
            .unwrap()
            .read_to_string(&mut workbook_xml)
            .unwrap();
        assert!(workbook_xml.contains("阅卷明细"));
        assert!(workbook_xml.contains("班级总览"));
        assert!(!workbook_xml.contains("分层统计"));
        let mut shared = String::new();
        archive
            .by_name("xl/sharedStrings.xml")
            .unwrap()
            .read_to_string(&mut shared)
            .unwrap();
        assert!(shared.contains("还没有任何答卷"));
        assert!(shared.contains("⚠️ 数据问题"));
    }

    #[test]
    fn export_excel_pending_row_written_as_text() {
        let dir = TempDir::new("xlsx3");
        let out = dir.path.join("pending.xlsx");
        let report = report_with(
            vec![mk_student(
                "S1",
                "张三",
                "001",
                None,
                None,
                vec![mk_detail(|d| d.pending = Some(true))],
            )],
            1_700_000_000_000,
        );
        export_excel(&report, &out).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut shared = String::new();
        archive
            .by_name("xl/sharedStrings.xml")
            .unwrap()
            .read_to_string(&mut shared)
            .unwrap();
        assert!(shared.contains("待评"));
        assert!(shared.contains("是"));
    }
}
